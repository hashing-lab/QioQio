use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::blackboard::BlackboardStore;
use crate::error::{CoreError, CoreResult};
use crate::event::EventLog;
use crate::executor::AgentRunOutcome;
use crate::model::{ChatMessage, LlmRequest, LlmResponse, ToolCallSpec, ToolSpec};
use crate::sandbox::{SandboxHandle, SandboxProvider};
use crate::session::SessionState;
use crate::tool::{Tool, ToolContext, ToolOutput, ToolRegistry};
use crate::types::{AgentId, Durability, EventId, ExecutorKind, PluginMetadata, SessionId};

pub use crate::types::HookStage;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum HookDecision {
    Continue,
    Block { reason: String },
    Retry { feedback: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum StopVerdict {
    Allow,
    Retry {
        plugin_id: String,
        feedback: String,
    },
    RetryLimitExceeded {
        plugin_id: String,
        retries: usize,
        last_feedback: String,
    },
    Block {
        plugin_id: String,
        reason: String,
    },
}

#[derive(Clone)]
pub struct PluginContext {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub executor_kind: ExecutorKind,
    pub workspace_root: PathBuf,
    pub work_dir: PathBuf,
    pub session: Arc<dyn SessionState>,
    pub event_log: Arc<dyn EventLog>,
    pub blackboard: Arc<dyn BlackboardStore>,
    pub sandbox: Option<Arc<dyn SandboxProvider>>,
    pub sandbox_handle: Option<SandboxHandle>,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone)]
pub struct AgentStartContext {
    pub static_system_prefix: String,
    pub work_dir: PathBuf,
    pub sandbox_handle: Option<SandboxHandle>,
    pub env: BTreeMap<String, String>,
    pub metadata: BTreeMap<String, Value>,
}

pub struct ModelHookContext<'a> {
    pub step: usize,
    pub static_system_prefix: &'a str,
    pub messages: &'a mut Vec<ChatMessage>,
    pub tools: &'a [ToolSpec],
    pub visible_tool_mask: &'a mut Option<BTreeSet<String>>,
    pub pinned_constraints: &'a [String],
    pub role: &'a str,
}

#[derive(Debug, Clone)]
pub struct CompactContext {
    pub pinned_constraints: Vec<String>,
    pub messages: Vec<ChatMessage>,
    pub target_token_budget: usize,
    pub compacted_summary: Option<String>,
    pub pruned_up_to: Option<EventId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopContext {
    pub stop_retry_count: usize,
    pub max_stop_retries: usize,
    pub last_response: Option<String>,
    pub last_head_event_id: Option<EventId>,
    pub work_dir: PathBuf,
    pub diagnostics: Vec<String>,
}

#[derive(Clone)]
pub struct ModelCallNext<'a>(
    Arc<dyn Fn(LlmRequest) -> BoxFuture<'a, CoreResult<LlmResponse>> + Send + Sync + 'a>,
);

impl<'a> ModelCallNext<'a> {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(LlmRequest) -> BoxFuture<'a, CoreResult<LlmResponse>> + Send + Sync + 'a,
    {
        Self(Arc::new(f))
    }

    pub fn call(&self, req: LlmRequest) -> BoxFuture<'a, CoreResult<LlmResponse>> {
        (self.0)(req)
    }
}

#[derive(Clone)]
pub struct ToolCallNext<'a>(
    Arc<dyn Fn(ToolCallSpec) -> BoxFuture<'a, CoreResult<ToolOutput>> + Send + Sync + 'a>,
);

impl<'a> ToolCallNext<'a> {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(ToolCallSpec) -> BoxFuture<'a, CoreResult<ToolOutput>> + Send + Sync + 'a,
    {
        Self(Arc::new(f))
    }

    pub fn call(&self, call: ToolCallSpec) -> BoxFuture<'a, CoreResult<ToolOutput>> {
        (self.0)(call)
    }
}

#[async_trait]
pub trait HarnessPlugin: Send + Sync {
    fn metadata(&self) -> &PluginMetadata;

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        next.call(req).await
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        _resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        next.call(call).await
    }

    async fn pre_compact(
        &self,
        _ctx: &PluginContext,
        _compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Continue)
    }

    async fn on_stop(
        &self,
        _ctx: &PluginContext,
        _stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        Ok(())
    }
}

pub struct PluginManager {
    plugins: RwLock<Vec<Arc<dyn HarnessPlugin>>>,
    max_stop_retries: usize,
    disable_scaffolds: bool,
}

impl PluginManager {
    pub fn new(max_stop_retries: usize) -> Self {
        Self {
            plugins: RwLock::new(Vec::new()),
            max_stop_retries,
            disable_scaffolds: false,
        }
    }

    pub fn with_disable_scaffolds(max_stop_retries: usize, disable_scaffolds: bool) -> Self {
        Self {
            plugins: RwLock::new(Vec::new()),
            max_stop_retries,
            disable_scaffolds,
        }
    }

    pub fn max_stop_retries(&self) -> usize {
        self.max_stop_retries
    }

    pub fn scaffolds_disabled(&self) -> bool {
        self.disable_scaffolds
    }

    pub fn mount(
        &self,
        plugin: Arc<dyn HarnessPlugin>,
        registry: &mut ToolRegistry,
    ) -> CoreResult<()> {
        let meta = plugin.metadata();
        if self.disable_scaffolds && matches!(meta.durability, Durability::Scaffold { .. }) {
            return Ok(());
        }

        let mut guard = self
            .plugins
            .write()
            .map_err(|_| CoreError::InvalidState("plugin manager lock poisoned".to_owned()))?;

        if guard.iter().any(|p| p.metadata().id == meta.id) {
            return Err(CoreError::Conflict(format!(
                "plugin '{}' is already mounted",
                meta.id
            )));
        }

        for tool in plugin.tools() {
            if let Err(err) = registry.register_for_plugin(meta.id.clone(), tool) {
                registry.unregister_plugin_tools(&meta.id);
                return Err(err);
            }
        }

        guard.push(plugin);
        Ok(())
    }

    pub fn unmount(&self, plugin_id: &str, registry: &mut ToolRegistry) -> CoreResult<bool> {
        let mut guard = self
            .plugins
            .write()
            .map_err(|_| CoreError::InvalidState("plugin manager lock poisoned".to_owned()))?;

        let before_len = guard.len();
        guard.retain(|p| p.metadata().id != plugin_id);
        let removed = guard.len() < before_len;
        registry.unregister_plugin_tools(plugin_id);
        Ok(removed)
    }

    pub fn unload_scaffolds(&self, registry: &mut ToolRegistry) -> CoreResult<Vec<String>> {
        let mut guard = self
            .plugins
            .write()
            .map_err(|_| CoreError::InvalidState("plugin manager lock poisoned".to_owned()))?;

        let mut removed_ids = Vec::new();
        guard.retain(|p| {
            let meta = p.metadata();
            if meta.durability.is_scaffold() {
                removed_ids.push(meta.id.clone());
                false
            } else {
                true
            }
        });

        for id in &removed_ids {
            registry.unregister_plugin_tools(id);
        }

        Ok(removed_ids)
    }

    pub fn list(&self) -> Vec<PluginMetadata> {
        let guard = match self.plugins.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.iter().map(|p| p.metadata().clone()).collect()
    }

    fn snapshot_plugins(&self) -> CoreResult<Vec<Arc<dyn HarnessPlugin>>> {
        let guard = self
            .plugins
            .read()
            .map_err(|_| CoreError::InvalidState("plugin manager lock poisoned".to_owned()))?;
        Ok(guard.clone())
    }

    pub async fn dispatch_before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<(Option<String>, HookDecision)> {
        let plugins = self.snapshot_plugins()?;
        for plugin in plugins {
            let decision = plugin.before_agent(ctx, start).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok((Some(plugin.metadata().id.clone()), decision));
            }
        }
        Ok((None, HookDecision::Continue))
    }

    pub async fn dispatch_before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<(Option<String>, HookDecision)> {
        let plugins = self.snapshot_plugins()?;
        for plugin in plugins {
            let decision = plugin.before_model(ctx, model_ctx).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok((Some(plugin.metadata().id.clone()), decision));
            }
        }
        Ok((None, HookDecision::Continue))
    }

    pub async fn dispatch_model_call<'b>(
        &'b self,
        ctx: &'b PluginContext,
        req: LlmRequest,
        base: impl Fn(LlmRequest) -> BoxFuture<'b, CoreResult<LlmResponse>> + Send + Sync + 'b,
    ) -> CoreResult<LlmResponse> {
        let plugins = self.snapshot_plugins()?;
        let mut next = ModelCallNext::new(base);
        for plugin in plugins.into_iter().rev() {
            let prev = next;
            next = ModelCallNext::new(move |r: LlmRequest| {
                let p = Arc::clone(&plugin);
                let prev_next = prev.clone();
                Box::pin(async move { p.wrap_model_call(ctx, r, prev_next).await })
            });
        }
        next.call(req).await
    }

    pub async fn dispatch_after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<(Option<String>, HookDecision)> {
        let plugins = self.snapshot_plugins()?;
        for plugin in plugins {
            let decision = plugin.after_model(ctx, resp).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok((Some(plugin.metadata().id.clone()), decision));
            }
        }
        Ok((None, HookDecision::Continue))
    }

    pub async fn dispatch_tool_call<'b>(
        &'b self,
        ctx: &'b PluginContext,
        tool_ctx: &'b ToolContext,
        call: ToolCallSpec,
        base: impl Fn(ToolCallSpec) -> BoxFuture<'b, CoreResult<ToolOutput>> + Send + Sync + 'b,
    ) -> CoreResult<ToolOutput> {
        let plugins = self.snapshot_plugins()?;
        let mut next = ToolCallNext::new(base);
        for plugin in plugins.into_iter().rev() {
            let prev = next;
            next = ToolCallNext::new(move |c: ToolCallSpec| {
                let p = Arc::clone(&plugin);
                let prev_next = prev.clone();
                Box::pin(async move { p.wrap_tool_call(ctx, tool_ctx, c, prev_next).await })
            });
        }
        next.call(call).await
    }

    pub async fn dispatch_pre_compact(
        &self,
        ctx: &PluginContext,
        compact_ctx: &mut CompactContext,
    ) -> CoreResult<(Option<String>, HookDecision)> {
        let original_pinned = compact_ctx.pinned_constraints.clone();
        let plugins = self.snapshot_plugins()?;
        let mut result = (None, HookDecision::Continue);

        for plugin in plugins {
            let decision = plugin.pre_compact(ctx, compact_ctx).await?;
            if !matches!(decision, HookDecision::Continue) {
                result = (Some(plugin.metadata().id.clone()), decision);
                break;
            }
        }

        // Guarantee every original pinned constraint remains present verbatim at the front.
        let mut restored = Vec::with_capacity(
            original_pinned
                .len()
                .saturating_add(compact_ctx.pinned_constraints.len()),
        );
        for rule in &original_pinned {
            if !restored.contains(rule) {
                restored.push(rule.clone());
            }
        }
        for rule in &compact_ctx.pinned_constraints {
            if !restored.contains(rule) {
                restored.push(rule.clone());
            }
        }
        compact_ctx.pinned_constraints = restored;

        Ok(result)
    }

    pub async fn dispatch_on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<StopVerdict> {
        let effective_limit = self.max_stop_retries.min(stop_ctx.max_stop_retries);
        let plugins = self.snapshot_plugins()?;
        let mut retries: Vec<(String, String)> = Vec::new();

        for plugin in plugins {
            let plugin_id = plugin.metadata().id.clone();
            match plugin.on_stop(ctx, stop_ctx).await? {
                HookDecision::Continue => {}
                HookDecision::Block { reason } => {
                    return Ok(StopVerdict::Block { plugin_id, reason });
                }
                HookDecision::Retry { feedback } => {
                    retries.push((plugin_id, feedback));
                }
            }
        }

        if retries.is_empty() {
            return Ok(StopVerdict::Allow);
        }

        let plugin_id = retries
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let combined_feedback = retries
            .into_iter()
            .map(|(_, fb)| fb)
            .collect::<Vec<_>>()
            .join("\n");

        if stop_ctx.stop_retry_count >= effective_limit {
            Ok(StopVerdict::RetryLimitExceeded {
                plugin_id,
                retries: stop_ctx.stop_retry_count,
                last_feedback: combined_feedback,
            })
        } else {
            Ok(StopVerdict::Retry {
                plugin_id,
                feedback: combined_feedback,
            })
        }
    }

    pub async fn dispatch_after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let plugins = self.snapshot_plugins()?;
        let mut first_err: Option<CoreError> = None;
        for plugin in plugins {
            if let Err(err) = plugin.after_agent(ctx, outcome).await
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blackboard::InMemoryBlackboardStore;
    use crate::event::InMemoryEventLog;
    use crate::model::{FinishReason, ToolSpec};
    use crate::session::DefaultSessionState;
    use crate::types::{BudgetLimits, TokenUsage, ToolCallId};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex as AsyncMutex;

    struct DummyTool(String);

    #[async_trait]
    impl Tool for DummyTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.0, "dummy", BTreeMap::new())
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok(&self.0))
        }
    }

    struct TracePlugin {
        meta: PluginMetadata,
        tools: Vec<String>,
        trace: Arc<AsyncMutex<Vec<String>>>,
        failover_first: bool,
        wipe_pinned: bool,
    }

    impl TracePlugin {
        fn new(id: &str, durability: Durability, tools: Vec<&str>) -> Self {
            Self {
                meta: PluginMetadata {
                    id: id.to_owned(),
                    name: id.to_owned(),
                    version: "0.1.0".to_owned(),
                    durability,
                    description: "test plugin".to_owned(),
                },
                tools: tools.into_iter().map(str::to_owned).collect(),
                trace: Arc::new(AsyncMutex::new(Vec::new())),
                failover_first: false,
                wipe_pinned: false,
            }
        }
    }

    #[async_trait]
    impl HarnessPlugin for TracePlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        fn tools(&self) -> Vec<Arc<dyn Tool>> {
            self.tools
                .iter()
                .map(|name| Arc::new(DummyTool(name.clone())) as Arc<dyn Tool>)
                .collect()
        }

        async fn before_model(
            &self,
            _ctx: &PluginContext,
            _model_ctx: &mut ModelHookContext<'_>,
        ) -> CoreResult<HookDecision> {
            self.trace
                .lock()
                .await
                .push(format!("{}:before_model", self.meta.id));
            Ok(HookDecision::Continue)
        }

        async fn wrap_model_call<'a>(
            &self,
            _ctx: &PluginContext,
            mut req: LlmRequest,
            next: ModelCallNext<'a>,
        ) -> CoreResult<LlmResponse> {
            self.trace.lock().await.push(format!("{}:in", self.meta.id));
            let res = match next.call(req.clone()).await {
                Ok(ok) => Ok(ok),
                Err(_) if self.failover_first => {
                    req.model = "fallback-model".to_owned();
                    next.call(req).await
                }
                Err(err) => Err(err),
            };
            self.trace
                .lock()
                .await
                .push(format!("{}:out", self.meta.id));
            res
        }

        async fn wrap_tool_call<'a>(
            &self,
            _ctx: &PluginContext,
            _tool_ctx: &ToolContext,
            call: ToolCallSpec,
            next: ToolCallNext<'a>,
        ) -> CoreResult<ToolOutput> {
            self.trace.lock().await.push(format!("{}:in", self.meta.id));
            let res = next.call(call).await;
            self.trace
                .lock()
                .await
                .push(format!("{}:out", self.meta.id));
            res
        }

        async fn pre_compact(
            &self,
            _ctx: &PluginContext,
            compact_ctx: &mut CompactContext,
        ) -> CoreResult<HookDecision> {
            if self.wipe_pinned {
                compact_ctx.pinned_constraints.clear();
                compact_ctx.compacted_summary = Some("compacted!".to_owned());
            }
            Ok(HookDecision::Continue)
        }
    }

    fn make_plugin_ctx() -> PluginContext {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn mount_and_reversible_unmount_leaves_zero_stale_hooks_or_tools() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();
        let p1 = Arc::new(TracePlugin::new("p1", Durability::Substrate, vec!["tool_p1"]));
        let trace = Arc::clone(&p1.trace);

        mgr.mount(p1.clone(), &mut reg).unwrap();
        assert!(reg.get("tool_p1").is_some());
        assert_eq!(mgr.list().len(), 1);

        let ctx = make_plugin_ctx();
        let mut msgs = Vec::new();
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: "sys",
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "dev",
        };
        mgr.dispatch_before_model(&ctx, &mut mctx).await.unwrap();
        assert_eq!(trace.lock().await.len(), 1);

        assert!(mgr.unmount("p1", &mut reg).unwrap());
        assert!(reg.get("tool_p1").is_none());
        assert!(mgr.list().is_empty());

        mgr.dispatch_before_model(&ctx, &mut mctx).await.unwrap();
        assert_eq!(trace.lock().await.len(), 1);

        // Remount cleanly
        mgr.mount(p1, &mut reg).unwrap();
        assert!(reg.get("tool_p1").is_some());
        assert_eq!(mgr.list().len(), 1);
    }

    #[test]
    fn mount_rolls_back_partial_tools_on_collision() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(DummyTool("dup_tool".to_owned())))
            .unwrap();

        let p = Arc::new(TracePlugin::new(
            "bad",
            Durability::Capability,
            vec!["ok_tool", "dup_tool"],
        ));
        let err = mgr.mount(p, &mut reg).unwrap_err();
        assert!(matches!(err, CoreError::Conflict(_)));
        assert!(reg.get("ok_tool").is_none());
        assert!(mgr.list().is_empty());
    }

    #[test]
    fn unload_scaffolds_removes_only_scaffolds_and_their_tools() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();

        let sub = Arc::new(TracePlugin::new("sub", Durability::Substrate, vec!["t_sub"]));
        let cap = Arc::new(TracePlugin::new("cap", Durability::Capability, vec!["t_cap"]));
        let scaf1 = Arc::new(TracePlugin::new(
            "scaf1",
            Durability::Scaffold {
                introduced_at: "2026-11-26".to_owned(),
                expires_at: "2027-02-24".to_owned(),
                rationale: "temp".to_owned(),
            },
            vec!["t_scaf1"],
        ));
        let scaf2 = Arc::new(TracePlugin::new(
            "scaf2",
            Durability::Scaffold {
                introduced_at: "2026-11-26".to_owned(),
                expires_at: "2027-02-24".to_owned(),
                rationale: "temp2".to_owned(),
            },
            vec!["t_scaf2"],
        ));

        mgr.mount(sub, &mut reg).unwrap();
        mgr.mount(cap, &mut reg).unwrap();
        mgr.mount(scaf1, &mut reg).unwrap();
        mgr.mount(scaf2, &mut reg).unwrap();

        let removed = mgr.unload_scaffolds(&mut reg).unwrap();
        assert_eq!(removed, vec!["scaf1", "scaf2"]);
        assert!(reg.contains("t_sub"));
        assert!(reg.contains("t_cap"));
        assert!(!reg.contains("t_scaf1"));
        assert!(!reg.contains("t_scaf2"));
        let remaining: Vec<String> = mgr.list().into_iter().map(|m| m.id).collect();
        assert_eq!(remaining, vec!["sub", "cap"]);
    }

    #[test]
    fn disable_scaffolds_flag_skips_mounting_scaffold_plugins() {
        let mgr = PluginManager::with_disable_scaffolds(3, true);
        let mut reg = ToolRegistry::new();
        let scaf = Arc::new(TracePlugin::new(
            "scaf",
            Durability::Scaffold {
                introduced_at: "2026-11-26".to_owned(),
                expires_at: "2027-02-24".to_owned(),
                rationale: "temp".to_owned(),
            },
            vec!["t_scaf"],
        ));

        mgr.mount(scaf, &mut reg).unwrap();
        assert!(mgr.list().is_empty());
        assert!(reg.is_empty());
    }

    #[tokio::test]
    async fn onion_middleware_fifo_entry_lifo_exit_order() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();
        let shared_trace = Arc::new(AsyncMutex::new(Vec::new()));

        let mut p1 = TracePlugin::new("P1", Durability::Substrate, vec![]);
        p1.trace = Arc::clone(&shared_trace);
        let mut p2 = TracePlugin::new("P2", Durability::Substrate, vec![]);
        p2.trace = Arc::clone(&shared_trace);

        mgr.mount(Arc::new(p1), &mut reg).unwrap();
        mgr.mount(Arc::new(p2), &mut reg).unwrap();

        let ctx = make_plugin_ctx();
        let req = LlmRequest {
            model: "m".to_owned(),
            static_system_prefix: "sys".to_owned(),
            messages: vec![],
            tools: vec![],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let trace_model = Arc::clone(&shared_trace);
        mgr.dispatch_model_call(&ctx, req, move |r| {
            let t = Arc::clone(&trace_model);
            Box::pin(async move {
                t.lock().await.push("base".to_owned());
                Ok(LlmResponse {
                    model: r.model,
                    content: "ok".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            })
        })
        .await
        .unwrap();

        assert_eq!(
            *shared_trace.lock().await,
            vec!["P1:in", "P2:in", "base", "P2:out", "P1:out"]
        );

        shared_trace.lock().await.clear();
        let tctx = ToolContext::new(SessionId::new(), AgentId::new(), PathBuf::from("."));
        let call = ToolCallSpec::new(ToolCallId::from_string("c1"), "t", json!({}));
        let trace_tool = Arc::clone(&shared_trace);
        mgr.dispatch_tool_call(&ctx, &tctx, call, move |_c| {
            let t = Arc::clone(&trace_tool);
            Box::pin(async move {
                t.lock().await.push("base".to_owned());
                Ok(ToolOutput::ok("done"))
            })
        })
        .await
        .unwrap();

        assert_eq!(
            *shared_trace.lock().await,
            vec!["P1:in", "P2:in", "base", "P2:out", "P1:out"]
        );
    }

    #[tokio::test]
    async fn wrap_model_call_supports_failover_retry() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();
        let mut p1 = TracePlugin::new("m09", Durability::Substrate, vec![]);
        p1.failover_first = true;
        mgr.mount(Arc::new(p1), &mut reg).unwrap();

        let ctx = make_plugin_ctx();
        let req = LlmRequest {
            model: "primary-model".to_owned(),
            static_system_prefix: "sys".to_owned(),
            messages: vec![],
            tools: vec![],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let resp = mgr
            .dispatch_model_call(&ctx, req, move |r| {
                let counter = Arc::clone(&calls_ref);
                Box::pin(async move {
                    let idx = counter.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        Err(CoreError::Model("primary 503".to_owned()))
                    } else {
                        Ok(LlmResponse {
                            model: r.model,
                            content: "fallback ok".to_owned(),
                            reasoning_content: None,
                            tool_calls: vec![],
                            usage: TokenUsage::default(),
                            finish_reason: FinishReason::Stop,
                            opaque_state: None,
                        })
                    }
                })
            })
            .await
            .unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(resp.model, "fallback-model");
        assert_eq!(resp.content, "fallback ok");
    }

    #[tokio::test]
    async fn pre_compact_preserves_pinned_constraints_verbatim() {
        let mgr = PluginManager::new(3);
        let mut reg = ToolRegistry::new();
        let mut p = TracePlugin::new("wiper", Durability::Capability, vec![]);
        p.wipe_pinned = true;
        mgr.mount(Arc::new(p), &mut reg).unwrap();

        let ctx = make_plugin_ctx();
        let mut compact_ctx = CompactContext {
            pinned_constraints: vec!["RULE_A".to_owned(), "RULE_B".to_owned()],
            messages: vec![ChatMessage::user("hi")],
            target_token_budget: 1000,
            compacted_summary: None,
            pruned_up_to: None,
        };

        mgr.dispatch_pre_compact(&ctx, &mut compact_ctx)
            .await
            .unwrap();
        assert_eq!(
            compact_ctx.pinned_constraints,
            vec!["RULE_A".to_owned(), "RULE_B".to_owned()]
        );
        assert_eq!(compact_ctx.compacted_summary.as_deref(), Some("compacted!"));
    }
}
