//! Scenario-gated plugin adapter for zero-KV-cache-breakage hot-switching.
//!
//! Tools are registered once at session assembly time so `LlmRequest.tools` never mutates
//! across turns (preserving `PrefixStabilityGuard` epoch 0), while hooks remain dormant until
//! `RuntimePolicyPlugin`'s live profile enables the wrapped plugin ID (e.g. `minimal` → `cyber`).

use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CompactContext, CoreResult, HarnessPlugin, HookDecision, LlmRequest,
    LlmResponse, ModelCallNext, ModelHookContext, PluginContext, PluginMetadata, StopContext, Tool,
    ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};

use super::runtime_policy::RuntimePolicyPlugin;

/// Wraps a `HarnessPlugin` mounted in standby mode so its tools remain statically registered
/// while its lifecycle hooks activate dynamically whenever `RuntimePolicyPlugin` enables its ID.
pub struct DynamicEnabledPlugin {
    inner: Arc<dyn HarnessPlugin>,
    runtime_policy: Arc<RuntimePolicyPlugin>,
}

impl DynamicEnabledPlugin {
    pub fn new(inner: Arc<dyn HarnessPlugin>, runtime_policy: Arc<RuntimePolicyPlugin>) -> Self {
        Self {
            inner,
            runtime_policy,
        }
    }

    fn is_enabled(&self) -> bool {
        let plugin_id = self.inner.metadata().id.as_str();
        self.runtime_policy
            .profile_snapshot()
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == plugin_id)
    }
}

#[async_trait]
impl HarnessPlugin for DynamicEnabledPlugin {
    fn metadata(&self) -> &PluginMetadata {
        self.inner.metadata()
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.inner.tools()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if self.is_enabled() {
            self.inner.before_agent(ctx, start).await
        } else {
            Ok(HookDecision::Continue)
        }
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.is_enabled() {
            self.inner.before_model(ctx, model_ctx).await
        } else {
            Ok(HookDecision::Continue)
        }
    }

    async fn wrap_model_call<'a>(
        &self,
        ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        if self.is_enabled() {
            self.inner.wrap_model_call(ctx, req, next).await
        } else {
            next.call(req).await
        }
    }

    async fn after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        if self.is_enabled() {
            self.inner.after_model(ctx, resp).await
        } else {
            Ok(HookDecision::Continue)
        }
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if self.is_enabled() {
            self.inner.wrap_tool_call(ctx, tool_ctx, call, next).await
        } else {
            next.call(call).await
        }
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if self.is_enabled()
            && !(self.inner.metadata().id == "m07_deterministic_verifier"
                && self.runtime_policy.hosted_tools().is_some_and(|tools| tools.plan.is_active()))
        {
            self.inner.on_stop(ctx, stop_ctx).await
        } else {
            Ok(HookDecision::Continue)
        }
    }

    async fn pre_compact(
        &self,
        ctx: &PluginContext,
        compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        if self.is_enabled() {
            self.inner.pre_compact(ctx, compact_ctx).await
        } else {
            Ok(HookDecision::Continue)
        }
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if self.is_enabled() {
            self.inner.after_agent(ctx, outcome).await
        } else {
            Ok(())
        }
    }
}
