use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BudgetLimits, CoreResult, ExecutorRegistry, FinishReason, HarnessPlugin,
    InMemoryBlackboardStore, LlmProvider, LlmRequest, LlmResponse, Role, SessionId, TokenUsage,
    Tool, ToolCallId, ToolCallSpec, ToolContext, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_tools::{SubagentRequest, SubagentStrategy};
use serde_json::json;

use super::comm::{SubagentCommHub, SubagentStatus};
use super::comm_tools::WaitSubagentTool;
use super::types::{
    MultiAgentOrchestratorConfig, NativeSubagentRuntime, OrchestratorRuntimeOptions,
};
use super::MultiAgentOrchestratorPlugin;

fn make_resp(
    content: impl Into<String>,
    tool_calls: Vec<ToolCallSpec>,
    finish_reason: FinishReason,
) -> LlmResponse {
    LlmResponse {
        model: "nested-test-llm".to_owned(),
        content: content.into(),
        reasoning_content: None,
        tool_calls,
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        },
        finish_reason,
        opaque_state: None,
    }
}

/// Role-dispatched deterministic mock LLM used to test real depth-1 -> depth-2 subagent trees
/// through a shared `PrefixStabilityGuard`.
struct NestedTestLlm {
    recorded_masks: StdMutex<Vec<(String, Option<BTreeSet<String>>)>>,
    recorded_tool_results: StdMutex<Vec<(String, String)>>,
    depth2_block: bool,
    depth2_attempt_recurse: bool,
    depth2_escape_work_dir: Option<String>,
}

impl NestedTestLlm {
    fn new(depth2_block: bool, depth2_attempt_recurse: bool) -> Self {
        Self {
            recorded_masks: StdMutex::new(Vec::new()),
            recorded_tool_results: StdMutex::new(Vec::new()),
            depth2_block,
            depth2_attempt_recurse,
            depth2_escape_work_dir: None,
        }
    }

    fn with_escape_work_dir(mut self, dir: String) -> Self {
        self.depth2_escape_work_dir = Some(dir);
        self
    }

    fn masks(&self) -> Vec<(String, Option<BTreeSet<String>>)> {
        self.recorded_masks.lock().unwrap().clone()
    }

    fn tool_results(&self) -> Vec<(String, String)> {
        self.recorded_tool_results.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for NestedTestLlm {
    fn provider_id(&self) -> &str {
        "nested-test-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let user_prompt = request
            .messages
            .first()
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let tool_results = request
            .messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .count();

        let tag = if user_prompt.contains("PARENT_WORKER_SPAWN_ONE") {
            "parent_one"
        } else if user_prompt.contains("PARENT_WORKER_CAP_4") {
            "parent_cap4"
        } else if user_prompt.contains("PARENT_WORKER_ESCAPE_WD") {
            "parent_escape_wd"
        } else if user_prompt.contains("LEAF_HELPER") {
            "leaf"
        } else {
            "other"
        };
        self.recorded_masks
            .lock()
            .unwrap()
            .push((tag.to_owned(), request.visible_tool_mask.clone()));
        if let Some(last_tool) = request
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Tool)
        {
            self.recorded_tool_results
                .lock()
                .unwrap()
                .push((tag.to_owned(), last_tool.content.clone()));
        }

        let resp = match tag {
            "parent_one" if tool_results == 0 => make_resp(
                "",
                vec![ToolCallSpec {
                    call_id: ToolCallId::from("call-spawn-leaf"),
                    name: "spawn_subagent".to_owned(),
                    arguments: json!({
                        "task": "LEAF_HELPER: inspect target module",
                        "strategy": "compile_exec",
                        "roster_role": "helper-a",
                        "background": true,
                        "max_steps": 10,
                        "max_wall_secs": 30
                    }),
                    opaque_state: None,
                }],
                FinishReason::ToolCalls,
            ),
            "parent_one" if tool_results == 1 => make_resp(
                "",
                vec![ToolCallSpec {
                    call_id: ToolCallId::from("call-wait-leaf"),
                    name: "wait_subagent".to_owned(),
                    arguments: json!({
                        "wait_any": true,
                        "timeout_secs": 15
                    }),
                    opaque_state: None,
                }],
                FinishReason::ToolCalls,
            ),
            "parent_one" => {
                let last_tool_out = request
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == Role::Tool)
                    .map(|m| m.content.clone())
                    .unwrap_or_default();
                make_resp(
                    format!("PARENT_DONE: {last_tool_out}"),
                    Vec::new(),
                    FinishReason::Stop,
                )
            }
            "parent_cap4" if tool_results == 0 => make_resp(
                "",
                (1..=4)
                    .map(|i| ToolCallSpec {
                        call_id: ToolCallId::from(format!("call-cap-{i}")),
                        name: "spawn_subagent".to_owned(),
                        arguments: json!({
                            "task": format!("LEAF_HELPER #{i}"),
                            "strategy": "compile_exec",
                            "roster_role": format!("h{i}"),
                            "background": true,
                            "max_steps": 5,
                            "max_wall_secs": 30
                        }),
                        opaque_state: None,
                    })
                    .collect(),
                FinishReason::ToolCalls,
            ),
            "parent_cap4" => {
                let outputs: Vec<String> = request
                    .messages
                    .iter()
                    .filter(|m| m.role == Role::Tool)
                    .map(|m| m.content.clone())
                    .collect();
                make_resp(
                    format!("CAP4_RESULTS: {}", outputs.join(" || ")),
                    Vec::new(),
                    FinishReason::Stop,
                )
            }
            "parent_escape_wd" if tool_results == 0 => {
                let bad_dir = self
                    .depth2_escape_work_dir
                    .clone()
                    .unwrap_or_else(|| "/tmp".to_owned());
                make_resp(
                    "",
                    vec![ToolCallSpec {
                        call_id: ToolCallId::from("call-escape-wd"),
                        name: "spawn_subagent".to_owned(),
                        arguments: json!({
                            "task": "LEAF_HELPER escape check",
                            "strategy": "compile_exec",
                            "background": false,
                            "work_dir": bad_dir
                        }),
                        opaque_state: None,
                    }],
                    FinishReason::ToolCalls,
                )
            }
            "parent_escape_wd" => {
                let last_tool_out = request
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == Role::Tool)
                    .map(|m| m.content.clone())
                    .unwrap_or_default();
                make_resp(
                    format!("ESCAPE_OUT: {last_tool_out}"),
                    Vec::new(),
                    FinishReason::Stop,
                )
            }
            "leaf" => {
                if self.depth2_block {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                if self.depth2_attempt_recurse && tool_results == 0 {
                    make_resp(
                        "",
                        vec![ToolCallSpec {
                            call_id: ToolCallId::from("call-illegal-recurse"),
                            name: "spawn_subagent".to_owned(),
                            arguments: json!({
                                "task": "depth-3 illegal recursion",
                                "strategy": "compile_exec"
                            }),
                            opaque_state: None,
                        }],
                        FinishReason::ToolCalls,
                    )
                } else if tool_results == 0 {
                    make_resp(
                        "",
                        vec![ToolCallSpec {
                            call_id: ToolCallId::from("call-msg-parent"),
                            name: "message_leader".to_owned(),
                            arguments: json!({
                                "kind": "finding",
                                "message": "leaf found exact route"
                            }),
                            opaque_state: None,
                        }],
                        FinishReason::ToolCalls,
                    )
                } else {
                    make_resp("LEAF_DONE: verified", Vec::new(), FinishReason::Stop)
                }
            }
            _ => make_resp("OK", Vec::new(), FinishReason::Stop),
        };
        Ok(resp)
    }
}

fn build_nested_plugin(
    llm: Arc<NestedTestLlm>,
    max_depth: u8,
    max_children: usize,
) -> (
    Arc<MultiAgentOrchestratorPlugin>,
    Arc<PrefixStabilityGuard>,
) {
    let guarded = Arc::new(PrefixStabilityGuard::new(llm));
    let reg = Arc::new(StdRwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(
        Arc::clone(&guarded) as Arc<dyn LlmProvider>,
        Arc::clone(&reg),
    );
    let opts = OrchestratorRuntimeOptions::default()
        .with_expose_spawn_subagent_tool(true)
        .with_subagent_max_steps(80)
        .with_subagent_max_token_budget_pct(50)
        .with_default_hypothesis_timeout_secs(120)
        .with_subagent_default_strategy(SubagentStrategy::CompileExec)
        .with_max_subagent_depth(max_depth)
        .with_max_concurrent_child_subagents(max_children)
        .with_native_runtime(rt);
    let plugin = Arc::new(
        MultiAgentOrchestratorPlugin::new(
            MultiAgentOrchestratorConfig {
                default_static_prefix: "STATIC_WORKER_PREFIX".to_owned(),
                default_budget: BudgetLimits {
                    max_steps: 200,
                    max_tokens: 1_000_000,
                    max_wall_secs: 600,
                },
                ..MultiAgentOrchestratorConfig::default()
            },
            Arc::new(ExecutorRegistry::new()),
            Some(Arc::new(InMemoryBlackboardStore::new())),
        )
        .with_runtime_options(opts),
    );
    // Mirror real assembly: register M11's top-level tools into `shared_reg`.
    {
        let mut r = reg.write().unwrap();
        for tool in plugin.tools() {
            let _ = r.register_for_plugin(super::PLUGIN_ID, tool);
        }
    }
    (plugin, guarded)
}

fn compile_exec_req(task: &str, role: &str) -> SubagentRequest {
    SubagentRequest {
        task: task.to_owned(),
        strategy: SubagentStrategy::CompileExec,
        target_files: Vec::new(),
        context_notes: None,
        max_steps: Some(20),
        max_tokens: None,
        token_budget_pct: Some(50),
        compaction_max_tokens: None,
        executor: "native".to_owned(),
        roster_role: Some(role.to_owned()),
        max_wall_secs: Some(60),
        work_dir: None,
        env: BTreeMap::new(),
        model_tier: None,
        resume_subagent_id: None,
        branch_group_id: None,
        cancel_siblings_on_success: false,
        isolation: Default::default(),
    }
}

#[tokio::test]
async fn depth2_nested_subagent_succeeds_with_zero_prefix_drift_and_isolated_comm_hub() {
    let llm = Arc::new(NestedTestLlm::new(false, false));
    let (plugin, guarded) = build_nested_plugin(Arc::clone(&llm), 2, 3);
    let delegate = plugin.subagent_delegate();
    let ws = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("commander"),
        ws.path().to_path_buf(),
    );

    let outcome = delegate
        .spawn(&ctx, compile_exec_req("PARENT_WORKER_SPAWN_ONE", "tch-01"))
        .await
        .expect("depth-1 -> depth-2 spawn should succeed cleanly");

    assert!(
        !outcome.aborted,
        "outcome unexpectedly aborted: {}",
        outcome.summary
    );
    assert!(
        outcome.summary.contains("PARENT_DONE"),
        "expected parent completion summary, got: {}",
        outcome.summary
    );
    assert!(
        outcome.summary.contains("leaf found exact route") || outcome.summary.contains("LEAF_DONE"),
        "expected leaf message/outcome in parent wait_subagent result, got: {}",
        outcome.summary
    );
    // PrefixStabilityGuard must remain at epoch 0 across BOTH depth-1 and depth-2 requests!
    assert_eq!(guarded.epoch(), 0);
    // Depth-2 helper messages MUST stay isolated from top-level Commander comm_hub.
    assert!(plugin.comm_hub().drain_unpushed_leader_messages().is_empty());

    let masks = llm.masks();
    let parent_mask = masks
        .iter()
        .find(|(t, _)| t == "parent_one")
        .and_then(|(_, m)| m.as_ref())
        .expect("parent mask recorded");
    assert!(parent_mask.contains("spawn_subagent"));
    assert!(parent_mask.contains("wait_subagent"));
    assert!(parent_mask.contains("steer_subagent"));
    assert!(!parent_mask.contains("orchestrate_team"));

    let leaf_mask = masks
        .iter()
        .find(|(t, _)| t == "leaf")
        .and_then(|(_, m)| m.as_ref())
        .expect("leaf mask recorded");
    assert!(!leaf_mask.contains("spawn_subagent"));
    assert!(!leaf_mask.contains("wait_subagent"));
    assert!(!leaf_mask.contains("steer_subagent"));
    assert!(!leaf_mask.contains("orchestrate_team"));
}

#[tokio::test]
async fn depth2_leaf_attempting_depth3_recursion_fails_closed() {
    let llm = Arc::new(NestedTestLlm::new(false, true));
    let (plugin, guarded) = build_nested_plugin(Arc::clone(&llm), 2, 3);
    let delegate = plugin.subagent_delegate();
    let ws = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("commander"),
        ws.path().to_path_buf(),
    );

    let outcome = delegate
        .spawn(&ctx, compile_exec_req("PARENT_WORKER_SPAWN_ONE", "tch-02"))
        .await
        .expect("parent handles leaf soft-blocked recursion cleanly");

    assert_eq!(guarded.epoch(), 0);
    assert!(
        llm.tool_results().iter().any(|(tag, content)| {
            tag == "leaf"
                && content
                    .contains("subagent recursion blocked: tool 'spawn_subagent' is forbidden")
        }),
        "expected soft depth-3 recursion block fed back to leaf, got tool results: {:?}",
        llm.tool_results()
    );
    assert!(
        llm.masks().iter().all(|(tag, _)| tag != "other"),
        "depth-3 child must never be spawned, got masks: {:?}",
        llm.masks()
    );
    assert!(
        outcome.summary.contains("PARENT_DONE"),
        "parent should complete cleanly after leaf recovery, got: {}",
        outcome.summary
    );
}

#[tokio::test]
async fn depth1_enforces_max_3_concurrent_children_recoverably_and_cancels_on_exit() {
    let llm = Arc::new(NestedTestLlm::new(true, false));
    let (plugin, guarded) = build_nested_plugin(Arc::clone(&llm), 2, 3);
    let delegate = plugin.subagent_delegate();
    let ws = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("commander"),
        ws.path().to_path_buf(),
    );

    // Parent emits 4 concurrent background spawn_subagent calls in one turn -> 3 succeed, 4th gets
    // a recoverable tool error without crashing parent; parent then exits and auto-cancels all 3!
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        delegate.spawn(&ctx, compile_exec_req("PARENT_WORKER_CAP_4", "tch-03")),
    )
    .await
    .expect("parent must exit promptly without hanging on slow background children")
    .expect("parent must finish cleanly despite hitting 3-child cap");

    assert_eq!(guarded.epoch(), 0);
    assert!(!outcome.aborted);
    assert!(
        outcome
            .summary
            .contains("max concurrent child subagents (3/3) reached"),
        "4th spawn must return recoverable max-children error, got: {}",
        outcome.summary
    );
}

#[tokio::test]
async fn depth2_work_dir_escape_outside_parent_workspace_is_rejected_and_depth1_default_blocks_nesting() {
    let outside = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();

    // 1. Depth-2 work_dir outside parent workspace is rejected cleanly.
    let llm = Arc::new(
        NestedTestLlm::new(false, false)
            .with_escape_work_dir(outside.path().to_string_lossy().into_owned()),
    );
    let (plugin, guarded) = build_nested_plugin(Arc::clone(&llm), 2, 3);
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("commander"),
        ws.path().to_path_buf(),
    );
    let outcome = plugin
        .subagent_delegate()
        .spawn(&ctx, compile_exec_req("PARENT_WORKER_ESCAPE_WD", "tch-04"))
        .await
        .expect("parent receives recoverable work_dir rejection");
    assert_eq!(guarded.epoch(), 0);
    assert!(
        outcome
            .summary
            .contains("must stay inside parent workspace"),
        "expected workspace confinement error, got: {}",
        outcome.summary
    );

    // 2. Default max_subagent_depth=1 still blocks depth-1 nesting via soft policy error
    //    without spawning any depth-2 child.
    let llm_d1 = Arc::new(NestedTestLlm::new(false, false));
    let (plugin_d1, _) = build_nested_plugin(Arc::clone(&llm_d1), 1, 3);
    let outcome_d1 = plugin_d1
        .subagent_delegate()
        .spawn(&ctx, compile_exec_req("PARENT_WORKER_SPAWN_ONE", "tch-05"))
        .await
        .expect("max_depth=1 soft-blocks depth-1 spawn_subagent and allows recovery");
    assert!(
        outcome_d1.summary.contains("subagent recursion blocked"),
        "expected recursion block in outcome summary, got: {outcome_d1:?}"
    );
    assert!(
        llm_d1.tool_results().iter().any(|(tag, content)| {
            tag == "parent_one"
                && content
                    .contains("subagent recursion blocked: tool 'spawn_subagent' is forbidden")
        }),
        "expected soft recursion block for spawn_subagent: {:?}",
        llm_d1.tool_results()
    );
    assert!(
        llm_d1.masks().iter().all(|(tag, _)| tag != "leaf"),
        "max_depth=1 must never spawn a depth-2 leaf, got masks: {:?}",
        llm_d1.masks()
    );
}

#[tokio::test]
async fn comm_hub_max_active_running_and_wait_timeout_cap_and_cancel_all_work() {
    let hub = Arc::new(
        SubagentCommHub::new(true, true, None)
            .with_max_active_running(3)
            .with_max_wait_timeout_secs(1),
    );
    for i in 1..=3 {
        hub.pre_register_branch_pending(
            format!("child-{i}"),
            format!("h{i}"),
            "native".to_owned(),
            "t".to_owned(),
            None,
            false,
            3,
        )
        .expect("within cap 3");
    }
    let err = hub
        .pre_register_branch_pending(
            "child-4".to_owned(),
            "h4".to_owned(),
            "native".to_owned(),
            "t".to_owned(),
            None,
            false,
            3,
        )
        .expect_err("4th concurrent child must be rejected");
    assert!(
        err.to_string()
            .contains("max concurrent child subagents (3/3)")
    );

    // WaitSubagentTool clamps 600s request to hub's 1s cap cleanly without mutating spec().
    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("worker"),
        std::env::temp_dir(),
    );
    let started = std::time::Instant::now();
    let out = wait_tool
        .execute(json!({"wait_any": true, "timeout_secs": 600}), &tctx)
        .await
        .expect("wait completes on clamped timeout");
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(out.content.contains("\"timed_out\": true"));

    // Cancelling all running marks pending transports cancelled; finishing one frees a slot.
    let cancelled = hub.cancel_all_running();
    assert_eq!(cancelled.len(), 3);
    hub.finish("child-1", SubagentStatus::Aborted, None);
    hub.pre_register_branch_pending(
        "child-4".to_owned(),
        "h4".to_owned(),
        "native".to_owned(),
        "t".to_owned(),
        None,
        false,
        3,
    )
    .expect("slot freed after child-1 finished");
}

#[tokio::test]
async fn p1_review_fixes_shared_frontier_quota_parent_steer_wake_and_recoverable_resume_error() {
    // 1. P1-1: child_gate shares process-wide frontier_sem (max 2 total across parent + child!).
    let tracker = Arc::new(qioqio_llm::RateLimitTracker::new());
    let root_gate = super::delegate::ConcurrencyGate::new(tracker, 2, 6).with_frontier_slots(2);
    let child_gate = root_gate.child_gate(3);
    let _p1 = root_gate.try_acquire_frontier_slot().expect("slot 1 from root");
    let _p2 = child_gate.try_acquire_frontier_slot().expect("slot 2 from child");
    assert!(
        child_gate.try_acquire_frontier_slot().is_none(),
        "child_gate MUST share root frontier_sem cap (2)"
    );
    assert!(
        root_gate.try_acquire_frontier_slot().is_none(),
        "root_gate MUST observe slots held by child_gate"
    );

    // 2. P1-5 & P1-1(r2): parent_steer_signal wakes WaitSubagentTool both on live steer AND when
    // a preemptive steer already arrived before wait_subagent began (zero lost-wakeup race).
    let steer_notify = Arc::new(tokio::sync::Notify::new());
    let pending_steers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hub = Arc::new(
        SubagentCommHub::new(true, true, None)
            .with_max_active_running(3)
            .with_max_wait_timeout_secs(45)
            .with_parent_steer_signal(Arc::clone(&steer_notify), Arc::clone(&pending_steers)),
    );
    hub.pre_register_branch_pending(
        "slow-leaf".to_owned(),
        "leaf".to_owned(),
        "native".to_owned(),
        "slow".to_owned(),
        None,
        false,
        3,
    )
    .unwrap();
    let wait_tool = WaitSubagentTool {
        comm_hub: Arc::clone(&hub),
    };
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("worker"),
        std::env::temp_dir(),
    );
    // 2a. Pre-queued steer before wait_subagent starts must wake immediately without sleeping 45s.
    pending_steers.store(1, std::sync::atomic::Ordering::Release);
    let pre_started = std::time::Instant::now();
    let _pre_out = wait_tool
        .execute(json!({"wait_any": true, "timeout_secs": 45}), &tctx)
        .await
        .expect("pre-queued steer wakes wait_subagent immediately");
    assert!(
        pre_started.elapsed() < Duration::from_secs(1),
        "pre-queued steer must not be lost, took {:?}",
        pre_started.elapsed()
    );
    pending_steers.store(0, std::sync::atomic::Ordering::Release);

    // 2b. Live steer arriving while wait_subagent is blocked wakes immediately (<1s).
    let pending_for_task = Arc::clone(&pending_steers);
    let wake_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        pending_for_task.fetch_add(1, std::sync::atomic::Ordering::Release);
        steer_notify.notify_waiters();
    });
    let started = std::time::Instant::now();
    let _out = wait_tool
        .execute(json!({"wait_any": true, "timeout_secs": 45}), &tctx)
        .await
        .expect("parent_steer_signal wakes wait_subagent cleanly");
    wake_task.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait_subagent must wake promptly on parent steering, took {:?}",
        started.elapsed()
    );

    // 3. P1-2: nested hub branch_group cap returns recoverable CoreError::Tool (NOT SafetyViolation).
    for i in 1..=3 {
        hub.pre_register_branch_pending(
            format!("b-{i}"),
            format!("b-{i}"),
            "native".to_owned(),
            "t".to_owned(),
            Some("grp-1".to_owned()),
            false,
            2,
        )
        .ok();
    }
    let hub_bg = Arc::new(SubagentCommHub::new(true, true, None).with_max_active_running(3));
    for i in 1..=2 {
        hub_bg
            .pre_register_branch_pending(
                format!("bg-{i}"),
                format!("bg-{i}"),
                "native".to_owned(),
                "t".to_owned(),
                Some("g1".to_owned()),
                false,
                2,
            )
            .unwrap();
    }
    let bg_err = hub_bg
        .pre_register_branch_pending(
            "bg-3".to_owned(),
            "bg-3".to_owned(),
            "native".to_owned(),
            "t".to_owned(),
            Some("g1".to_owned()),
            false,
            2,
        )
        .expect_err("branch_group cap exceeded");
    assert!(
        matches!(bg_err, qioqio_core::CoreError::Tool { .. }),
        "nested branch_group cap must return recoverable Tool error, got: {bg_err:?}"
    );
}
