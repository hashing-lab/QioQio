use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BudgetLimits,
    CoreResult, DefaultSessionState, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind,
    ExecutorRegistry, FinishReason, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, ModelHookContext, PluginContext, RunTermination,
    SessionId, SessionState, TaskId, TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext,
    ToolRegistry,
};
use qioqio_plugins::{
    MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin, NativeSubagentRuntime,
    OrchestratorRuntimeOptions, SteerDeliveryResult, SubagentMessageKind, WaitSubagentResult,
};
use qioqio_tools::{SpawnSubagentTool, SubagentOutcome, register_atomic_tools};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Notify;

struct MessageLeaderLlm {
    seen_requests: Arc<Mutex<Vec<LlmRequest>>>,
    call_count: AtomicUsize,
}

#[async_trait]
impl LlmProvider for MessageLeaderLlm {
    fn provider_id(&self) -> &str {
        "scripted-msg-leader-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let idx = self.call_count.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen_requests.lock().unwrap().push(request.clone());
        let usage = TokenUsage { input_tokens: 12, output_tokens: 6, ..Default::default() };
        if idx == 1 {
            return Ok(LlmResponse {
                model: request.model,
                content: "Reporting finding to leader".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("ml-1"),
                    "message_leader",
                    json!({
                        "kind": "finding",
                        "message": "Auth bypass confirmed at src/auth.rs:42"
                    }),
                )],
                usage,
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            });
        }
        Ok(LlmResponse {
            model: request.model,
            content: "Finished inspection at src/auth.rs:42.".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage,
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

struct BarrierSteeringLlm {
    seen_requests: Arc<Mutex<Vec<LlmRequest>>>,
    call_count: AtomicUsize,
    turn1_entered: Arc<Notify>,
    allow_turn1_finish: Arc<Notify>,
}

#[async_trait]
impl LlmProvider for BarrierSteeringLlm {
    fn provider_id(&self) -> &str {
        "barrier-steering-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let idx = self.call_count.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen_requests.lock().unwrap().push(request.clone());
        let usage = TokenUsage { input_tokens: 15, output_tokens: 8, ..Default::default() };
        if idx == 1 {
            self.turn1_entered.notify_waiters();
            self.allow_turn1_finish.notified().await;
            return Ok(LlmResponse {
                model: request.model,
                content: "Checking initial file".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("rd-1"),
                    "read",
                    json!({"path": "Cargo.toml"}),
                )],
                usage,
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            });
        }
        let saw_steer = request
            .messages
            .iter()
            .any(|m| m.content.contains("Switch focus to src/jwt.rs"));
        Ok(LlmResponse {
            model: request.model,
            content: if saw_steer {
                "Steered cleanly to src/jwt.rs:18.".to_owned()
            } else {
                "No steering observed.".to_owned()
            },
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage,
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

type RecordedAcpTasks = Arc<Mutex<Vec<(AgentTask, BTreeMap<String, String>)>>>;

struct MockHardSteerAcpExecutor {
    id: String,
    caps: AgentCapabilities,
    turn_count: AtomicUsize,
    turn1_entered: Arc<Notify>,
    seen_tasks: RecordedAcpTasks,
}

impl MockHardSteerAcpExecutor {
    fn new(turn1_entered: Arc<Notify>, seen_tasks: RecordedAcpTasks) -> Self {
        Self {
            id: "mock-acp".to_owned(),
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Acp { adapter: "mock-acp".to_owned() },
                supports_mcp: false,
                supports_streaming: true,
                supports_blackboard: false,
                supports_cancel: true,
                declared_tools: Vec::new(),
                supported_roles: vec!["worker".to_owned(), "hunter".to_owned()],
            },
            turn_count: AtomicUsize::new(0),
            turn1_entered,
            seen_tasks,
        }
    }
}

#[async_trait]
impl AgentExecutor for MockHardSteerAcpExecutor {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Acp { adapter: "mock-acp".to_owned() }
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }

    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen_tasks
            .lock()
            .unwrap()
            .push((task.clone(), ctx.env.clone()));

        if turn == 1 {
            // Emit proactive zero-MCP message via ACP stdout ExternalAgentOutput stream.
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    self.kind(),
                    EventPayload::ExternalAgentOutput {
                        executor_id: self.id.clone(),
                        stream: "stdout".to_owned(),
                        content: "Scanning Vault.sol...\n[[TO_LEADER:finding]] Reentrancy suspected at Vault.sol:88\n"
                            .to_owned(),
                        is_final: false,
                    },
                ))
                .await?;
            self.turn1_entered.notify_waiters();

            // Wait for hard-steering CancelNotification (cancel_rx).
            if let Some(mut rx) = ctx.cancel_rx.clone()
                && !*rx.borrow()
            {
                let _ = tokio::time::timeout(Duration::from_secs(5), rx.changed()).await;
            }
            return Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind: self.kind(),
                final_output: "Interrupted for hard steering".to_owned(),
                steps: 1,
                usage: TokenUsage { input_tokens: 20, output_tokens: 10, ..Default::default() },
                head_event_id: None,
                verified: false,
                termination: RunTermination::Cancelled,
            });
        }

        // Turn 2: re-prompt on persistent ACP session with raw steering directive.
        let raw_prompt = task
            .metadata
            .get("raw_user_prompt")
            .and_then(|v| v.as_str())
            .unwrap_or(&task.prompt);
        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                self.kind(),
                EventPayload::ExternalAgentOutput {
                    executor_id: self.id.clone(),
                    stream: "stdout".to_owned(),
                    content: "[[TO_LEADER:progress]] Checked withdraw() reentrancy guard\n"
                        .to_owned(),
                    is_final: true,
                },
            ))
            .await?;
        let summary = if raw_prompt.contains("Verify withdraw() guard first") {
            "Confirmed reentrancy bug in withdraw() at Vault.sol:88".to_owned()
        } else {
            format!("Unexpected follow-up prompt: {raw_prompt}")
        };
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: self.kind(),
            final_output: summary,
            steps: 1,
            usage: TokenUsage { input_tokens: 25, output_tokens: 15, ..Default::default() },
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }

    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

fn make_parent_session() -> Arc<dyn SessionState> {
    let log = Arc::new(InMemoryEventLog::new());
    Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits { max_steps: 50, max_tokens: 10_000, max_wall_secs: 600 },
        Vec::new(),
    ))
}

fn make_tool_ctx(dir: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("leader"), dir.to_path_buf())
}

fn find_plugin_tool(plugin: &MultiAgentOrchestratorPlugin, name: &str) -> Arc<dyn Tool> {
    plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == name)
        .unwrap_or_else(|| panic!("tool '{name}' must be registered by M11"))
}

#[tokio::test]
async fn native_subagent_proactive_message_leader_default_on_and_toggle_off() {
    let dir = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let reg_arc = Arc::new(StdRwLock::new(reg));

    // 1. Default config: both subagent comm options default to true
    let cfg = MultiAgentOrchestratorConfig::default();
    assert!(cfg.subagent_to_leader_messaging);
    assert!(cfg.leader_to_subagent_steering);

    let seen_on = Arc::new(Mutex::new(Vec::new()));
    let parent_session_on = make_parent_session();
    let plugin_on = MultiAgentOrchestratorPlugin::new(cfg, Arc::new(ExecutorRegistry::new()), None)
        .with_runtime_options(
            OrchestratorRuntimeOptions::default()
                .with_native_runtime(NativeSubagentRuntime::new(
                    Arc::new(MessageLeaderLlm {
                        seen_requests: Arc::clone(&seen_on),
                        call_count: AtomicUsize::new(0),
                    }),
                    Arc::clone(&reg_arc),
                ))
                .with_parent_session(Arc::clone(&parent_session_on)),
        );

    let tctx = make_tool_ctx(dir.path());
    let out = SpawnSubagentTool::new(plugin_on.subagent_delegate())
        .execute(
            json!({
                "task": "Inspect src/auth.rs",
                "executor": "native",
                "strategy": "static_search"
            }),
            &tctx,
        )
        .await
        .unwrap();
    let outcome: SubagentOutcome = serde_json::from_str(&out.content).unwrap();
    assert!(!outcome.aborted);

    // Subagent's LLM saw `message_leader` in its tool definitions.
    {
        let reqs = seen_on.lock().unwrap();
        assert!(
            reqs[0].tools.iter().any(|t| t.name == "message_leader"),
            "expected message_leader tool when enabled"
        );
    }

    // Leader session immediately received the proactive message via steering queue.
    let pushed = parent_session_on.drain_steering().await.unwrap();
    assert_eq!(pushed.len(), 1);
    assert!(pushed[0].content.contains("Auth bypass confirmed at src/auth.rs:42"));

    // Hub inbox also recorded the structured message for wait_subagent / wait_for.
    let waited = plugin_on
        .comm_hub()
        .wait_for(None, Duration::from_millis(20), false)
        .await
        .unwrap();
    assert_eq!(waited.messages.len(), 1);
    assert_eq!(waited.messages[0].kind, SubagentMessageKind::Finding);
    assert!(waited.messages[0].content.contains("src/auth.rs:42"));

    // 2. Disabled config: subagent_to_leader_messaging == false -> fail-closed
    let cfg_off = MultiAgentOrchestratorConfig {
        subagent_to_leader_messaging: false,
        ..MultiAgentOrchestratorConfig::default()
    };
    let seen_off = Arc::new(Mutex::new(Vec::new()));
    let parent_session_off = make_parent_session();
    let plugin_off =
        MultiAgentOrchestratorPlugin::new(cfg_off, Arc::new(ExecutorRegistry::new()), None)
            .with_runtime_options(
                OrchestratorRuntimeOptions::default()
                    .with_native_runtime(NativeSubagentRuntime::new(
                        Arc::new(MessageLeaderLlm {
                            seen_requests: Arc::clone(&seen_off),
                            call_count: AtomicUsize::new(0),
                        }),
                        Arc::clone(&reg_arc),
                    ))
                    .with_parent_session(Arc::clone(&parent_session_off)),
            );

    let out_off = SpawnSubagentTool::new(plugin_off.subagent_delegate())
        .execute(
            json!({
                "task": "Inspect src/auth.rs",
                "executor": "native",
                "strategy": "static_search"
            }),
            &tctx,
        )
        .await
        .expect("hallucinated message_leader call must return soft error and allow subagent recovery");
    assert!(!out_off.is_error, "subagent should recover after soft block: {out_off:?}");

    // Tool was NOT exposed to the subagent, the hallucinated call got a soft scope error,
    // and zero messages reached leader.
    {
        let reqs = seen_off.lock().unwrap();
        assert!(
            reqs[0].tools.iter().all(|t| t.name != "message_leader"),
            "message_leader must be masked when disabled"
        );
        assert!(
            reqs.iter().skip(1).any(|r| r.messages.iter().any(|m| {
                m.content.contains("forbids tool 'message_leader'")
            })),
            "expected soft scope guard error fed back to subagent: {reqs:?}"
        );
    }
    assert!(parent_session_off.drain_steering().await.unwrap().is_empty());
    assert!(
        plugin_off
            .comm_hub()
            .wait_for(None, Duration::from_millis(20), false)
            .await
            .unwrap()
            .messages
            .is_empty()
    );
}

#[tokio::test]
async fn native_background_subagent_mid_flight_steering_and_toggle_off() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let reg_arc = Arc::new(StdRwLock::new(reg));

    let seen_reqs = Arc::new(Mutex::new(Vec::new()));
    let turn1_entered = Arc::new(Notify::new());
    let allow_turn1_finish = Arc::new(Notify::new());
    let parent_session = make_parent_session();

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::new(BarrierSteeringLlm {
                    seen_requests: Arc::clone(&seen_reqs),
                    call_count: AtomicUsize::new(0),
                    turn1_entered: Arc::clone(&turn1_entered),
                    allow_turn1_finish: Arc::clone(&allow_turn1_finish),
                }),
                Arc::clone(&reg_arc),
            ))
            .with_parent_session(Arc::clone(&parent_session)),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let steer_tool = find_plugin_tool(&plugin, "steer_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    // Launch background subagent
    let launch_out = spawn_tool
        .execute(
            json!({
                "task": "Audit authentication",
                "executor": "native",
                "strategy": "static_search",
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let launch_json: serde_json::Value = serde_json::from_str(&launch_out.content).unwrap();
    let subagent_id = launch_json["subagent_id"].as_str().unwrap().to_owned();
    assert_eq!(launch_json["status"], "running");

    // Wait until turn 1 is actively executing inside the subagent
    tokio::time::timeout(Duration::from_secs(5), turn1_entered.notified())
        .await
        .expect("subagent turn 1 should start");

    // Leader steers the running subagent mid-flight
    let steer_out = steer_tool
        .execute(
            json!({
                "target": subagent_id,
                "message": "Switch focus to src/jwt.rs"
            }),
            &tctx,
        )
        .await
        .unwrap();
    let delivery: SteerDeliveryResult = serde_json::from_str(&steer_out.content).unwrap();
    assert_eq!(delivery.mode, "native_live_steering");

    // Unblock turn 1 and wait for completion
    allow_turn1_finish.notify_waiters();
    let wait_out = wait_tool
        .execute(
            json!({ "subagent_id": subagent_id, "timeout_secs": 5, "wake_on_message": false }),
            &tctx,
        )
        .await
        .unwrap();
    let waited: WaitSubagentResult = serde_json::from_str(&wait_out.content).unwrap();
    assert!(waited.completed);
    assert!(!waited.timed_out);
    assert_eq!(waited.subagents.len(), 1);
    assert_eq!(waited.subagents[0].steering_count, 1);
    let final_summary = waited.subagents[0]
        .outcome
        .as_ref()
        .expect("outcome")
        .summary
        .clone();
    assert!(
        final_summary.contains("Steered cleanly to src/jwt.rs:18"),
        "expected subagent turn 2 to receive live steering, got: {final_summary}"
    );

    // Verify feature toggle OFF masks steer_subagent in before_model and fails closed on execute
    let plugin_off = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            leader_to_subagent_steering: false,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(OrchestratorRuntimeOptions::default().with_expose_spawn_subagent_tool(true));
    let steer_off = find_plugin_tool(&plugin_off, "steer_subagent");
    let wait_off = find_plugin_tool(&plugin_off, "wait_subagent");
    let tool_specs = vec![steer_off.spec(), wait_off.spec()];
    let mut visible_mask: Option<BTreeSet<String>> = Some(
        ["steer_subagent".to_owned(), "wait_subagent".to_owned()]
            .into_iter()
            .collect(),
    );
    let mut msgs = Vec::new();
    let mut model_ctx = ModelHookContext {
        step: 1,
        static_system_prefix: "",
        messages: &mut msgs,
        tools: &tool_specs,
        visible_tool_mask: &mut visible_mask,
        pinned_constraints: &[],
        role: "leader",
    };
    let pctx = PluginContext {
        session_id: parent_session.session_id().clone(),
        agent_id: AgentId::from_string("leader"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: Arc::clone(&parent_session),
        event_log: Arc::new(InMemoryEventLog::new()),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    plugin_off.before_model(&pctx, &mut model_ctx).await.unwrap();
    let mask_after = visible_mask.unwrap();
    assert!(
        !mask_after.contains("steer_subagent"),
        "steer_subagent must be masked in before_model when disabled"
    );
    assert!(mask_after.contains("wait_subagent"));

    let err = steer_off
        .execute(json!({"target": "any", "message": "hi"}), &tctx)
        .await
        .expect_err("disabled steer_subagent must fail closed");
    assert!(err.to_string().contains("leader_to_subagent_steering"));
}

#[tokio::test]
async fn acp_subagent_zero_mcp_hard_steering_and_stream_to_leader() {
    let dir = TempDir::new().unwrap();
    let seen_tasks = Arc::new(Mutex::new(Vec::new()));
    let turn1_entered = Arc::new(Notify::new());
    let acp_exec = Arc::new(MockHardSteerAcpExecutor::new(
        Arc::clone(&turn1_entered),
        Arc::clone(&seen_tasks),
    ));

    let exec_reg = Arc::new(ExecutorRegistry::new());
    exec_reg.register(acp_exec).unwrap();
    let parent_session = make_parent_session();

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: true,
            leader_to_subagent_steering: true,
            ..MultiAgentOrchestratorConfig::default()
        },
        exec_reg,
        Some(Arc::new(InMemoryBlackboardStore::new())),
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_parent_session(Arc::clone(&parent_session)),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let steer_tool = find_plugin_tool(&plugin, "steer_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let launch_out = spawn_tool
        .execute(
            json!({
                "task": "Audit Vault.sol for reentrancy",
                "executor": "acp:mock-acp",
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let launch_json: serde_json::Value = serde_json::from_str(&launch_out.content).unwrap();
    let subagent_id = launch_json["subagent_id"].as_str().unwrap().to_owned();

    // Wait for turn 1 to enter and emit its [[TO_LEADER:finding]] stdout line
    tokio::time::timeout(Duration::from_secs(5), turn1_entered.notified())
        .await
        .expect("ACP turn 1 should start");

    // Leader receives the zero-MCP proactive finding in its live steering queue
    let mut leader_steers = Vec::new();
    for _ in 0..20 {
        leader_steers.extend(parent_session.drain_steering().await.unwrap());
        if !leader_steers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        leader_steers
            .iter()
            .any(|m| m.content.contains("Reentrancy suspected at Vault.sol:88")),
        "expected [[TO_LEADER:finding]] to reach leader without MCP, got: {leader_steers:?}"
    );

    // Reactive wait_subagent wakes immediately on the zero-MCP [[TO_LEADER:finding]] line
    let wake_out = wait_tool
        .execute(
            json!({ "subagent_id": subagent_id, "timeout_secs": 5, "wake_on_message": true }),
            &tctx,
        )
        .await
        .unwrap();
    let woken: WaitSubagentResult = serde_json::from_str(&wake_out.content).unwrap();
    assert!(!woken.completed, "subagent should still be running when woken by proactive finding");
    assert_eq!(woken.messages.len(), 1);
    assert_eq!(woken.messages[0].kind, SubagentMessageKind::Finding);
    assert!(woken.messages[0].content.contains("Reentrancy suspected at Vault.sol:88"));

    // Leader issues hard steering to the in-flight ACP subagent
    let steer_out = steer_tool
        .execute(
            json!({
                "target": subagent_id,
                "message": "Verify withdraw() guard first"
            }),
            &tctx,
        )
        .await
        .unwrap();
    let delivery: SteerDeliveryResult = serde_json::from_str(&steer_out.content).unwrap();
    assert_eq!(delivery.mode, "acp_hard_steering");

    // Wait for follow-up turn 2 to complete on the same persistent ACP session
    let wait_out = wait_tool
        .execute(
            json!({ "subagent_id": subagent_id, "timeout_secs": 5, "wake_on_message": false }),
            &tctx,
        )
        .await
        .unwrap();
    let waited: WaitSubagentResult = serde_json::from_str(&wait_out.content).unwrap();
    assert!(waited.completed);
    assert_eq!(waited.subagents[0].steering_count, 1);
    assert!(
        waited
            .messages
            .iter()
            .any(|m| m.kind == SubagentMessageKind::Progress
                && m.content.contains("Checked withdraw() reentrancy guard")),
        "turn 2 [[TO_LEADER:progress]] should be delivered on completion"
    );
    let summary = &waited.subagents[0].outcome.as_ref().unwrap().summary;
    assert!(
        summary.contains("Confirmed reentrancy bug in withdraw() at Vault.sol:88"),
        "unexpected ACP hard-steer summary: {summary}"
    );

    // Assert ZERO MCP injection & persistent session invariants across both ACP turns
    let recorded = seen_tasks.lock().unwrap();
    assert_eq!(recorded.len(), 2, "expected initial turn + hard-steer follow-up turn");
    for (idx, (task, env)) in recorded.iter().enumerate() {
        assert_eq!(
            task.metadata.get("persistent_session"),
            Some(&json!(true)),
            "turn {} must set persistent_session=true",
            idx + 1
        );
        assert_eq!(
            task.metadata.get("disable_mcp_injection"),
            Some(&json!(true)),
            "turn {} must strictly disable MCP injection",
            idx + 1
        );
        assert_eq!(
            env.get("QIOQIO_ACP_DISABLE_MCP").map(String::as_str),
            Some("1"),
            "turn {} must set QIOQIO_ACP_DISABLE_MCP=1",
            idx + 1
        );
        assert_eq!(
            env.get("QIOQIO_ACP_PERSISTENT_SESSION").map(String::as_str),
            Some("1"),
            "turn {} must set QIOQIO_ACP_PERSISTENT_SESSION=1",
            idx + 1
        );
    }
    assert!(
        recorded[1]
            .0
            .metadata
            .get("raw_user_prompt")
            .and_then(|v| v.as_str())
            .is_some_and(|p| p.contains("Verify withdraw() guard first")),
        "turn 2 must pass raw_user_prompt with leader steering directive"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_subagents_isolate_mux_sessions_and_background_jobs() {
    use qioqio_plugins::m11_multi_agent_orchestrator::SubagentMuxTemplate;
    use qioqio_plugins::m13_output_compressor::OutputCompressorPlugin;
    use qioqio_tools::{
        AutoDetachConfig, BashPtyTool, MuxConfig, MuxSessionManager, MuxSessionTool,
    };

    struct MuxIsolationLlm {
        seen_beta_msgs: Arc<Mutex<Vec<String>>>,
        alpha_bg_launched: Arc<Notify>,
        beta_checked_turn2: Arc<Notify>,
        alpha_step: AtomicUsize,
        beta_step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for MuxIsolationLlm {
        fn provider_id(&self) -> &str {
            "scripted-mux-isolation-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let is_alpha = request
                .messages
                .iter()
                .any(|m| m.content.contains("ALPHA_WORKER_TASK"));
            let usage = TokenUsage {
                input_tokens: 16,
                output_tokens: 8,
                ..Default::default()
            };

            if is_alpha {
                let step = self.alpha_step.fetch_add(1, Ordering::SeqCst) + 1;
                if step == 1 {
                    return Ok(LlmResponse {
                        model: request.model,
                        content: "Alpha creating shared-pane and background job".to_owned(),
                        reasoning_content: None,
                        tool_calls: vec![
                            ToolCallSpec::new(
                                ToolCallId::from("a-mux"),
                                "mux_session",
                                json!({
                                    "action": "new_session",
                                    "session_id": "shared-pane",
                                    "command": "sleep 30"
                                }),
                            ),
                            ToolCallSpec::new(
                                ToolCallId::from("a-bg"),
                                "bash_pty",
                                json!({
                                    "command": "echo ALPHA_BG_JOB; sleep 30",
                                    "background": true
                                }),
                            ),
                        ],
                        usage,
                        finish_reason: FinishReason::ToolCalls,
                        opaque_state: None,
                    });
                }
                if step == 2 {
                    self.alpha_bg_launched.notify_waiters();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        self.beta_checked_turn2.notified(),
                    )
                    .await;
                    // Alpha MUST see its own [Background Jobs] projection!
                    let saw_own_bg = request
                        .messages
                        .iter()
                        .any(|m| m.content.contains("[Background Jobs]") && m.content.contains("ALPHA_BG_JOB"));
                    return Ok(LlmResponse {
                        model: request.model,
                        content: format!("alpha_done saw_own_bg={saw_own_bg}"),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage,
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    });
                }
            } else {
                let step = self.beta_step.fetch_add(1, Ordering::SeqCst) + 1;
                if step == 1 {
                    // Wait until Alpha has created `shared-pane` + background job `bg_*`.
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        self.alpha_bg_launched.notified(),
                    )
                    .await;
                    return Ok(LlmResponse {
                        model: request.model,
                        content: "Beta creating identically named shared-pane and listing".to_owned(),
                        reasoning_content: None,
                        tool_calls: vec![
                            ToolCallSpec::new(
                                ToolCallId::from("b-mux"),
                                "mux_session",
                                json!({
                                    "action": "new_session",
                                    "session_id": "shared-pane",
                                    "command": "sleep 30"
                                }),
                            ),
                            ToolCallSpec::new(
                                ToolCallId::from("b-list"),
                                "mux_session",
                                json!({ "action": "list_sessions" }),
                            ),
                        ],
                        usage,
                        finish_reason: FinishReason::ToolCalls,
                        opaque_state: None,
                    });
                }
                if step == 2 {
                    {
                        let mut guard = self.seen_beta_msgs.lock().unwrap();
                        for m in &request.messages {
                            guard.push(m.content.clone());
                        }
                    }
                    self.beta_checked_turn2.notify_waiters();
                    return Ok(LlmResponse {
                        model: request.model,
                        content: "beta_done".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage,
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    });
                }
            }

            Ok(LlmResponse {
                model: request.model,
                content: "unexpected_step".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let ws_a = dir.path().join("alpha");
    let ws_b = dir.path().join("beta");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();

    let mux_cfg = MuxConfig {
        force_builtin: true,
        ..MuxConfig::default()
    };
    let detach_cfg = AutoDetachConfig {
        sync_detach_ms: 150,
        max_background_jobs: 2,
        background_job_max_wall_secs: 60,
    };
    let parent_mux = Arc::new(MuxSessionManager::new(mux_cfg.clone(), dir.path()).unwrap());
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    reg.unregister("bash_pty");
    reg.register_builtin(Arc::new(
        BashPtyTool::new()
            .with_unsandboxed_fallback(true)
            .with_mux_detach(Arc::clone(&parent_mux), detach_cfg),
    ))
    .unwrap();
    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(&parent_mux)))).unwrap();
    let reg_arc = Arc::new(StdRwLock::new(reg));

    let parent_m13 = Arc::new(OutputCompressorPlugin::default().with_mux_manager(Arc::clone(&parent_mux)));
    let seen_beta_msgs = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(MuxIsolationLlm {
        seen_beta_msgs: Arc::clone(&seen_beta_msgs),
        alpha_bg_launched: Arc::new(Notify::new()),
        beta_checked_turn2: Arc::new(Notify::new()),
        alpha_step: AtomicUsize::new(0),
        beta_step: AtomicUsize::new(0),
    });

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: false,
            leader_to_subagent_steering: true,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(
                NativeSubagentRuntime::new(llm, Arc::clone(&reg_arc))
                    .with_subagent_mux_template(SubagentMuxTemplate {
                        mux_config: mux_cfg,
                        auto_detach: Some(detach_cfg),
                        unsandboxed_fallback: true,
                        preserve_processes_on_exit: false,
                    })
                    .with_output_compressor(parent_m13),
            ),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let launch_a = spawn_tool
        .execute(
            json!({
                "task": "ALPHA_WORKER_TASK",
                "executor": "native",
                "strategy": "compile_exec",
                "work_dir": ws_a.to_string_lossy(),
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let launch_b = spawn_tool
        .execute(
            json!({
                "task": "BETA_WORKER_TASK",
                "executor": "native",
                "strategy": "compile_exec",
                "work_dir": ws_b.to_string_lossy(),
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let id_a = serde_json::from_str::<serde_json::Value>(&launch_a.content).unwrap()["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id_b = serde_json::from_str::<serde_json::Value>(&launch_b.content).unwrap()["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let wait_a = wait_tool
        .execute(json!({ "subagent_id": id_a, "timeout_secs": 10 }), &tctx)
        .await
        .unwrap();
    let wait_b = wait_tool
        .execute(json!({ "subagent_id": id_b, "timeout_secs": 10 }), &tctx)
        .await
        .unwrap();
    let res_a: WaitSubagentResult = serde_json::from_str(&wait_a.content).unwrap();
    let res_b: WaitSubagentResult = serde_json::from_str(&wait_b.content).unwrap();
    assert!(res_a.completed && res_b.completed);
    let summary_a = &res_a.subagents[0].outcome.as_ref().unwrap().summary;
    assert!(
        summary_a.contains("saw_own_bg=true"),
        "Alpha must see its own background job projection, got: {summary_a}"
    );
    let summary_b = &res_b.subagents[0].outcome.as_ref().unwrap().summary;
    assert_eq!(summary_b, "beta_done");

    // Beta must NEVER see Alpha's [Background Jobs] or ALPHA_BG_JOB, AND Beta's `shared-pane`
    // creation must NOT collide with Alpha's `shared-pane`!
    let beta_joined = seen_beta_msgs.lock().unwrap().join("\n");
    assert!(
        !beta_joined.contains("[Background Jobs]") && !beta_joined.contains("ALPHA_BG_JOB"),
        "Beta leaked Alpha's background job: {beta_joined}"
    );
    assert!(
        !beta_joined.contains("already exists"),
        "Beta collided with Alpha on shared-pane mux_session: {beta_joined}"
    );

    // Parent MuxSessionManager stays completely clean (0 leaked sessions from child workers).
    assert!(
        parent_mux.list_sessions().await.unwrap().is_empty(),
        "parent mux must stay free of child subagent sessions"
    );
    assert!(
        parent_mux.background_status_projection().await.is_none(),
        "parent mux must have zero leaked [Background Jobs]"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn subagent_preserves_live_mux_processes_and_reports_handoff_manifest_on_exit() {
    use qioqio_plugins::m11_multi_agent_orchestrator::SubagentMuxTemplate;
    use qioqio_tools::{MuxBackendKind, MuxConfig, MuxSessionManager, MuxSessionTool, detect_tmux};

    if !detect_tmux(&MuxConfig::default().tmux_binary) {
        return;
    }

    struct PreserveMuxLlm {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for PreserveMuxLlm {
        fn provider_id(&self) -> &str {
            "scripted-preserve-mux-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let step = self.step.fetch_add(1, Ordering::SeqCst) + 1;
            let usage = TokenUsage {
                input_tokens: 12,
                output_tokens: 6,
                ..Default::default()
            };
            if step == 1 {
                return Ok(LlmResponse {
                    model: request.model,
                    content: "Starting long background script in mux_session".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from("p-mux"),
                        "mux_session",
                        json!({
                            "action": "new_session",
                            "session_id": "long-job",
                            "command": "sleep 30"
                        }),
                    )],
                    usage,
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                });
            }
            Ok(LlmResponse {
                model: request.model,
                content: "Handoff summary: long-job is running cleanly.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws_handoff");
    std::fs::create_dir_all(&ws).unwrap();

    let mux_cfg = MuxConfig {
        backend: MuxBackendKind::Tmux,
        ..MuxConfig::default()
    };
    let parent_mux = Arc::new(MuxSessionManager::new(mux_cfg.clone(), dir.path()).unwrap());
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(&parent_mux))))
        .unwrap();
    let reg_arc = Arc::new(std::sync::RwLock::new(reg));

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: false,
            leader_to_subagent_steering: true,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(
                NativeSubagentRuntime::new(
                    Arc::new(PreserveMuxLlm {
                        step: AtomicUsize::new(0),
                    }),
                    Arc::clone(&reg_arc),
                )
                .with_subagent_mux_template(SubagentMuxTemplate {
                    mux_config: mux_cfg,
                    auto_detach: None,
                    unsandboxed_fallback: true,
                    preserve_processes_on_exit: true,
                }),
            ),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let launch = spawn_tool
        .execute(
            json!({
                "task": "Run long background job and hand off",
                "executor": "native",
                "strategy": "compile_exec",
                "work_dir": ws.to_string_lossy(),
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let sub_id = serde_json::from_str::<serde_json::Value>(&launch.content).unwrap()["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let wait_out = wait_tool
        .execute(json!({ "subagent_id": sub_id, "timeout_secs": 10 }), &tctx)
        .await
        .unwrap();
    let res: WaitSubagentResult = serde_json::from_str(&wait_out.content).unwrap();
    assert!(res.completed);
    let summary = &res.subagents[0].outcome.as_ref().unwrap().summary;
    assert!(
        summary.contains("[Preserved Live Sessions]"),
        "outcome summary must include preserved live sessions manifest, got: {summary}"
    );
    assert!(
        summary.contains("session_id=long-job"),
        "manifest must list live session_id=long-job, got: {summary}"
    );

    // Extract the tmux socket path from the manifest and verify the tmux session is STILL ALIVE
    // even after the subagent exited and dropped its MuxSessionManager!
    let sock_line = summary
        .lines()
        .find(|l| l.starts_with("mux_socket: "))
        .expect("manifest must report mux_socket path");
    let sock_path = sock_line.trim_start_matches("mux_socket: ").trim();
    let has_status = std::process::Command::new("tmux")
        .args(["-f", "/dev/null", "-S", sock_path, "has-session", "-t", "long-job"])
        .status()
        .expect("run tmux has-session");
    assert!(
        has_status.success(),
        "live tmux session 'long-job' MUST survive subagent exit when preserve_processes_on_exit=true"
    );

    // Clean up test tmux server explicitly so cargo test leaves zero orphan processes.
    let _ = std::process::Command::new("tmux")
        .args(["-f", "/dev/null", "-S", sock_path, "kill-server"])
        .status();
}

#[tokio::test]
async fn wait_subagent_rejects_wait_any_combined_with_subagent_id() {
    let dir = TempDir::new().unwrap();
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default().with_expose_spawn_subagent_tool(true),
    );
    let tctx = make_tool_ctx(dir.path());
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let err = wait_tool
        .execute(
            json!({
                "subagent_id": "sub-worker-1",
                "wait_any": true,
                "timeout_secs": 30
            }),
            &tctx,
        )
        .await
        .expect_err("combining subagent_id with wait_any=true must fail fast");
    assert!(
        err.to_string().contains("wait_any=true cannot be combined with subagent_id"),
        "unexpected error message: {err}"
    );

    // Omitting subagent_id with wait_any=true succeeds cleanly (returns immediately when 0 active).
    let ok = wait_tool
        .execute(json!({ "wait_any": true, "timeout_secs": 1 }), &tctx)
        .await
        .unwrap();
    assert!(!ok.is_error);
}

#[tokio::test]
async fn failed_native_subagent_salvages_error_progress_and_preserved_mux_manifest() {
    use qioqio_core::CoreError;
    use qioqio_plugins::m11_multi_agent_orchestrator::{SubagentMuxTemplate, SubagentStatus};
    use qioqio_tools::{MuxBackendKind, MuxConfig, MuxSessionManager, MuxSessionTool};

    let has_tmux = qioqio_tools::detect_tmux(std::path::Path::new("tmux"));

    struct FailAfterStep1Llm {
        step: AtomicUsize,
        has_tmux: bool,
    }

    #[async_trait]
    impl LlmProvider for FailAfterStep1Llm {
        fn provider_id(&self) -> &str {
            "scripted-fail-after-step1-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let step = self.step.fetch_add(1, Ordering::SeqCst) + 1;
            let usage = TokenUsage {
                input_tokens: 15,
                output_tokens: 9,
                ..Default::default()
            };
            if step == 1 {
                let args = if self.has_tmux {
                    json!({
                        "action": "new_session",
                        "session_id": "long-err-job",
                        "command": "sleep 30"
                    })
                } else {
                    json!({ "action": "list_sessions" })
                };
                return Ok(LlmResponse {
                    model: request.model,
                    content: "Discovered upload endpoint and started background probe.".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from("call-mux-1"),
                        "mux_session",
                        args,
                    )],
                    usage,
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                });
            }
            Err(CoreError::Model("upstream 429 exhausted".to_owned()))
        }
    }

    let dir = TempDir::new().unwrap();
    let ws = dir.path().join("ws_fail_salvage");
    std::fs::create_dir_all(&ws).unwrap();

    let mux_cfg = MuxConfig {
        backend: if has_tmux {
            MuxBackendKind::Tmux
        } else {
            MuxBackendKind::Builtin
        },
        ..MuxConfig::default()
    };
    let parent_mux = Arc::new(MuxSessionManager::new(mux_cfg.clone(), dir.path()).unwrap());
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(&parent_mux))))
        .unwrap();
    let reg_arc = Arc::new(std::sync::RwLock::new(reg));

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: false,
            leader_to_subagent_steering: true,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(
                NativeSubagentRuntime::new(
                    Arc::new(FailAfterStep1Llm {
                        step: AtomicUsize::new(0),
                        has_tmux,
                    }),
                    Arc::clone(&reg_arc),
                )
                .with_subagent_mux_template(SubagentMuxTemplate {
                    mux_config: mux_cfg,
                    auto_detach: None,
                    unsandboxed_fallback: true,
                    preserve_processes_on_exit: true,
                }),
            ),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let launch = spawn_tool
        .execute(
            json!({
                "task": "Probe upload endpoint",
                "executor": "native",
                "strategy": "compile_exec",
                "work_dir": ws.to_string_lossy(),
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let sub_id = serde_json::from_str::<serde_json::Value>(&launch.content).unwrap()["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let wait_out = wait_tool
        .execute(json!({ "subagent_id": sub_id, "timeout_secs": 10 }), &tctx)
        .await
        .unwrap();
    let res: WaitSubagentResult = serde_json::from_str(&wait_out.content).unwrap();
    assert!(res.completed);
    assert_eq!(res.subagents[0].status, SubagentStatus::Failed);
    let outcome = res.subagents[0]
        .outcome
        .as_ref()
        .expect("Failed subagent must still settle with salvaged SubagentOutcome");
    assert!(outcome.aborted);
    assert_eq!(outcome.used_steps, 1);
    assert_eq!(outcome.used_tokens, 24);
    assert!(!outcome.evidence_event_ids.is_empty());
    assert!(
        outcome.summary.contains("upstream 429 exhausted"),
        "must preserve failure reason, got: {}",
        outcome.summary
    );
    assert!(
        outcome.summary.contains("[Salvaged Partial Progress]"),
        "must include salvaged progress block, got: {}",
        outcome.summary
    );
    assert!(
        outcome
            .summary
            .contains("Discovered upload endpoint and started background probe."),
        "must salvage last assistant text, got: {}",
        outcome.summary
    );
    if has_tmux {
        assert!(
            outcome.summary.contains("[Preserved Live Sessions]"),
            "failed subagent must still attach preserved mux manifest, got: {}",
            outcome.summary
        );
        assert!(outcome.summary.contains("session_id=long-err-job"));
        if let Some(sock_line) = outcome.summary.lines().find(|l| l.starts_with("mux_socket: ")) {
            let sock_path = sock_line.trim_start_matches("mux_socket: ").trim();
            let _ = std::process::Command::new("tmux")
                .args(["-f", "/dev/null", "-S", sock_path, "kill-server"])
                .status();
        }
    }
}

#[tokio::test]
async fn timed_out_native_subagent_salvages_steps_tokens_and_last_assistant_note() {
    use qioqio_plugins::m11_multi_agent_orchestrator::SubagentStatus;
    use qioqio_tools::{MuxBackendKind, MuxConfig, MuxSessionManager, MuxSessionTool};

    struct SlowOnStep2Llm {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for SlowOnStep2Llm {
        fn provider_id(&self) -> &str {
            "scripted-slow-step2-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let step = self.step.fetch_add(1, Ordering::SeqCst) + 1;
            let usage = TokenUsage {
                input_tokens: 20,
                output_tokens: 10,
                ..Default::default()
            };
            if step == 1 {
                return Ok(LlmResponse {
                    model: request.model,
                    content: "Fingerprinted FastAPI backend on port 8000.".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from("call-list-1"),
                        "mux_session",
                        json!({ "action": "list_sessions" }),
                    )],
                    usage,
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                });
            }
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            Ok(LlmResponse {
                model: request.model,
                content: "too late".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let mux_cfg = MuxConfig {
        backend: MuxBackendKind::Builtin,
        ..MuxConfig::default()
    };
    let parent_mux = Arc::new(MuxSessionManager::new(mux_cfg, dir.path()).unwrap());
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(&parent_mux))))
        .unwrap();
    let reg_arc = Arc::new(std::sync::RwLock::new(reg));

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: false,
            leader_to_subagent_steering: true,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::new(SlowOnStep2Llm {
                    step: AtomicUsize::new(0),
                }),
                Arc::clone(&reg_arc),
            )),
    );

    let tctx = make_tool_ctx(dir.path());
    let spawn_tool = find_plugin_tool(&plugin, "spawn_subagent");
    let wait_tool = find_plugin_tool(&plugin, "wait_subagent");

    let launch = spawn_tool
        .execute(
            json!({
                "task": "Fingerprint target quickly",
                "executor": "native",
                "strategy": "compile_exec",
                "max_wall_secs": 1,
                "background": true
            }),
            &tctx,
        )
        .await
        .unwrap();
    let sub_id = serde_json::from_str::<serde_json::Value>(&launch.content).unwrap()["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let wait_out = wait_tool
        .execute(json!({ "subagent_id": sub_id, "timeout_secs": 10 }), &tctx)
        .await
        .unwrap();
    let res: WaitSubagentResult = serde_json::from_str(&wait_out.content).unwrap();
    assert!(res.completed);
    assert_eq!(res.subagents[0].status, SubagentStatus::Aborted);
    let outcome = res.subagents[0].outcome.as_ref().expect("timeout outcome");
    assert_eq!(outcome.used_steps, 1);
    assert_eq!(outcome.used_tokens, 30);
    assert!(!outcome.evidence_event_ids.is_empty());
    assert!(outcome.summary.contains("Subagent hypothesis timed out after 1s."));
    assert!(outcome.summary.contains("[Salvaged Partial Progress]"));
    assert!(outcome.summary.contains("Fingerprinted FastAPI backend on port 8000."));
}

#[tokio::test]
async fn parallel_native_subagent_budget_exceeded_salvages_progress_without_aborting_parent() {
    use qioqio_core::{RegistryToolRunner, Role, ToolCallSpec, ToolDispatcher};
    use qioqio_tools::ToolScheduler;

    struct SiblingAndBudgetLlm;

    #[async_trait]
    impl LlmProvider for SiblingAndBudgetLlm {
        fn provider_id(&self) -> &str {
            "sibling-and-budget-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let prompt_blob = request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if prompt_blob.contains("HIT_BUDGET_LIMIT") {
                let assistant_turns = request
                    .messages
                    .iter()
                    .filter(|m| m.role == Role::Assistant)
                    .count();
                if assistant_turns == 0 {
                    // Turn 1: emit partial findings + a tool call so step 2 runs next.
                    return Ok(LlmResponse {
                        model: request.model,
                        content: "Partial handoff: verified src/Vault.sol:1 guard check.".to_owned(),
                        reasoning_content: None,
                        tool_calls: vec![ToolCallSpec {
                            call_id: ToolCallId::from_string("c-read-1"),
                            name: "read".to_owned(),
                            arguments: json!({ "path": "src/Vault.sol" }),
                            opaque_state: None,
                        }],
                        usage: TokenUsage {
                            input_tokens: 15,
                            output_tokens: 10,
                            ..TokenUsage::default()
                        },
                        finish_reason: FinishReason::ToolCalls,
                        opaque_state: None,
                    });
                }
                // Turn 2: simulate child m10_safety_guard raising CoreError::BudgetExceeded!
                return Err(qioqio_core::CoreError::BudgetExceeded(
                    "steps 2 >= limit 2".to_owned(),
                ));
            }
            Ok(LlmResponse {
                model: request.model,
                content: "Worker-1 completed full analysis of src/Vault.sol:1.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 12,
                    output_tokens: 8,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/Vault.sol"), "contract Vault {}\n").unwrap();

    let mut child_reg = ToolRegistry::new();
    register_atomic_tools(&mut child_reg).unwrap();
    let child_reg_arc = Arc::new(StdRwLock::new(child_reg));
    let parent_session = make_parent_session();

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig {
            subagent_to_leader_messaging: false,
            leader_to_subagent_steering: false,
            ..MultiAgentOrchestratorConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_expose_spawn_subagent_tool(true)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::new(SiblingAndBudgetLlm),
                Arc::clone(&child_reg_arc),
            ))
            .with_parent_session(Arc::clone(&parent_session)),
    );

    let mut parent_reg = ToolRegistry::new();
    parent_reg
        .register_builtin(Arc::new(SpawnSubagentTool::new(plugin.subagent_delegate())))
        .unwrap();
    let runner = RegistryToolRunner(&parent_reg);
    let scheduler = ToolScheduler::new();
    let tctx = make_tool_ctx(dir.path());

    let batch = vec![
        ToolCallSpec {
            call_id: ToolCallId::from_string("w1"),
            name: "spawn_subagent".to_owned(),
            arguments: json!({
                "task": "Analyze Vault.sol cleanly",
                "executor": "native",
                "strategy": "static_search"
            }),
            opaque_state: None,
        },
        ToolCallSpec {
            call_id: ToolCallId::from_string("w2"),
            name: "spawn_subagent".to_owned(),
            arguments: json!({
                "task": "HIT_BUDGET_LIMIT deep scan",
                "executor": "native",
                "strategy": "static_search",
                "max_steps": 2
            }),
            opaque_state: None,
        },
    ];

    let results = scheduler
        .dispatch_batch(batch, &tctx, &runner)
        .await
        .expect("child BudgetExceeded must not abort parallel parent batch");
    assert_eq!(results.len(), 2);

    let out1: SubagentOutcome = serde_json::from_str(&results[0].output.content).unwrap();
    assert!(!out1.aborted);
    assert!(
        out1.summary.contains("Worker-1 completed full analysis"),
        "sibling worker-1 result must remain intact: {}",
        out1.summary
    );

    let out2: SubagentOutcome = serde_json::from_str(&results[1].output.content).unwrap();
    assert!(out2.aborted);
    assert!(
        out2.summary
            .contains("Subagent stopped on budget limit (steps 2 >= limit 2)."),
        "worker-2 summary must explain budget limit: {}",
        out2.summary
    );
    assert!(
        out2.summary.contains("[Salvaged Partial Progress]")
            && out2.summary.contains("Partial handoff: verified src/Vault.sol:1"),
        "worker-2 summary must include salvaged partial handoff: {}",
        out2.summary
    );
    assert_eq!(out2.used_steps, 1);
    assert!(
        out2.file_line_refs.iter().any(|r| r.contains("src/Vault.sol:1")),
        "salvaged citations should be extracted: {:?}",
        out2.file_line_refs
    );
}
