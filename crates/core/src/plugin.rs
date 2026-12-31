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

/// Canonical system message framing for a committed `CompactionCheckpoint` summary.
///
/// Preserves the `"Compaction summary:\n"` prefix expected by resume/rollback detectors while
/// adding an explicit boundary cue so the model treats compacted work as already executed rather
/// than re-running completed tasks.
#[must_use]
pub fn format_compaction_summary_message(summary: &str) -> String {
    format!(
        "Compaction summary:\n\
         [Historical Context Before Compaction — work listed below was ALREADY executed; \
         do NOT re-execute completed tasks, re-run finished commands, or re-read unchanged files \
         unless the user's latest request explicitly asks to redo them.]\n\
         {summary}"
    )
}

#[derive(Debug, Clone)]
pub struct CompactContext {
    pub pinned_constraints: Vec<String>,
    pub messages: Vec<ChatMessage>,
    pub target_token_budget: usize,
    pub compacted_summary: Option<String>,
    pub pruned_up_to: Option<EventId>,
    /// `false` during emergency `ReactiveOverflow` compaction so plugins stay strictly
    /// deterministic and fast without risking a second model overflow or latency stall.
    pub allow_semantic_llm: bool,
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
mod tests;
