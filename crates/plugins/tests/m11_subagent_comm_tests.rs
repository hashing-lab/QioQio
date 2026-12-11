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

    let err_off = SpawnSubagentTool::new(plugin_off.subagent_delegate())
        .execute(
            json!({
                "task": "Inspect src/auth.rs",
                "executor": "native",
                "strategy": "static_search"
            }),
            &tctx,
        )
        .await
        .expect_err("hallucinated message_leader call must fail closed when disabled");
    assert!(
        err_off.to_string().contains("forbids tool 'message_leader'"),
        "expected fail-closed scope guard error, got: {err_off}"
    );

    // Tool was NOT exposed to the subagent and zero messages reached leader.
    {
        let reqs = seen_off.lock().unwrap();
        assert!(
            reqs[0].tools.iter().all(|t| t.name != "message_leader"),
            "message_leader must be masked when disabled"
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
