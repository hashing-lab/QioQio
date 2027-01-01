use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BudgetLimits, ChatMessage, CoreResult, DefaultSessionState, ExecutorKind,
    ExecutorRegistry, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext,
    PluginContext, Role, SessionId, SessionState, Tool, ToolContext, ToolRegistry,
};
use qioqio_llm::MockLlmProvider;
use qioqio_tools::{
    SpawnSubagentTool, SubagentIsolation, SubagentOutcome, SubagentRequest, SubagentStrategy,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Notify;

use super::comm::SubagentStatus;
use super::types::{
    MultiAgentOrchestratorConfig, NativeSubagentRuntime, OrchestratorRuntimeOptions,
    RoomMemberDispatcher, RoomMemberMemoryAction, RoomMemberMemoryOutcome,
    RoomMemberMemoryRequest,
};
use super::MultiAgentOrchestratorPlugin;

type DispatchedRecord = (String, String, SubagentIsolation);
type SteerRecord = (String, Option<String>, bool);
type MemoryRecord = (String, RoomMemberMemoryRequest);

struct MockRoomDispatcher {
    members: Vec<String>,
    dispatched: Arc<Mutex<Vec<DispatchedRecord>>>,
    steered: Arc<Mutex<Vec<SteerRecord>>>,
    memory_ops: Arc<Mutex<Vec<MemoryRecord>>>,
    gate_started: Option<Arc<Notify>>,
    gate_release: Option<Arc<Notify>>,
}

impl MockRoomDispatcher {
    fn new(members: &[&str]) -> Self {
        Self {
            members: members.iter().map(|s| (*s).to_owned()).collect(),
            dispatched: Arc::new(Mutex::new(Vec::new())),
            steered: Arc::new(Mutex::new(Vec::new())),
            memory_ops: Arc::new(Mutex::new(Vec::new())),
            gate_started: None,
            gate_release: None,
        }
    }

    fn with_gate(mut self, started: Arc<Notify>, release: Arc<Notify>) -> Self {
        self.gate_started = Some(started);
        self.gate_release = Some(release);
        self
    }
}

#[async_trait]
impl RoomMemberDispatcher for MockRoomDispatcher {
    fn has_member(&self, handle_or_role: &str) -> bool {
        let norm = handle_or_role.trim().trim_start_matches('@');
        self.members.iter().any(|m| m.eq_ignore_ascii_case(norm))
    }

    fn members_summary(&self) -> String {
        self.members
            .iter()
            .map(|m| format!("- @{m} (native)"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn dispatch_member(
        &self,
        handle: &str,
        req: &SubagentRequest,
        _force_read_only: bool,
        cancel: tokio_util::sync::CancellationToken,
    ) -> CoreResult<SubagentOutcome> {
        self.dispatched
            .lock()
            .unwrap()
            .push((handle.to_owned(), req.task.clone(), req.isolation));
        if let Some(started) = &self.gate_started {
            started.notify_waiters();
        }
        if let Some(release) = &self.gate_release {
            tokio::select! {
                _ = release.notified() => {}
                _ = cancel.cancelled() => {
                    return Ok(SubagentOutcome {
                        summary: format!("@{handle} cancelled"),
                        evidence_event_ids: Vec::new(),
                        file_line_refs: Vec::new(),
                        used_steps: 0,
                        used_tokens: 0,
                        serialized_due_to_429: false,
                        aborted: true,
                        subagent_id: None,
                        effective_model_tier: req.model_tier,
                        frontier_slot_busy: false,
                        branch_group_id: req.branch_group_id.clone(),
                    });
                }
            }
        }
        Ok(SubagentOutcome {
            summary: format!("@{handle} finished: {}", req.task),
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: 2,
            used_tokens: 42,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: req.model_tier,
            frontier_slot_busy: false,
            branch_group_id: req.branch_group_id.clone(),
        })
    }

    async fn steer_member(
        &self,
        handle: &str,
        message: Option<&str>,
        cancel: bool,
    ) -> CoreResult<bool> {
        if !self.has_member(handle) {
            return Ok(false);
        }
        self.steered
            .lock()
            .unwrap()
            .push((handle.to_owned(), message.map(str::to_owned), cancel));
        Ok(true)
    }

    async fn manage_member_memory(
        &self,
        handle: &str,
        req: &RoomMemberMemoryRequest,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> CoreResult<RoomMemberMemoryOutcome> {
        let norm = handle.trim().trim_start_matches('@');
        if !self.has_member(norm) {
            return Err(qioqio_core::CoreError::NotFound(format!(
                "member '@{norm}' not found"
            )));
        }
        self.memory_ops
            .lock()
            .unwrap()
            .push((norm.to_owned(), req.clone()));
        Ok(RoomMemberMemoryOutcome {
            member_id: format!("m-{norm}"),
            handle: norm.to_owned(),
            executor: "native".to_owned(),
            action: req.action,
            applied: true,
            runtime_active: false,
            is_busy: false,
            before_messages: 6,
            after_messages: match req.action {
                RoomMemberMemoryAction::Inspect => 6,
                RoomMemberMemoryAction::Clear => 0,
                RoomMemberMemoryAction::NewSession => usize::from(req.memory.is_some()),
                RoomMemberMemoryAction::Rewrite => 1 + req.keep_recent.unwrap_or(0),
                RoomMemberMemoryAction::Compact => 1 + req.keep_recent.unwrap_or(4),
            },
            before_estimated_tokens: 900,
            after_estimated_tokens: 120,
            last_seen_seq: if req.replay_room_history { 0 } else { 10 },
            room_latest_seq: 10,
            checkpoint_event_id: Some("ev-ckpt-1".to_owned()),
            archived_session_dir: (req.action == RoomMemberMemoryAction::NewSession)
                .then(|| "/tmp/archived".to_owned()),
            summary: req.memory.clone(),
            recent_messages: Vec::new(),
            note: None,
        })
    }
}

fn make_req(task: &str, roster_role: Option<&str>, isolation: SubagentIsolation) -> SubagentRequest {
    SubagentRequest {
        task: task.to_owned(),
        executor: "native".to_owned(),
        strategy: SubagentStrategy::StaticSearch,
        max_steps: Some(4),
        max_tokens: None,
        token_budget_pct: Some(20),
        compaction_max_tokens: None,
        target_files: Vec::new(),
        roster_role: roster_role.map(str::to_owned),
        context_notes: None,
        work_dir: None,
        max_wall_secs: Some(30),
        env: BTreeMap::new(),
        model_tier: None,
        resume_subagent_id: None,
        branch_group_id: None,
        cancel_siblings_on_success: false,
        isolation,
    }
}

#[tokio::test]
async fn named_room_member_dispatch_wait_any_and_steer_work_via_existing_tools() {
    let ws = TempDir::new().unwrap();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let dispatcher = Arc::new(
        MockRoomDispatcher::new(&["coder", "reviewer"])
            .with_gate(Arc::clone(&started), Arc::clone(&release)),
    );

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_room_dispatcher(dispatcher.clone()),
    );

    let tools = plugin.tools();
    let spawn_tool = tools
        .iter()
        .find(|t| t.spec().name == "spawn_subagent")
        .expect("spawn_subagent registered");
    let steer_tool = tools
        .iter()
        .find(|t| t.spec().name == "steer_subagent")
        .expect("steer_subagent registered");
    let wait_tool = tools
        .iter()
        .find(|t| t.spec().name == "wait_subagent")
        .expect("wait_subagent registered");

    // Verify isolation parameter is exposed when room_dispatcher is present.
    let spawn_props = spawn_tool
        .spec()
        .parameters_schema
        .get("properties")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap();
    assert!(
        spawn_props.contains_key("isolation"),
        "expected isolation property when room_dispatcher is bound"
    );

    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("lead"), ws.path().to_path_buf());

    // Launch @coder in background with worktree isolation.
    let started_fut = started.notified();
    let bg_out = spawn_tool
        .execute(
            json!({
                "task": "Refactor oauth refresh",
                "roster_role": "@coder",
                "background": true,
                "isolation": "worktree"
            }),
            &ctx,
        )
        .await
        .unwrap();
    let subagent_id = bg_out.metadata["subagent_id"].as_str().unwrap().to_owned();
    tokio::time::timeout(Duration::from_secs(2), started_fut)
        .await
        .expect("room member dispatch entered");

    // Verify comm_hub recorded the running room_member entry.
    let running_snap = plugin.comm_hub().snapshot(Some(&subagent_id)).pop().unwrap();
    assert_eq!(running_snap.role, "coder");
    assert_eq!(running_snap.executor, "room_member");
    assert_eq!(running_snap.status, SubagentStatus::Running);

    // Steer via @handle AND cancel via subagent_id.
    let steer_out = steer_tool
        .execute(
            json!({
                "target": "@coder",
                "message": "Keep token expiry backwards compatible"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(steer_out.metadata["mode"], json!("room_member_steering"));

    let cancel_out = steer_tool
        .execute(
            json!({
                "target": subagent_id,
                "cancel": true,
                "message": "switching approach"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(cancel_out.metadata["cancelled"], json!(true));
    assert_eq!(cancel_out.metadata["mode"], json!("room_member_cancelled"));

    // Release the mock task and verify wait_subagent(wait_any=true) wakes immediately.
    release.notify_waiters();
    let wait_out = wait_tool
        .execute(json!({ "wait_any": true, "timeout_secs": 5 }), &ctx)
        .await
        .unwrap();
    assert_eq!(wait_out.metadata["any_completed"], json!(true));
    assert_eq!(wait_out.metadata["timed_out"], json!(false));

    let dispatched = dispatcher.dispatched.lock().unwrap().clone();
    assert_eq!(
        dispatched,
        vec![(
            "coder".to_owned(),
            "Refactor oauth refresh".to_owned(),
            SubagentIsolation::Worktree,
        )]
    );
    let steered = dispatcher.steered.lock().unwrap().clone();
    assert_eq!(
        steered,
        vec![
            (
                "coder".to_owned(),
                Some("Keep token expiry backwards compatible".to_owned()),
                false
            ),
            (
                "coder".to_owned(),
                Some("switching approach".to_owned()),
                true
            ),
        ]
    );
}

#[tokio::test]
async fn ephemeral_subagent_fallback_does_not_invoke_room_dispatcher() {
    let ws = TempDir::new().unwrap();
    let dispatcher = Arc::new(MockRoomDispatcher::new(&["coder", "reviewer"]));
    let llm = Arc::new(MockLlmProvider::new("ephemeral-mock"));
    llm.push_text("ephemeral worker answer");
    llm.push_text("ephemeral unknown-role answer");

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(llm.clone(), reg);
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_room_dispatcher(dispatcher.clone()),
    );
    let delegate = plugin.subagent_delegate();
    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("lead"), ws.path().to_path_buf());

    // 1. Omitted roster_role -> private ephemeral subagent.
    let out1 = delegate
        .spawn(&ctx, make_req("private grep task", None, SubagentIsolation::Shared))
        .await
        .unwrap();
    assert_eq!(out1.summary, "ephemeral worker answer");

    // 2. Non-room roster_role -> private ephemeral subagent.
    let out2 = delegate
        .spawn(
            &ctx,
            make_req("unnamed role task", Some("ephemeral_scout"), SubagentIsolation::Shared),
        )
        .await
        .unwrap();
    assert_eq!(out2.summary, "ephemeral unknown-role answer");

    assert!(
        dispatcher.dispatched.lock().unwrap().is_empty(),
        "ephemeral fallback must never invoke room_dispatcher"
    );
    assert_eq!(llm.request_count(), 2);

    // 3. Matching named room member DOES invoke room_dispatcher (and not native llm).
    let out3 = delegate
        .spawn(
            &ctx,
            make_req("review patch", Some("reviewer"), SubagentIsolation::Shared),
        )
        .await
        .unwrap();
    assert_eq!(out3.summary, "@reviewer finished: review patch");
    assert_eq!(llm.request_count(), 2);
    assert_eq!(dispatcher.dispatched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn spawn_subagent_spec_unchanged_without_room_dispatcher_and_before_model_preserves_prefix() {
    let ws = TempDir::new().unwrap();
    let plugin_without_room = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default().with_expose_spawn_subagent_tool(true),
    );
    let tool_spec_without = plugin_without_room
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "spawn_subagent")
        .unwrap()
        .spec();

    // Must match a plain SpawnSubagentTool with default expose_room_isolation=false bit-for-bit.
    let baseline = SpawnSubagentTool::new(plugin_without_room.subagent_delegate())
        .with_caps(
            qioqio_tools::DEFAULT_SUBAGENT_MAX_STEPS,
            qioqio_tools::MAX_SUBAGENT_TOKEN_BUDGET_PCT,
        )
        .with_max_wall_secs_cap(120)
        .spec();
    assert_eq!(
        serde_json::to_value(&tool_spec_without).unwrap(),
        serde_json::to_value(&baseline).unwrap(),
        "SpawnSubagentTool::spec() must stay bit-for-bit identical when room_dispatcher is None"
    );
    assert!(
        !tool_spec_without
            .parameters_schema
            .get("properties")
            .and_then(|v| v.as_object())
            .unwrap()
            .contains_key("isolation")
    );

    // When room_dispatcher is present, before_model appends <room_members> to dynamic user tail
    // without touching system messages.
    let dispatcher = Arc::new(MockRoomDispatcher::new(&["coder", "reviewer"]));
    let plugin_with_room = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_room_dispatcher(dispatcher);

    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("lead"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut messages = vec![
        ChatMessage::system("STATIC_PREFIX"),
        ChatMessage::user("Coordinate the room"),
    ];
    let tools_list = Vec::new();
    let mut visible_mask = None;
    let pinned_constraints = Vec::new();
    let mut model_ctx = ModelHookContext {
        step: 0,
        static_system_prefix: "STATIC_PREFIX",
        messages: &mut messages,
        tools: &tools_list,
        visible_tool_mask: &mut visible_mask,
        pinned_constraints: &pinned_constraints,
        role: "lead",
    };

    plugin_with_room
        .before_model(&pctx, &mut model_ctx)
        .await
        .unwrap();

    assert_eq!(messages[0].role, Role::System);
    assert_eq!(
        messages[0].content, "STATIC_PREFIX",
        "before_model must NEVER mutate static system prefix"
    );
    let room_msg = messages
        .iter()
        .skip(1)
        .find(|m| m.content.contains("<room_members>"))
        .expect("expected dynamic <room_members> message after static system prefix");
    assert!(room_msg.content.contains("@coder"));
    assert!(room_msg.content.contains("@reviewer"));
    assert!(room_msg.content.contains("manage_room_member_memory"));
}

#[tokio::test]
async fn manage_room_member_memory_tool_is_lead_only_and_validates_all_actions() {
    let ws = TempDir::new().unwrap();

    // Without room_dispatcher, `manage_room_member_memory` must NOT be exposed at all.
    let plugin_no_room = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(OrchestratorRuntimeOptions::default().with_expose_spawn_subagent_tool(true));
    assert!(
        !plugin_no_room
            .tools()
            .iter()
            .any(|t| t.spec().name == "manage_room_member_memory"),
        "manage_room_member_memory must not mount outside a Room Lead"
    );

    // With room_dispatcher, `manage_room_member_memory` is mounted and routes all 5 actions.
    let dispatcher = Arc::new(MockRoomDispatcher::new(&["coder", "reviewer"]));
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_room_dispatcher(dispatcher.clone()),
    );
    let mem_tool = plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "manage_room_member_memory")
        .expect("manage_room_member_memory tool mounted for Room Lead");
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("lead"), ws.path().to_path_buf());

    // `rewrite` without `memory` must fail validation.
    assert!(
        mem_tool
            .execute(json!({"member": "coder", "action": "rewrite"}), &tctx)
            .await
            .is_err()
    );
    // Unknown action must fail validation.
    assert!(
        mem_tool
            .execute(json!({"member": "coder", "action": "delete_all"}), &tctx)
            .await
            .is_err()
    );

    for (args, expected_action) in [
        (
            json!({"member": "@coder", "action": "inspect"}),
            RoomMemberMemoryAction::Inspect,
        ),
        (
            json!({"member": "coder", "action": "compact", "keep_recent": 2, "target_tokens": 1024}),
            RoomMemberMemoryAction::Compact,
        ),
        (
            json!({"member": "coder", "action": "rewrite", "memory": "Focus strictly on parser tests.", "keep_recent": 1}),
            RoomMemberMemoryAction::Rewrite,
        ),
        (
            json!({"member": "reviewer", "action": "clear", "force": true}),
            RoomMemberMemoryAction::Clear,
        ),
        (
            json!({"member": "reviewer", "action": "new_session", "memory": "Fresh review brief"}),
            RoomMemberMemoryAction::NewSession,
        ),
    ] {
        let out = mem_tool.execute(args, &tctx).await.expect("memory op");
        assert!(!out.is_error);
        let parsed: RoomMemberMemoryOutcome =
            serde_json::from_str(&out.content).expect("outcome json");
        assert_eq!(parsed.action, expected_action);
        assert!(parsed.applied);
    }

    let recorded = dispatcher.memory_ops.lock().unwrap();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[0].0, "coder");
    assert_eq!(recorded[0].1.action, RoomMemberMemoryAction::Inspect);
    assert_eq!(recorded[2].1.memory.as_deref(), Some("Focus strictly on parser tests."));
    assert!(recorded[3].1.force);
    assert_eq!(recorded[4].1.action, RoomMemberMemoryAction::NewSession);
    assert_eq!(recorded[4].1.memory.as_deref(), Some("Fresh review brief"));
}
