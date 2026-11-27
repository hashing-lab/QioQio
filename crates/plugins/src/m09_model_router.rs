use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, CacheHint, CoreError, CoreResult, Durability, HarnessPlugin,
    HookDecision, LlmRequest, LlmResponse, ModelCallNext, ModelHookContext, PluginContext,
    PluginMetadata, ReasoningEffort, Role, SessionId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::Instant;

pub const PLUGIN_ID: &str = "m09_model_router";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStage {
    Plan,
    Execute,
    Verify,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageRouteConfig {
    pub model: Option<String>,
    pub reasoning_effort: ReasoningEffort,
    #[serde(default)]
    pub fallback_models: Vec<String>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub cache_hint: Option<CacheHint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRouterConfig {
    pub routes: BTreeMap<WorkflowStage, StageRouteConfig>,
    pub global_fallbacks: Vec<String>,
    pub execute_effort: ReasoningEffort,
    pub base_cooldown_ms: u64,
    pub max_cooldown_ms: u64,
    pub preserve_explicit_effort: bool,
}

impl Default for ModelRouterConfig {
    fn default() -> Self {
        let mut routes = BTreeMap::new();
        routes.insert(
            WorkflowStage::Plan,
            StageRouteConfig {
                model: None,
                reasoning_effort: ReasoningEffort::High,
                fallback_models: Vec::new(),
                temperature: None,
                max_tokens: None,
                cache_hint: None,
            },
        );
        routes.insert(
            WorkflowStage::Execute,
            StageRouteConfig {
                model: None,
                reasoning_effort: ReasoningEffort::Medium,
                fallback_models: Vec::new(),
                temperature: None,
                max_tokens: None,
                cache_hint: None,
            },
        );
        routes.insert(
            WorkflowStage::Verify,
            StageRouteConfig {
                model: None,
                reasoning_effort: ReasoningEffort::High,
                fallback_models: Vec::new(),
                temperature: None,
                max_tokens: None,
                cache_hint: None,
            },
        );
        Self {
            routes,
            global_fallbacks: Vec::new(),
            execute_effort: ReasoningEffort::Medium,
            base_cooldown_ms: 5_000,
            max_cooldown_ms: 60_000,
            preserve_explicit_effort: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CooldownEntry {
    pub consecutive_failures: u32,
    pub cooldown_until: Instant,
    pub last_error: String,
}

pub struct ModelRouterPlugin {
    meta: PluginMetadata,
    config: ModelRouterConfig,
    stage_cache: StdMutex<HashMap<(SessionId, AgentId), WorkflowStage>>,
    cooldowns: Mutex<BTreeMap<String, CooldownEntry>>,
}

impl ModelRouterPlugin {
    pub fn new(mut config: ModelRouterConfig) -> Self {
        if let Some(exec_route) = config.routes.get_mut(&WorkflowStage::Execute)
            && exec_route.reasoning_effort == ReasoningEffort::Medium
            && config.execute_effort != ReasoningEffort::Medium
        {
            exec_route.reasoning_effort = config.execute_effort;
        }
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "model_router".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Heterogeneous stage model routing, Reasoning Sandwich budget allocation, and exponential-backoff failover cooldown pool.".to_owned(),
            },
            config,
            stage_cache: StdMutex::new(HashMap::new()),
            cooldowns: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn config(&self) -> &ModelRouterConfig {
        &self.config
    }

    pub async fn cooldown_snapshot(&self) -> BTreeMap<String, CooldownEntry> {
        self.cooldowns.lock().await.clone()
    }
}

impl Default for ModelRouterPlugin {
    fn default() -> Self {
        Self::new(ModelRouterConfig::default())
    }
}

fn parse_stage_str(s: &str) -> Option<WorkflowStage> {
    match s.trim().to_lowercase().as_str() {
        "plan" | "planning" => Some(WorkflowStage::Plan),
        "execute" | "exec" => Some(WorkflowStage::Execute),
        "verify" | "verification" | "review" => Some(WorkflowStage::Verify),
        _ => None,
    }
}

fn resolve_stage(ctx: &PluginContext, model_ctx: &ModelHookContext<'_>) -> WorkflowStage {
    if let Some(stage_val) = ctx.metadata.get("stage").and_then(|v| v.as_str())
        && let Some(parsed) = parse_stage_str(stage_val)
    {
        return parsed;
    }

    let role_l = model_ctx.role.to_lowercase();
    if matches!(
        role_l.as_str(),
        "planner" | "architect" | "plan" | "strategist"
    ) {
        return WorkflowStage::Plan;
    }
    if matches!(
        role_l.as_str(),
        "reviewer" | "critic" | "verifier" | "auditor" | "verify"
    ) {
        return WorkflowStage::Verify;
    }
    if matches!(role_l.as_str(), "worker" | "coder" | "executor" | "execute") {
        return WorkflowStage::Execute;
    }

    if let Some(last_user) = model_ctx
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
    {
        let content_l = last_user.content.to_lowercase();
        if content_l.contains("[posttooluse")
            || content_l.contains("[deterministicverifier]")
            || content_l.contains("[cleancritic]")
            || content_l.contains("verification")
            || content_l.contains("on_stop")
            || content_l.contains("cargo test")
        {
            return WorkflowStage::Verify;
        }
    }

    if model_ctx.step == 0 {
        WorkflowStage::Plan
    } else {
        WorkflowStage::Execute
    }
}

fn is_non_retryable(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::SafetyViolation(_)
            | CoreError::BudgetExceeded(_)
            | CoreError::HookBlocked { .. }
    )
}

#[async_trait]
impl HarnessPlugin for ModelRouterPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let stage = resolve_stage(ctx, model_ctx);
        if let Ok(mut guard) = self.stage_cache.lock() {
            guard.insert((ctx.session_id.clone(), ctx.agent_id.clone()), stage);
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        ctx: &PluginContext,
        mut req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        let stage = self
            .stage_cache
            .lock()
            .ok()
            .and_then(|g| g.get(&(ctx.session_id.clone(), ctx.agent_id.clone())).copied())
            .or_else(|| {
                ctx.metadata
                    .get("stage")
                    .and_then(|v| v.as_str())
                    .and_then(parse_stage_str)
            })
            .unwrap_or(WorkflowStage::Execute);

        let default_effort = match stage {
            WorkflowStage::Plan | WorkflowStage::Verify => ReasoningEffort::High,
            WorkflowStage::Execute => self.config.execute_effort,
        };

        let route = self.config.routes.get(&stage);
        let stage_effort = match (stage, route) {
            (WorkflowStage::Execute, Some(r))
                if r.reasoning_effort == ReasoningEffort::Medium
                    && self.config.execute_effort != ReasoningEffort::Medium =>
            {
                self.config.execute_effort
            }
            (_, Some(r)) => r.reasoning_effort,
            (_, None) => default_effort,
        };

        if !self.config.preserve_explicit_effort || req.reasoning_effort.is_none() {
            req.reasoning_effort = Some(stage_effort);
        }

        if let Some(r) = route {
            if req.temperature.is_none() {
                req.temperature = r.temperature;
            }
            if req.max_tokens.is_none() {
                req.max_tokens = r.max_tokens;
            }
            if req.cache_hint.is_none() {
                req.cache_hint = r.cache_hint.clone();
            }
        }

        // Build deduplicated ordered candidate list
        let mut candidates = Vec::new();
        let primary = route
            .and_then(|r| r.model.clone())
            .unwrap_or_else(|| req.model.clone());
        if !primary.is_empty() {
            candidates.push(primary);
        }
        if let Some(r) = route {
            for m in &r.fallback_models {
                if !m.is_empty() && !candidates.contains(m) {
                    candidates.push(m.clone());
                }
            }
        }
        for m in &self.config.global_fallbacks {
            if !m.is_empty() && !candidates.contains(m) {
                candidates.push(m.clone());
            }
        }
        if candidates.is_empty() {
            candidates.push(req.model.clone());
        }

        // Partition into healthy vs cooling using tokio::time::Instant
        let now = Instant::now();
        let attempt_list: Vec<String> = {
            let cd = self.cooldowns.lock().await;
            let mut healthy = Vec::new();
            let mut cooling: Vec<(Instant, String)> = Vec::new();
            for model in candidates {
                match cd.get(&model) {
                    Some(entry) if now < entry.cooldown_until => {
                        cooling.push((entry.cooldown_until, model));
                    }
                    _ => healthy.push(model),
                }
            }
            if healthy.is_empty() {
                cooling.sort_by_key(|(until, _)| *until);
                cooling
                    .into_iter()
                    .take(1)
                    .map(|(_, m)| m)
                    .collect()
            } else {
                healthy
            }
        };

        let mut last_err: Option<CoreError> = None;
        for attempt_model in attempt_list {
            let mut attempt_req = req.clone();
            attempt_req.model = attempt_model.clone();

            match next.call(attempt_req).await {
                Ok(resp) => {
                    self.cooldowns.lock().await.remove(&attempt_model);
                    return Ok(resp);
                }
                Err(err) => {
                    if is_non_retryable(&err) {
                        return Err(err);
                    }
                    let err_msg = err.to_string();
                    let mut cd = self.cooldowns.lock().await;
                    let entry = cd.entry(attempt_model).or_insert(CooldownEntry {
                        consecutive_failures: 0,
                        cooldown_until: Instant::now(),
                        last_error: String::new(),
                    });
                    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                    let shift = entry.consecutive_failures.saturating_sub(1).min(30);
                    let mult = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
                    let backoff_ms = self
                        .config
                        .base_cooldown_ms
                        .saturating_mul(mult)
                        .min(self.config.max_cooldown_ms);
                    entry.cooldown_until = Instant::now() + Duration::from_millis(backoff_ms);
                    entry.last_error = err_msg;
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| CoreError::Model("all model candidates exhausted".to_owned())))
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if let Ok(mut guard) = self.stage_cache.lock() {
            guard.remove(&(ctx.session_id.clone(), ctx.agent_id.clone()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentTask, BudgetLimits, DefaultSessionState, ExecutionContext, ExecutorKind, FinishReason,
        HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, PluginManager,
        SessionState, TokenUsage, ToolCallId, ToolCallSpec, ToolRegistry, ToolSpec,
    };
    use std::collections::VecDeque;
    use std::sync::{Arc, RwLock as StdRwLock};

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
}
