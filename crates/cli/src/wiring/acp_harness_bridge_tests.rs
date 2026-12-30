use super::*;
use qioqio_adapters::AcpPermissionRequest;
use qioqio_core::{
    BudgetLimits, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog, SessionId,
    SessionState, TaskId, TokenUsage, ToolOutput,
};
use qioqio_plugins::m17_radix_control::RadixControlConfig;
use qioqio_profiles::ProfileConfig;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::wiring::acp_guard::AcpPolicyGuard;

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_task(role: &str, prompt: &str) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt: prompt.to_owned(),
        role: role.to_owned(),
        static_system_prefix: String::new(),
        model: String::new(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    }
}

fn make_exec_ctx(dir: &Path) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let mut env = BTreeMap::new();
    env.insert("QIOQIO_SESSION_DIR".to_owned(), dir.display().to_string());
    env.insert(
        "QIOQIO_ASSET_SESSION_DIR".to_owned(),
        dir.join("assets").display().to_string(),
    );
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: qioqio_core::AgentId::from_string("worker"),
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        session,
        event_log: log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env,
        cancel_rx: None,
    }
}

#[test]
fn normalize_acp_tool_names_maps_external_variants() {
    assert_eq!(normalize_acp_tool_name("Read"), "read");
    assert_eq!(normalize_acp_tool_name("read_text_file"), "read");
    assert_eq!(normalize_acp_tool_name("Bash"), "bash");
    assert_eq!(normalize_acp_tool_name("ExecuteCommand"), "executecommand");
    assert_eq!(normalize_acp_tool_name("execute_command"), "bash");
    assert_eq!(normalize_acp_tool_name("Grep"), "grep");
    assert_eq!(normalize_acp_tool_name("Glob"), "glob");
    assert_eq!(normalize_acp_tool_name("EditFile"), "edit");
    assert_eq!(
        normalize_acp_tool_name("mcp__qioqio-harness__fact_search"),
        "fact_search"
    );
    assert_eq!(
        normalize_acp_tool_name("mcp__qioqio-harness__asset_write"),
        "asset_write"
    );
}

#[test]
fn defer_execute_tool_unwraps_harness_and_blackboard_identities() {
    let bb_req = AcpPermissionRequest {
        session_id: "s1".to_owned(),
        tool_call_id: "tc1".to_owned(),
        title: "DeferExecuteTool".to_owned(),
        tool_name: Some("DeferExecuteTool".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({
            "toolName": "mcp__qioqio-blackboard__bb_list",
            "params": {}
        })),
        options: Vec::new(),
    };
    assert_eq!(AcpPolicyGuard::bb_tool_identity(&bb_req), Some(true));

    let fact_ro = AcpPermissionRequest {
        session_id: "s1".to_owned(),
        tool_call_id: "tc2".to_owned(),
        title: "DeferExecuteTool".to_owned(),
        tool_name: Some("DeferExecuteTool".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({
            "toolName": "mcp__qioqio-harness__fact_search",
            "params": { "query": "test" }
        })),
        options: Vec::new(),
    };
    assert_eq!(
        AcpPolicyGuard::harness_control_tool_identity(&fact_ro),
        Some(true)
    );
    assert!(!AcpPolicyGuard::is_harness_memory_write_tool(&fact_ro));

    let asset_wr = AcpPermissionRequest {
        session_id: "s1".to_owned(),
        tool_call_id: "tc3".to_owned(),
        title: "DeferExecuteTool".to_owned(),
        tool_name: Some("DeferExecuteTool".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({
            "toolName": "mcp__qioqio-harness__asset_write",
            "params": { "mode": "put", "title": "t" }
        })),
        options: Vec::new(),
    };
    assert_eq!(
        AcpPolicyGuard::harness_control_tool_identity(&asset_wr),
        Some(false)
    );
    assert!(AcpPolicyGuard::is_harness_memory_write_tool(&asset_wr));
}

#[tokio::test]
async fn thought_guard_triggers_steering_and_resets_on_tool_call() {
    let cfg = AcpOuterLoopConfig {
        compaction_max_tokens: 0,
        thought_max_chars: 20,
        thought_max_secs: 0,
        max_interventions: 4,
        rollover_min_tool_steps: 2,
        steer_cooldown_secs: 0,
        steer_min_tool_steps: 0,
        steer_min_stagnation_steps: 0,
    };
    let bridge = AcpOuterLoopBridge::new(cfg, None, None, None, None, None);

    // 10 chars -> Continue
    let act1 = bridge
        .on_event(AcpObservedEvent::ThoughtChunk {
            text: "0123456789".to_owned(),
        })
        .await;
    assert_eq!(act1, AcpSupervisorAction::Continue);

    // Tool call resets thought burst counter
    let _ = bridge
        .on_event(AcpObservedEvent::ToolCall {
            call_id: "c1".to_owned(),
            tool_name: "Read".to_owned(),
            arguments: json!({"path": "a.rs"}),
        })
        .await;

    // 15 chars after reset -> still Continue
    let act2 = bridge
        .on_event(AcpObservedEvent::ThoughtChunk {
            text: "a".repeat(15),
        })
        .await;
    assert_eq!(act2, AcpSupervisorAction::Continue);

    // +10 chars -> exceeds 20 -> CancelForSteering
    let act3 = bridge
        .on_event(AcpObservedEvent::ThoughtChunk {
            text: "b".repeat(10),
        })
        .await;
    assert!(matches!(
        act3,
        AcpSupervisorAction::CancelForSteering { .. }
    ));
    assert!(bridge.take_pending_action().is_some());
}

#[tokio::test]
async fn m05_rollover_triggers_on_provider_usage_and_emits_compaction_checkpoint() {
    let tmp = TempDirGuard::new("qioqio-acp-rollover");
    let ctx = make_exec_ctx(tmp.path());
    let cfg = AcpOuterLoopConfig {
        compaction_max_tokens: 1000,
        thought_max_chars: 0,
        thought_max_secs: 0,
        max_interventions: 4,
        rollover_min_tool_steps: 2,
        steer_cooldown_secs: 0,
        steer_min_tool_steps: 0,
        steer_min_stagnation_steps: 0,
    };
    let bridge = AcpOuterLoopBridge::new(cfg, None, None, None, None, None);
    let mut task = make_task("worker", "audit main.rs");
    bridge.prepare_initial_task(&mut task, &ctx).await;

    // Simulate 2 read tool steps so rollover cooldown is satisfied and inspected files ledger populates
    for i in 1..=2 {
        let cid = format!("c{i}");
        let args = json!({"path": format!("src/file_{i}.rs")});
        let _ = ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                qioqio_core::ExecutorKind::Acp {
                    adapter: "codebuddy-acp".to_owned(),
                },
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string(cid.clone()),
                    tool_name: "Read".to_owned(),
                    arguments: args.clone(),
                },
            ))
            .await;
        let _ = bridge
            .on_event(AcpObservedEvent::ToolCall {
                call_id: cid.clone(),
                tool_name: "Read".to_owned(),
                arguments: args,
            })
            .await;
        let _ = bridge
            .on_event(AcpObservedEvent::ToolResult {
                call_id: cid,
                tool_name: "Read".to_owned(),
                output: ToolOutput::ok("fn main() {}".to_owned()),
                duration_ms: 5,
            })
            .await;
    }

    // Usage exceeds threshold -> triggers CancelForRollover
    let act = bridge
        .on_event(AcpObservedEvent::Usage {
            used: 1500,
            size: 1_000_000,
            usage: TokenUsage {
                input_tokens: 1500,
                output_tokens: 40,
                ..TokenUsage::default()
            },
            is_provider_usage: true,
        })
        .await;
    let reason = match act {
        AcpSupervisorAction::CancelForRollover { reason } => reason,
        other => panic!("expected CancelForRollover, got {other:?}"),
    };

    let handoff = bridge
        .build_m05_rollover_handoff("audit main.rs", &ctx, &reason)
        .await;
    assert!(handoff.contains("[QioQio M05 Context Rollover #1"));
    assert!(handoff.contains("src/file_1.rs"));
    let all = ctx.event_log.all_events().await.expect("events");
    assert!(
        all.iter()
            .any(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. })),
        "expected CompactionCheckpoint event in log"
    );
}

#[tokio::test]
async fn m17_shadow_observer_triggers_steering_on_passive_read_stagnation() {
    let tmp = TempDirGuard::new("qioqio-acp-m17");
    let ctx = make_exec_ctx(tmp.path());
    let rcfg = RadixControlConfig {
        stagnation_steps_nudge: 3,
        mapper_enabled: false,
        trace_enabled: false,
        state_path: Some(tmp.path().join("radix_state.json")),
        ..RadixControlConfig::default()
    };
    let m17 = Arc::new(RadixControlPlugin::new(rcfg));
    let _ = ProfileConfig::default();

    let cfg = AcpOuterLoopConfig {
        compaction_max_tokens: 0,
        thought_max_chars: 0,
        thought_max_secs: 0,
        max_interventions: 4,
        rollover_min_tool_steps: 2,
        steer_cooldown_secs: 0,
        steer_min_tool_steps: 0,
        steer_min_stagnation_steps: 0,
    };
    let bridge = AcpOuterLoopBridge::new(cfg, None, None, None, None, Some(m17));
    let mut task = make_task("worker", "verify bug");
    bridge.prepare_initial_task(&mut task, &ctx).await;

    let mut steered = None;
    for i in 1..=6 {
        let cid = format!("r{i}");
        let args = json!({"path": format!("src/mod_{i}.rs")});
        let _ = bridge
            .on_event(AcpObservedEvent::ToolCall {
                call_id: cid.clone(),
                tool_name: "Read".to_owned(),
                arguments: args,
            })
            .await;
        let act = bridge
            .on_event(AcpObservedEvent::ToolResult {
                call_id: cid,
                tool_name: "Read".to_owned(),
                output: ToolOutput::ok(format!("// line {i}\nfn f{i}() {{}}")),
                duration_ms: 3,
            })
            .await;
        if let AcpSupervisorAction::CancelForSteering { prompt, .. } = act {
            steered = Some(prompt);
            break;
        }
    }
    let prompt = steered.expect("expected M17 shadow observer to trigger CancelForSteering");
    assert!(prompt.contains("[QioQio M17 Radix Steering]"));
}

#[test]
fn passive_fact_recall_does_not_trigger_hard_acp_cancel() {
    assert!(!should_hard_cancel_for_directive(
        ExternalSteeringKind::PassiveFactRecall
    ));
    assert!(should_hard_cancel_for_directive(
        ExternalSteeringKind::StagnationNudge {
            stagnation_steps: 12,
            repeat_count: 0,
        }
    ));
    assert!(should_hard_cancel_for_directive(
        ExternalSteeringKind::Stage2Transition
    ));
    assert!(summarize_steering_reason("[Radix Stage 2] Pivot now\nline 2")
        .starts_with("m17_radix_steering: [Radix Stage 2]"));
}

#[tokio::test]
async fn m17_acp_min_stagnation_threshold_suppresses_early_nudge_until_reached() {
    let tmp = TempDirGuard::new("qioqio-acp-m17-minstag");
    let ctx = make_exec_ctx(tmp.path());
    let rcfg = RadixControlConfig {
        stagnation_steps_nudge: 3,
        mapper_enabled: false,
        trace_enabled: false,
        state_path: Some(tmp.path().join("radix_state.json")),
        ..RadixControlConfig::default()
    };
    let m17 = Arc::new(RadixControlPlugin::new(rcfg));
    let cfg = AcpOuterLoopConfig {
        compaction_max_tokens: 0,
        thought_max_chars: 0,
        thought_max_secs: 0,
        max_interventions: 4,
        rollover_min_tool_steps: 2,
        steer_cooldown_secs: 0,
        steer_min_tool_steps: 0,
        steer_min_stagnation_steps: 8,
    };
    let bridge = AcpOuterLoopBridge::new(cfg, None, None, None, None, Some(m17));
    let mut task = make_task("worker", "verify bug");
    bridge.prepare_initial_task(&mut task, &ctx).await;

    let mut triggered_step = None;
    for i in 1..=10 {
        let cid = format!("r{i}");
        let args = json!({"path": format!("src/mod_{i}.rs")});
        let _ = bridge
            .on_event(AcpObservedEvent::ToolCall {
                call_id: cid.clone(),
                tool_name: "Read".to_owned(),
                arguments: args,
            })
            .await;
        let act = bridge
            .on_event(AcpObservedEvent::ToolResult {
                call_id: cid,
                tool_name: "Read".to_owned(),
                output: ToolOutput::ok(format!("// line {i}\nfn f{i}() {{}}")),
                duration_ms: 3,
            })
            .await;
        if matches!(act, AcpSupervisorAction::CancelForSteering { .. }) {
            triggered_step = Some(i);
            break;
        }
    }
    assert_eq!(
        triggered_step,
        Some(8),
        "ACP bridge must hold off hard cancel until steer_min_stagnation_steps (8) rather than firing at M17 native default (3)"
    );
}
