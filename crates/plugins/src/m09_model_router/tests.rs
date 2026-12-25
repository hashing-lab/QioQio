use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BudgetLimits, CoreError, CoreResult, DefaultSessionState, ExecutionContext,
    ExecutorKind, FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, PluginContext, PluginManager, ReasoningEffort, SessionId,
    SessionState, TokenUsage, ToolCallId, ToolCallSpec, ToolRegistry, ToolSpec,
};
struct NoopTool;

#[async_trait]
impl qioqio_core::Tool for NoopTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("noop_edit", "edits", BTreeMap::new())
    }

    async fn execute(
        &self,
        _args: serde_json::Value,
        _ctx: &qioqio_core::ToolContext,
    ) -> CoreResult<qioqio_core::ToolOutput> {
        Ok(qioqio_core::ToolOutput::ok("ok"))
    }
}

struct SandwichLlm {
    requests: StdMutex<Vec<LlmRequest>>,
    responses: StdMutex<VecDeque<LlmResponse>>,
}

#[async_trait]
impl LlmProvider for SandwichLlm {
    fn provider_id(&self) -> &str {
        "sandwich-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.requests.lock().unwrap().push(request);
        Ok(self.responses.lock().unwrap().pop_front().unwrap())
    }
}

#[tokio::test]
async fn m09_reasoning_sandwich_preserves_prefix_hash() {
    let mut cfg = ModelRouterConfig::default();
    cfg.routes.get_mut(&WorkflowStage::Plan).unwrap().model =
        Some("claude-opus".to_owned());
    cfg.routes.get_mut(&WorkflowStage::Execute).unwrap().model =
        Some("gpt-5-mini".to_owned());
    cfg.routes
        .get_mut(&WorkflowStage::Execute)
        .unwrap()
        .reasoning_effort = ReasoningEffort::Low;
    cfg.routes.get_mut(&WorkflowStage::Verify).unwrap().model =
        Some("gemini-pro".to_owned());

    let plugin = Arc::new(ModelRouterPlugin::new(cfg));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(NoopTool)).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let llm = Arc::new(SandwichLlm {
        requests: StdMutex::new(Vec::new()),
        responses: StdMutex::new(VecDeque::from([
            // Step 0 (Plan -> High)
            LlmResponse {
                model: "claude-opus".to_owned(),
                content: "plan".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "noop_edit",
                    serde_json::json!({}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            // Step 1 (Execute -> Low)
            LlmResponse {
                model: "gpt-5-mini".to_owned(),
                content: "exec".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c2"),
                    "noop_edit",
                    serde_json::json!({}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            // Step 2 (after Verification feedback -> Verify -> High)
            LlmResponse {
                model: "gemini-pro".to_owned(),
                content: "verified".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ])),
    });

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
        session: session.clone(),
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    // Enqueue a steering cue before step 2 via follow-up or run directly?
    // Actually let's test step 0 (Plan), step 1 (Execute), and a separate Verify task!
    let outcome = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "Plan and implement".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "FROZEN_PREFIX".to_owned(),
                model: "base-model".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = llm.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].model, "claude-opus");
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(reqs[1].model, "gpt-5-mini");
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());

    // Verify stage routing with reviewer role
    let llm_verify = Arc::new(SandwichLlm {
        requests: StdMutex::new(Vec::new()),
        responses: StdMutex::new(VecDeque::from([LlmResponse {
            model: "gemini-pro".to_owned(),
            content: "ok".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        }])),
    });
    let mut cfg2 = ModelRouterConfig::default();
    cfg2.routes.get_mut(&WorkflowStage::Verify).unwrap().model =
        Some("gemini-pro".to_owned());
    let plugin2 = Arc::new(ModelRouterPlugin::new(cfg2));
    let pm2 = Arc::new(PluginManager::new(2));
    let mut reg2 = ToolRegistry::new();
    reg2.register_builtin(Arc::new(NoopTool)).unwrap();
    pm2.mount(plugin2, &mut reg2).unwrap();
    let engine2 = HarnessEngine::with_default_dispatcher(
        llm_verify.clone(),
        pm2,
        Arc::new(StdRwLock::new(reg2)),
    );
    engine2
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "Review".to_owned(),
                role: "reviewer".to_owned(),
                static_system_prefix: "FROZEN_PREFIX".to_owned(),
                model: "base-model".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();
    let v_reqs = llm_verify.requests.lock().unwrap().clone();
    assert_eq!(v_reqs[0].model, "gemini-pro");
    assert_eq!(v_reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(v_reqs[0].prefix_hash(), reqs[0].prefix_hash());
}

#[tokio::test]
async fn m09_cooldown_failover_and_recovery_after_window() {
    let mut cfg = ModelRouterConfig {
        base_cooldown_ms: 40,
        max_cooldown_ms: 200,
        global_fallbacks: vec!["fallback-1".to_owned()],
        ..Default::default()
    };
    cfg.routes.get_mut(&WorkflowStage::Execute).unwrap().model = Some("primary".to_owned());

    let plugin = Arc::new(ModelRouterPlugin::new(cfg));
    let pm = PluginManager::new(2);
    let mut reg = ToolRegistry::new();
    pm.mount(plugin.clone(), &mut reg).unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::from([("stage".to_owned(), serde_json::json!("execute"))]),
    };

    let base_req = LlmRequest {
        model: "primary".to_owned(),
        static_system_prefix: "SYS".to_owned(),
        messages: vec![qioqio_core::ChatMessage::user("hi")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    let calls = Arc::new(StdMutex::new(Vec::<String>::new()));

    // Call 1: primary fails -> fails over immediately to fallback-1 -> primary enters 5s cooldown
    let calls1 = Arc::clone(&calls);
    let resp1 = pm
        .dispatch_model_call(&pctx, base_req.clone(), move |r| {
            let c = Arc::clone(&calls1);
            Box::pin(async move {
                c.lock().unwrap().push(r.model.clone());
                if r.model == "primary" {
                    Err(CoreError::Model("rate limited".to_owned()))
                } else {
                    Ok(LlmResponse {
                        model: r.model,
                        content: "ok from fallback".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    })
                }
            })
        })
        .await
        .unwrap();
    assert_eq!(resp1.model, "fallback-1");
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["primary".to_owned(), "fallback-1".to_owned()]
    );
    assert!(plugin.cooldown_snapshot().await.contains_key("primary"));

    // Call 2 (while cooling): skips primary and calls fallback-1 directly!
    calls.lock().unwrap().clear();
    let calls2 = Arc::clone(&calls);
    let resp2 = pm
        .dispatch_model_call(&pctx, base_req.clone(), move |r| {
            let c = Arc::clone(&calls2);
            Box::pin(async move {
                c.lock().unwrap().push(r.model.clone());
                Ok(LlmResponse {
                    model: r.model,
                    content: "ok".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            })
        })
        .await
        .unwrap();
    assert_eq!(resp2.model, "fallback-1");
    assert_eq!(*calls.lock().unwrap(), vec!["fallback-1".to_owned()]);

    // Wait past 40ms cooldown -> primary is healthy again!
    tokio::time::sleep(Duration::from_millis(65)).await;
    calls.lock().unwrap().clear();
    let calls3 = Arc::clone(&calls);
    let resp3 = pm
        .dispatch_model_call(&pctx, base_req, move |r| {
            let c = Arc::clone(&calls3);
            Box::pin(async move {
                c.lock().unwrap().push(r.model.clone());
                Ok(LlmResponse {
                    model: r.model,
                    content: "recovered".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            })
        })
        .await
        .unwrap();
    assert_eq!(resp3.model, "primary");
    assert_eq!(*calls.lock().unwrap(), vec!["primary".to_owned()]);
    assert!(plugin.cooldown_snapshot().await.is_empty());
}

#[tokio::test]
async fn m09_execute_effort_honored_without_manual_routes_mutation() {
    let cfg = ModelRouterConfig {
        execute_effort: ReasoningEffort::Low,
        ..Default::default()
    };
    let plugin = Arc::new(ModelRouterPlugin::new(cfg));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(NoopTool)).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let llm = Arc::new(SandwichLlm {
        requests: StdMutex::new(Vec::new()),
        responses: StdMutex::new(VecDeque::from([
            LlmResponse {
                model: "m".to_owned(),
                content: "plan".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "noop_edit",
                    serde_json::json!({}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "done".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ])),
    });

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };
    engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "Execute task".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();

    let reqs = llm.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::Low));
}

#[tokio::test]
async fn m09_does_not_retry_or_cooldown_on_policy_refusal_errors() {
    let cfg = ModelRouterConfig {
        global_fallbacks: vec!["backup-model".to_owned()],
        ..Default::default()
    };
    let plugin = Arc::new(ModelRouterPlugin::new(cfg));
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin.clone(), &mut reg).unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let req = LlmRequest {
        model: "primary-model".to_owned(),
        static_system_prefix: String::new(),
        messages: vec![qioqio_core::ChatMessage::user("hi")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    for err_msg in [
        "[policy:content_filter] blocked",
        "[policy:refusal_exhausted] all candidates refused",
    ] {
        let calls = Arc::new(StdMutex::new(Vec::<String>::new()));
        let calls_ref = calls.clone();
        let err = pm
            .dispatch_model_call(&ctx, req.clone(), move |r| {
                calls_ref.lock().unwrap().push(r.model);
                let msg = err_msg.to_owned();
                Box::pin(async move { Err(CoreError::Model(msg)) })
            })
            .await
            .expect_err("policy refusal must propagate without M09 retry");
        assert!(err.to_string().contains("[policy:"));
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["primary-model".to_owned()],
            "M09 must not double-retry policy refusal errors"
        );
        assert!(
            plugin.cooldown_snapshot().await.is_empty(),
            "M09 must never cool down healthy models on policy refusals"
        );
    }
}
