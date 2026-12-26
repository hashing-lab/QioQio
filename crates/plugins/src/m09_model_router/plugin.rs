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
    /// Optional lightweight high-throughput model used for stateless `FrontierPump` probes.
    #[serde(default)]
    pub probe_fast_model: Option<String>,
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
            probe_fast_model: None,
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
    if matches!(role_l.as_str(), "frontier_probe" | "probe")
        || ctx
            .metadata
            .get("tier")
            .and_then(|v| v.as_str())
            .is_some_and(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "fast" | "flash"))
    {
        return WorkflowStage::Execute;
    }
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
    match err {
        CoreError::Cancelled
        | CoreError::SafetyViolation(_)
        | CoreError::BudgetExceeded(_)
        | CoreError::HookBlocked { .. } => true,
        // Content-policy / refusal errors are handled inside FailoverProviderPool without
        // cooling down healthy nodes; M09 must never double-retry or cool down models on them.
        CoreError::Model(msg) => {
            msg.contains("[policy:content_filter]")
                || msg.contains("[policy:soft_refusal]")
                || msg.contains("[policy:refusal_exhausted]")
        }
        _ => false,
    }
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

        let is_fast_probe = ctx
            .metadata
            .get("tier")
            .and_then(|v| v.as_str())
            .is_some_and(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "fast" | "flash"));

        let default_effort = if is_fast_probe {
            ReasoningEffort::Low
        } else {
            match stage {
                WorkflowStage::Plan | WorkflowStage::Verify => ReasoningEffort::High,
                WorkflowStage::Execute => self.config.execute_effort,
            }
        };

        let route = self.config.routes.get(&stage);
        let stage_effort = if is_fast_probe {
            ReasoningEffort::Low
        } else {
            match (stage, route) {
                (WorkflowStage::Execute, Some(r))
                    if r.reasoning_effort == ReasoningEffort::Medium
                        && self.config.execute_effort != ReasoningEffort::Medium =>
                {
                    self.config.execute_effort
                }
                (_, Some(r)) => r.reasoning_effort,
                (_, None) => default_effort,
            }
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
        let primary = if is_fast_probe
            && let Some(fast_model) = self
                .config
                .probe_fast_model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
        {
            fast_model.to_owned()
        } else {
            route
                .and_then(|r| r.model.clone())
                .unwrap_or_else(|| req.model.clone())
        };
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
