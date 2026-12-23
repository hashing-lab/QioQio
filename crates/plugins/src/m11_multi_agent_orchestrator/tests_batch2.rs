use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore,
    BudgetLimits, CoreResult, DefaultSessionState, EventLog, ExecutionContext, ExecutorKind,
    ExecutorRegistry, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext,
    RunTermination, SessionId, SessionState, TaskId, TokenUsage, Tool, ToolCallId, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_tools::{SubagentOutcome, SubagentStrategy};
use serde_json::json;
use tempfile::TempDir;

use super::comm::{
    LiveSubagentTransport, SUBAGENT_EVENT_RING_CAPACITY, SubagentCommHub,
    SubagentLifecycleEventKind, SubagentMessageKind, SubagentSnapshot, SubagentStatus,
    WaitSubagentResult,
};
use super::comm_tools::WaitSubagentTool;
use super::delegate::SubagentScopePlugin;
use super::frontier_pump::{
    FrontierPump, FrontierPumpConfig, FrontierWaveOptions, IsolatedWorkerDir,
    SHARED_WORKSPACE_ENV_VAR,
};
use super::types::{MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions};
use crate::m14_frontier_ledger::{FrontierMatrix, FrontierWavePhase};

struct CapturedProbeExecution {
    work_dir: PathBuf,
    shared_ws_env: Option<String>,
    prompt: String,
    read_grants: Vec<PathBuf>,
    write_grants: Vec<PathBuf>,
}

struct InspectingProbeExecutor {
    captured: Arc<Mutex<Vec<CapturedProbeExecution>>>,
    write_shared_file: Option<(String, String)>,
}

#[async_trait]
impl AgentExecutor for InspectingProbeExecutor {
    fn id(&self) -> &str {
        "inspecting-probe"
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }

    fn capabilities(&self) -> &AgentCapabilities {
        static CAPS: std::sync::OnceLock<AgentCapabilities> = std::sync::OnceLock::new();
        CAPS.get_or_init(|| AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: false,
            supports_streaming: false,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: vec![],
            supported_roles: vec!["frontier_probe".to_owned()],
        })
    }

    async fn execute(
        &self,
        task: AgentTask,
        ctx: &ExecutionContext,
    ) -> CoreResult<AgentRunOutcome> {
        let shared_ws_env = ctx.env.get(SHARED_WORKSPACE_ENV_VAR).cloned();
        if let (Some(shared_dir), Some((fname, content))) =
            (shared_ws_env.as_deref(), self.write_shared_file.as_ref())
        {
            let _ = std::fs::write(PathBuf::from(shared_dir).join(fname), content);
        }
        // Write an ephemeral scratch file inside worker lane cwd to verify cleanup on drop.
        let _ = std::fs::write(ctx.work_dir.join("ephemeral_tmp.txt"), "scratch");

        let read_grants =
            qioqio_tools::explicit_read_grants::list_session_read_grants(&ctx.session_id);
        let write_grants =
            qioqio_tools::approved_write_scope::list_session_writable_roots(&ctx.session_id);
        self.captured.lock().unwrap().push(CapturedProbeExecution {
            work_dir: ctx.work_dir.clone(),
            shared_ws_env,
            prompt: task.prompt,
            read_grants,
            write_grants,
        });
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: r#"{"outcome":"scoped_tried","scope":"lane_check","summary":"ok"}"#
                .to_owned(),
            steps: 1,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }

    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

#[test]
fn isolated_worker_dir_lane_isolates_concurrent_siblings_and_preserves_shared_workspace() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("round-1");
    let shared_ws = tmp.path().join("persistent-shared");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&shared_ws).unwrap();
    std::fs::write(shared_ws.join("reusable_helper.py"), "print('round0')").unwrap();

    let lane_a = IsolatedWorkerDir::create_lane(&base, "slot/1:alpha", Some(shared_ws.clone()))
        .expect("create lane A");
    let lane_b = IsolatedWorkerDir::create_lane(&base, "slot/2:beta", Some(shared_ws.clone()))
        .expect("create lane B");

    let path_a = lane_a.path().to_path_buf();
    let path_b = lane_b.path().to_path_buf();
    assert_ne!(path_a, path_b, "sibling lanes must never share cwd");
    assert!(
        path_a
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("lane-slot_1_alpha"))
    );
    assert!(
        path_b
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("lane-slot_2_beta"))
    );
    assert_eq!(lane_a.shared_workspace(), Some(shared_ws.as_path()));
    assert!(lane_a.is_ephemeral());

    // Concurrent writes to the same relative scratch filename never clobber sibling lanes.
    std::fs::write(path_a.join("tmp.out"), "from-lane-a").unwrap();
    std::fs::write(path_b.join("tmp.out"), "from-lane-b").unwrap();
    assert_eq!(
        std::fs::read_to_string(path_a.join("tmp.out")).unwrap(),
        "from-lane-a"
    );
    assert_eq!(
        std::fs::read_to_string(path_b.join("tmp.out")).unwrap(),
        "from-lane-b"
    );

    // Cross-round artifacts stored in shared_workspace survive lane cleanup.
    std::fs::write(shared_ws.join("extracted_model.bin"), b"MODEL_DATA").unwrap();
    drop(lane_a);
    drop(lane_b);
    assert!(!path_a.exists(), "lane A scratch dir must be cleaned up on drop");
    assert!(!path_b.exists(), "lane B scratch dir must be cleaned up on drop");
    assert!(
        shared_ws.join("reusable_helper.py").is_file(),
        "pre-existing shared workspace artifact must survive lane drop"
    );
    assert!(
        shared_ws.join("extracted_model.bin").is_file(),
        "new cross-round shared workspace artifact must survive lane drop"
    );

    // Legacy IsolatedWorkerDir::create remains 100% backward-compatible.
    let legacy = IsolatedWorkerDir::create(&base, "legacy-1").expect("legacy create");
    let legacy_path = legacy.path().to_path_buf();
    assert!(
        legacy_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "worker-legacy-1")
    );
    assert_eq!(legacy.shared_workspace(), None);
    drop(legacy);
    assert!(!legacy_path.exists());
}

#[tokio::test]
async fn frontier_pump_surfaces_shared_workspace_env_grants_and_lane_isolation_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let round_work = tmp.path().join("round-work");
    let shared_ws = tmp.path().join("shared-ws");
    std::fs::create_dir_all(&round_work).unwrap();

    let captured = Arc::new(Mutex::new(Vec::new()));
    let exec_reg = Arc::new(ExecutorRegistry::new());
    exec_reg
        .register(Arc::new(InspectingProbeExecutor {
            captured: Arc::clone(&captured),
            write_shared_file: Some(("cross_round.py".to_owned(), "print('persisted')".to_owned())),
        }))
        .unwrap();

    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        FrontierPumpConfig::default(),
        exec_reg,
        OrchestratorRuntimeOptions::default(),
    );
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let (cell, _) = FrontierMatrix::upsert_cell(
        bb.as_ref(),
        "http://198.51.100.10:8080/api",
        "dataflow_and_input",
        1.0,
        false,
        &AgentId::from_string("seed"),
    )
    .await
    .unwrap();

    let parent_sid = SessionId::new();
    let mut tctx = ToolContext::new(
        parent_sid.clone(),
        AgentId::from_string("leader"),
        round_work.clone(),
    );
    tctx.env.insert(
        SHARED_WORKSPACE_ENV_VAR.to_owned(),
        shared_ws.display().to_string(),
    );

    let wave_opts = FrontierWaveOptions {
        lane_tag: Some("slot-1".to_owned()),
        ..FrontierWaveOptions::default()
    };
    let _outcome = pump
        .execute_single_cell_probe(
            cell.clone(),
            FrontierWavePhase::BreadthFirst,
            &[],
            4,
            &wave_opts,
            Arc::clone(&bb),
            &parent_sid,
            &tctx,
        )
        .await
        .expect("probe succeeds");

    {
        let snaps = captured.lock().unwrap();
        assert_eq!(snaps.len(), 1);
        let cap = &snaps[0];
        let lane_name = cap
            .work_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        assert!(
            lane_name.starts_with("lane-slot-1-"),
            "expected isolated lane-slot-1-* dir, got {}",
            cap.work_dir.display()
        );
        assert!(
            !cap.work_dir.exists(),
            "ephemeral lane dir must be removed after probe completes"
        );
        assert_eq!(
            cap.shared_ws_env.as_deref(),
            Some(shared_ws.display().to_string().as_str())
        );
        assert!(cap.prompt.contains("shared_workspace:"));
        assert!(cap.prompt.contains(SHARED_WORKSPACE_ENV_VAR));
        assert!(
            cap.read_grants.contains(&shared_ws),
            "ProbeSessionGrants must grant read access to shared_workspace"
        );
        assert!(
            cap.write_grants.contains(&shared_ws),
            "ProbeSessionGrants must grant write access to shared_workspace when not read_only"
        );
        assert!(
            shared_ws.join("cross_round.py").is_file(),
            "file written into shared_workspace must survive probe completion"
        );
    }

    // Read-only ToolContext must grant READ access but withhold WRITE access to shared_workspace.
    let mut ro_ctx = tctx.clone();
    ro_ctx.read_only = true;
    let _ = pump
        .execute_single_cell_probe(
            cell,
            FrontierWavePhase::BreadthFirst,
            &[],
            4,
            &wave_opts,
            bb,
            &parent_sid,
            &ro_ctx,
        )
        .await
        .expect("read-only probe succeeds");
    let snaps = captured.lock().unwrap();
    assert_eq!(snaps.len(), 2);
    assert!(snaps[1].read_grants.contains(&shared_ws));
    assert!(
        !snaps[1].write_grants.contains(&shared_ws),
        "read_only context must NOT grant write scope to shared_workspace"
    );
}

#[test]
fn comm_hub_bounded_event_ring_eviction_and_cursor_reset_signal() {
    let hub = SubagentCommHub::new(true, true, None);
    let id = hub.allocate_id("researcher");
    hub.pre_register_pending(
        id.clone(),
        "researcher".to_owned(),
        "native".to_owned(),
        "inspect module".to_owned(),
    );

    // Initial Spawned event is seq = 1; cursor 0 sees seq 1 without reset.
    let init = hub.events_since(0);
    assert!(!init.reset);
    assert_eq!(init.latest_seq, 1);
    assert_eq!(init.events.len(), 1);
    assert_eq!(init.events[0].kind, SubagentLifecycleEventKind::Spawned);

    // Push 270 tool events -> total 271 events; ring retains strictly newest 256 (seq 16..=271).
    for i in 1..=270u64 {
        hub.record_tool_activity(&id, "read", Some(&format!("call-{i}")));
    }

    let total_seq = 271u64;
    let earliest_retained = total_seq - (SUBAGENT_EVENT_RING_CAPACITY as u64) + 1;
    assert_eq!(earliest_retained, 16);

    // Cursor older than earliest retained triggers reset=true (eviction signal).
    let from_zero = hub.events_since(0);
    assert!(from_zero.reset, "cursor 0 after eviction must signal reset");
    assert_eq!(from_zero.latest_seq, total_seq);
    assert_eq!(from_zero.events.len(), SUBAGENT_EVENT_RING_CAPACITY);
    assert_eq!(from_zero.events.first().unwrap().seq, earliest_retained);
    assert_eq!(from_zero.events.last().unwrap().seq, total_seq);

    let from_evicted = hub.events_since(10);
    assert!(from_evicted.reset, "evicted cursor 10 must signal reset");
    assert_eq!(from_evicted.events.len(), SUBAGENT_EVENT_RING_CAPACITY);

    // Exact boundary cursor (earliest_retained - 1 = 15): zero events missed -> reset=false!
    let contiguous = hub.events_since(earliest_retained - 1);
    assert!(
        !contiguous.reset,
        "contiguous cursor right before earliest_retained must not signal reset"
    );
    assert_eq!(contiguous.events.len(), SUBAGENT_EVENT_RING_CAPACITY);

    // Tail incremental cursor returns strictly newer events with reset=false.
    let tail = hub.events_since(total_seq - 3);
    assert!(!tail.reset);
    assert_eq!(tail.latest_seq, total_seq);
    assert_eq!(
        tail.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![total_seq - 2, total_seq - 1, total_seq]
    );

    // Cursor ahead of latest_seq signals hub restart (reset=true) and resyncs retained events.
    let restarted = hub.events_since(total_seq + 100);
    assert!(restarted.reset, "future cursor must signal restart reset");
    assert_eq!(restarted.latest_seq, total_seq);
    assert_eq!(restarted.events.len(), SUBAGENT_EVENT_RING_CAPACITY);
}

#[tokio::test]
async fn comm_hub_wait_any_completion_wakes_on_first_child_and_honors_after_seq() {
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    let fast_id = hub.allocate_id("fast");
    let slow_id = hub.allocate_id("slow");
    hub.pre_register_pending(
        fast_id.clone(),
        "fast".to_owned(),
        "native".to_owned(),
        "fast worker".to_owned(),
    );
    hub.pre_register_pending(
        slow_id.clone(),
        "slow".to_owned(),
        "native".to_owned(),
        "slow worker".to_owned(),
    );

    let hub_bg = Arc::clone(&hub);
    let fast_bg = fast_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        hub_bg.finish(
            &fast_bg,
            SubagentStatus::Completed,
            Some(SubagentOutcome {
                summary: "fast done".to_owned(),
                evidence_event_ids: Vec::new(),
                file_line_refs: Vec::new(),
                used_steps: 1,
                used_tokens: 10,
                serialized_due_to_429: false,
                aborted: false,
                subagent_id: None,
                effective_model_tier: None,
                frontier_slot_busy: false,
                branch_group_id: None,
            }),
        );
    });

    let t0 = Instant::now();
    let first = hub
        .wait_any_completion(None, Duration::from_secs(5))
        .await
        .expect("wait_any_completion succeeds");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "wait_any_completion must wake immediately on first terminal child, took {:?}",
        t0.elapsed()
    );
    assert!(!first.completed, "slow sibling is still running");
    assert!(first.any_completed, "fast sibling reached terminal state");
    assert!(!first.timed_out);
    assert_eq!(first.subagents.len(), 2);
    let fast_cursor = first.latest_seq;
    assert!(fast_cursor >= 3);

    // Next wait_subagent call with wait_any=true + after_seq=fast_cursor must NOT immediately
    // re-trigger on already-observed fast_id; it waits for slow_id to reach terminal state.
    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("leader"),
        std::env::temp_dir(),
    );

    let hub_bg2 = Arc::clone(&hub);
    let slow_bg = slow_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        hub_bg2.finish(&slow_bg, SubagentStatus::Failed, None);
    });

    let t1 = Instant::now();
    let out = wait_tool
        .execute(
            json!({
                "timeout_secs": 5,
                "wake_on_message": false,
                "wait_any": true,
                "after_seq": fast_cursor
            }),
            &tctx,
        )
        .await
        .expect("wait_subagent with wait_any+after_seq succeeds");
    assert!(
        t1.elapsed() >= Duration::from_millis(20) && t1.elapsed() < Duration::from_secs(2),
        "must wait for slow child rather than immediately returning on old completion, took {:?}",
        t1.elapsed()
    );
    let parsed: WaitSubagentResult = serde_json::from_str(&out.content).unwrap();
    assert!(parsed.completed);
    assert!(parsed.any_completed);
    assert!(!parsed.timed_out);
    assert!(!parsed.events_reset);
    assert!(parsed.latest_seq > fast_cursor);
    assert!(
        parsed
            .events
            .iter()
            .any(|e| e.subagent_id == slow_id && e.kind == SubagentLifecycleEventKind::Failed),
        "returned event slice must include slow child's Failed event: {:?}",
        parsed.events
    );
}

#[tokio::test]
async fn wait_subagent_without_after_seq_marks_outcome_none_terminal_and_avoids_spin() {
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    let aborted_id = hub.allocate_id("panic-worker");
    let running_id = hub.allocate_id("live-worker");
    hub.pre_register_pending(
        aborted_id.clone(),
        "panic-worker".to_owned(),
        "native".to_owned(),
        "aborted task".to_owned(),
    );
    hub.pre_register_pending(
        running_id.clone(),
        "live-worker".to_owned(),
        "native".to_owned(),
        "running task".to_owned(),
    );
    // Simulate SubagentFinishGuard::drop settling a panicked task with outcome=None.
    hub.finish(&aborted_id, SubagentStatus::Aborted, None);

    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("leader"),
        std::env::temp_dir(),
    );

    // Call 1 (no after_seq): wakes immediately on aborted_id and marks it delivered despite outcome=None.
    let first = wait_tool
        .execute(
            json!({"timeout_secs": 5, "wake_on_message": false, "wait_any": true}),
            &tctx,
        )
        .await
        .expect("first wait_subagent succeeds");
    let first_res: WaitSubagentResult = serde_json::from_str(&first.content).unwrap();
    assert!(!first_res.timed_out);
    assert!(first_res.any_completed);

    // Call 2 (still omitting after_seq): must wait for live-worker instead of 0ms busy-spinning!
    let hub_bg = Arc::clone(&hub);
    let live_bg = running_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        hub_bg.finish(&live_bg, SubagentStatus::Completed, None);
    });
    let t0 = Instant::now();
    let second = wait_tool
        .execute(
            json!({"timeout_secs": 5, "wake_on_message": false, "wait_any": true}),
            &tctx,
        )
        .await
        .expect("second wait_subagent succeeds");
    assert!(
        t0.elapsed() >= Duration::from_millis(25) && t0.elapsed() < Duration::from_secs(2),
        "must not 0ms busy-spin on already-delivered outcome=None entry, took {:?}",
        t0.elapsed()
    );
    let second_res: WaitSubagentResult = serde_json::from_str(&second.content).unwrap();
    assert!(second_res.completed);
    assert!(!second_res.timed_out);
}

#[tokio::test]
async fn comm_hub_health_telemetry_snapshot_and_scope_plugin_wiring() {
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    let sub_id = hub.allocate_id("inspector");
    hub.pre_register_pending(
        sub_id.clone(),
        "inspector".to_owned(),
        "native".to_owned(),
        "inspect code".to_owned(),
    );

    // Wire SubagentScopePlugin telemetry hook and invoke two allowed tools.
    let scope = SubagentScopePlugin::new(SubagentStrategy::StaticSearch)
        .with_comm_telemetry(Arc::clone(&hub), sub_id.clone());
    let sid = SessionId::new();
    let aid = AgentId::from_string("subagent-inspector");
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: std::env::temp_dir(),
        work_dir: std::env::temp_dir(),
        session: Arc::clone(&session),
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(sid, aid, std::env::temp_dir());

    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    hub.attach_transport(
        sub_id.clone(),
        "inspector".to_owned(),
        "native".to_owned(),
        "inspect code".to_owned(),
        LiveSubagentTransport::Native {
            sub_session: Arc::clone(&session),
            cancel_tx,
        },
    )
    .await;

    for (cid, name) in [("c1", "read"), ("c2", "audited_rg")] {
        let call = ToolCallSpec::new(ToolCallId::from_string(cid), name, json!({}));
        let next = ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) }));
        scope.wrap_tool_call(&pctx, &tctx, call, next).await.unwrap();
    }

    hub.send_to_leader(&sub_id, "inspector", SubagentMessageKind::Finding, "found target")
        .await
        .unwrap();
    hub.steer_subagent(&sub_id, "double check caller", "leader")
        .await
        .unwrap();

    let snaps = hub.snapshot(Some(&sub_id));
    assert_eq!(snaps.len(), 1);
    let snap = &snaps[0];
    assert_eq!(snap.tool_calls, 2);
    assert_eq!(snap.last_tool.as_deref(), Some("audited_rg"));
    assert_eq!(snap.message_count, 1);
    assert_eq!(snap.steering_count, 1);
    assert!(snap.elapsed_secs <= 5);
    assert!(snap.last_event_age_secs <= 5);

    // Verify lifecycle ring captured spawn + transport attach + 2 tool calls + message + steer.
    let slice = hub.events_since(0);
    let kinds: Vec<SubagentLifecycleEventKind> = slice.events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            SubagentLifecycleEventKind::Spawned,
            SubagentLifecycleEventKind::StatusChanged,
            SubagentLifecycleEventKind::ToolCall,
            SubagentLifecycleEventKind::ToolCall,
            SubagentLifecycleEventKind::MessageToLeader,
            SubagentLifecycleEventKind::Steered,
        ]
    );

    // Backward-compatible deserialization of legacy SubagentSnapshot JSON without health fields.
    let legacy_json = json!({
        "subagent_id": "sub-legacy-1",
        "role": "worker",
        "executor": "native",
        "status": "completed",
        "task_preview": "old task",
        "steering_count": 0,
        "message_count": 1
    });
    let legacy: SubagentSnapshot =
        serde_json::from_value(legacy_json).expect("legacy SubagentSnapshot must deserialize");
    assert_eq!(legacy.elapsed_secs, 0);
    assert_eq!(legacy.tool_calls, 0);
    assert_eq!(legacy.last_tool, None);
    assert_eq!(legacy.last_event_age_secs, 0);
}

#[tokio::test]
async fn wait_subagent_tool_compacts_historical_subagents_tool_calls_and_evidence_ids() {
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let spec_max = wait_tool.spec().parameters_schema["properties"]["timeout_secs"]["maximum"]
        .as_u64()
        .expect("timeout_secs maximum schema field");
    assert_eq!(spec_max, 600);

    let old_id = hub.allocate_id("old-done");
    let active_id = hub.allocate_id("active");
    let fresh_id = hub.allocate_id("fresh-done");
    for (id, role) in [
        (&old_id, "old-done"),
        (&active_id, "active"),
        (&fresh_id, "fresh-done"),
    ] {
        hub.pre_register_pending(
            id.clone(),
            role.to_owned(),
            "native".to_owned(),
            format!("task for {role}"),
        );
    }

    // Settle `old_id` with a bloated 40-item evidence_event_ids list before taking cursor.
    let old_eids: Vec<String> = (0..40).map(|i| format!("old-ev-{i}")).collect();
    hub.finish(
        &old_id,
        SubagentStatus::Completed,
        Some(SubagentOutcome {
            summary: "old historical summary".to_owned(),
            evidence_event_ids: old_eids,
            file_line_refs: Vec::new(),
            used_steps: 20,
            used_tokens: 1000,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        }),
    );
    let cursor = hub.latest_event_seq();

    // Emit noisy ToolCall heartbeats on `active_id` and finish `fresh_id` after `cursor`.
    for _ in 0..8 {
        hub.record_tool_activity(&active_id, "bash_pty", None);
    }
    let fresh_eids: Vec<String> = (0..15).map(|i| format!("fresh-ev-{i}")).collect();
    hub.finish(
        &fresh_id,
        SubagentStatus::Completed,
        Some(SubagentOutcome {
            summary: "fresh completion".to_owned(),
            evidence_event_ids: fresh_eids,
            file_line_refs: Vec::new(),
            used_steps: 5,
            used_tokens: 200,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        }),
    );

    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("leader"),
        std::env::temp_dir(),
    );
    let out = wait_tool
        .execute(
            json!({
                "timeout_secs": 600,
                "wake_on_message": true,
                "wait_any": true,
                "after_seq": cursor
            }),
            &tctx,
        )
        .await
        .expect("compacted wait_subagent succeeds");
    let parsed: WaitSubagentResult = serde_json::from_str(&out.content).unwrap();

    // `old_id` completed at/before `cursor` and must be omitted from the incremental snapshot.
    assert_eq!(parsed.omitted_historical_subagents, 1);
    assert_eq!(out.metadata["omitted_historical_subagents"], json!(1));
    assert_eq!(parsed.subagents.len(), 2);
    // Active (Running) subagent must be sorted ahead of terminal subagents.
    assert_eq!(parsed.subagents[0].subagent_id, active_id);
    assert_eq!(parsed.subagents[0].status, SubagentStatus::Running);
    assert_eq!(parsed.subagents[0].tool_calls, 8);
    assert_eq!(parsed.subagents[1].subagent_id, fresh_id);
    assert_eq!(parsed.subagents[1].status, SubagentStatus::Completed);
    // Trailing evidence_event_ids capped at 3.
    let fresh_outcome = parsed.subagents[1].outcome.as_ref().expect("fresh outcome");
    assert_eq!(
        fresh_outcome.evidence_event_ids,
        vec![
            "fresh-ev-12".to_owned(),
            "fresh-ev-13".to_owned(),
            "fresh-ev-14".to_owned()
        ]
    );
    // Noisy ToolCall heartbeats filtered from tool-facing events while preserving Completed,
    // and raw hub ring still retains ToolCall events for internal consumers.
    assert!(
        parsed
            .events
            .iter()
            .all(|e| e.kind != SubagentLifecycleEventKind::ToolCall)
    );
    assert!(
        parsed
            .events
            .iter()
            .any(|e| e.subagent_id == fresh_id && e.kind == SubagentLifecycleEventKind::Completed)
    );
    assert!(
        hub.events_since(cursor)
            .events
            .iter()
            .any(|e| e.kind == SubagentLifecycleEventKind::ToolCall)
    );

    // Explicitly querying an older terminal subagent by `subagent_id` still returns it
    // (with capped evidence_event_ids).
    let targeted_out = wait_tool
        .execute(
            json!({
                "subagent_id": old_id,
                "timeout_secs": 5,
                "after_seq": cursor
            }),
            &tctx,
        )
        .await
        .expect("targeted wait_subagent succeeds");
    let targeted: WaitSubagentResult = serde_json::from_str(&targeted_out.content).unwrap();
    assert_eq!(targeted.omitted_historical_subagents, 0);
    assert_eq!(targeted.subagents.len(), 1);
    assert_eq!(targeted.subagents[0].subagent_id, old_id);
    assert_eq!(
        targeted.subagents[0]
            .outcome
            .as_ref()
            .expect("old outcome")
            .evidence_event_ids,
        vec![
            "old-ev-37".to_owned(),
            "old-ev-38".to_owned(),
            "old-ev-39".to_owned()
        ]
    );
}

#[tokio::test]
async fn wait_subagent_delivers_full_summary_once_then_folds_repeat_echoes_without_after_seq() {
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("leader"),
        std::env::temp_dir(),
    );
    let sid = hub.allocate_id("worker-repeat");
    hub.pre_register_pending(
        sid.clone(),
        "worker-repeat".to_owned(),
        "native".to_owned(),
        "t".to_owned(),
    );
    let long_summary = format!("First line headline\n{}", "salvaged-detail ".repeat(40));
    hub.finish(
        &sid,
        SubagentStatus::Aborted,
        Some(SubagentOutcome {
            summary: long_summary.clone(),
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: 20,
            used_tokens: 15800,
            serialized_due_to_429: false,
            aborted: true,
            subagent_id: Some(sid.clone()),
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        }),
    );

    // 1st wait_subagent (without after_seq) MUST deliver the full summary verbatim.
    let first_out = wait_tool
        .execute(json!({"wait_any": true, "timeout_secs": 5}), &tctx)
        .await
        .expect("first wait succeeds");
    let first: WaitSubagentResult = serde_json::from_str(&first_out.content).unwrap();
    assert_eq!(
        first.subagents[0].outcome.as_ref().unwrap().summary,
        long_summary
    );

    // 2nd wait_subagent (still omitting after_seq) folds the repeat echo to a 1-line stub.
    let second_out = wait_tool
        .execute(json!({"wait_any": true, "timeout_secs": 5}), &tctx)
        .await
        .expect("second wait succeeds");
    let second: WaitSubagentResult = serde_json::from_str(&second_out.content).unwrap();
    let folded = &second.subagents[0].outcome.as_ref().unwrap().summary;
    assert!(
        folded.contains("[already reported in prior wait_subagent"),
        "expected folded stub, got: {folded}"
    );
    assert!(folded.len() < 260);

    // Targeted query by subagent_id still returns the full summary on demand.
    let targeted_out = wait_tool
        .execute(json!({"subagent_id": sid, "timeout_secs": 5}), &tctx)
        .await
        .expect("targeted wait succeeds");
    let targeted: WaitSubagentResult = serde_json::from_str(&targeted_out.content).unwrap();
    assert_eq!(
        targeted.subagents[0].outcome.as_ref().unwrap().summary,
        long_summary
    );
}
