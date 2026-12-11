use std::collections::BTreeSet;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Durability, HarnessPlugin, HookDecision, ModelHookContext,
    PluginContext, PluginMetadata, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_tools::SubagentStrategy;

pub(crate) fn static_search_allowed_tools() -> BTreeSet<String> {
    [
        "read",
        "audited_rg",
        "ast_grep_wrapper",
        "bb_read",
        "bb_list",
        "tool_search",
        "list_available_executors",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) fn compile_exec_allowed_tools() -> BTreeSet<String> {
    let mut set = static_search_allowed_tools();
    for t in [
        "write",
        "hashline_edit",
        "apply_patch",
        "bash_pty",
        "mux_session",
        "deterministic_verify",
        "bb_write",
        "bb_claim",
        "bb_release",
    ] {
        set.insert(t.to_owned());
    }
    set
}

pub(crate) struct SubagentScopePlugin {
    meta: PluginMetadata,
    strategy: SubagentStrategy,
    allowed: BTreeSet<String>,
}

impl SubagentScopePlugin {
    pub(crate) fn new(strategy: SubagentStrategy) -> Self {
        let allowed = match strategy {
            SubagentStrategy::StaticSearch => static_search_allowed_tools(),
            SubagentStrategy::CompileExec => compile_exec_allowed_tools(),
        };
        Self {
            meta: PluginMetadata {
                id: "m11_subagent_scope".to_owned(),
                name: "subagent_scope".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces orthogonal StaticSearch vs CompileExec tool masking and fail-closed blocking inside isolated subagents.".to_owned(),
            },
            strategy,
            allowed,
        }
    }

    pub(crate) fn with_message_leader(mut self, allow: bool) -> Self {
        if allow {
            self.allowed.insert("message_leader".to_owned());
        } else {
            self.allowed.remove("message_leader");
        }
        self
    }
}

#[async_trait]
impl HarnessPlugin for SubagentScopePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mask = match model_ctx.visible_tool_mask.take() {
            Some(existing) => existing.intersection(&self.allowed).cloned().collect(),
            None => self.allowed.clone(),
        };
        *model_ctx.visible_tool_mask = Some(mask);
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if matches!(
            call.name.as_str(),
            "spawn_subagent" | "orchestrate_team" | "steer_subagent" | "wait_subagent"
        ) {
            return Err(CoreError::SafetyViolation(format!(
                "subagent recursion blocked: tool '{}' is forbidden inside subagent",
                call.name
            )));
        }
        if !self.allowed.contains(&call.name) {
            return Err(CoreError::SafetyViolation(format!(
                "subagent strategy {:?} forbids tool '{}'",
                self.strategy, call.name
            )));
        }
        next.call(call).await
    }
}
