use std::sync::{Arc, RwLock, Weak};

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Durability, EventEnvelope, EventPayload, ExecutorKind, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionState, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_profiles::ProfileConfig;
use serde_json::Value;

use crate::interactive::plan_lease::PlanModePlugin;

use super::runtime_policy::RuntimePolicyPlugin;
use super::telemetry::KNOWN_MODULE_IDS;

tokio::task_local! {
    pub(super) static DELEGATION_CALL_ID: String;
}

type DesktopObserver = (
    Arc<crate::interactive::hosted_state::HostedSessionState>,
    Weak<RuntimePolicyPlugin>,
);

pub(crate) struct HostedDelegationProgress {
    meta: PluginMetadata,
    parent_session: Arc<dyn SessionState>,
    desktop: Option<DesktopObserver>,
}

impl HostedDelegationProgress {
    pub fn new(
        parent_session: Arc<dyn SessionState>,
        desktop: Option<DesktopObserver>,
    ) -> Self {
        Self {
            meta: PluginMetadata {
                id: "desktop_delegation_progress".to_owned(),
                name: "desktop_delegation_progress".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Publishes read-only subagent progress to the owning session."
                    .to_owned(),
            },
            parent_session,
            desktop,
        }
    }
}

#[async_trait]
impl HarnessPlugin for HostedDelegationProgress {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if let Ok(call_id) = DELEGATION_CALL_ID.try_with(Clone::clone) {
            if let Some((host, policy)) = &self.desktop
                && ctx.session_id == *ctx.session.session_id()
                && ctx.session_id != *self.parent_session.session_id()
            {
                host.children.observe(&call_id, &ctx.session, policy);
            }
            self.parent_session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ExecutorKind::Native,
                    EventPayload::ExternalAgentOutput {
                        executor_id: call_id,
                        stream: "subagent_progress".to_owned(),
                        content: model.step.saturating_add(1).to_string(),
                        is_final: false,
                    },
                ))
                .await?;
        }
        Ok(HookDecision::Continue)
    }
}

pub(crate) struct HostedTools {
    registry: Weak<RwLock<ToolRegistry>>,
    pub plan: Arc<PlanModePlugin>,
}

impl HostedTools {
    pub fn new(registry: &Arc<RwLock<ToolRegistry>>, plan: Arc<PlanModePlugin>) -> Self {
        Self {
            registry: Arc::downgrade(registry),
            plan,
        }
    }

    pub fn visible(&self, profile: &ProfileConfig, spec: &ToolSpec) -> bool {
        self.registry.upgrade().is_some_and(|registry| {
            let Ok(registry) = registry.read() else {
                return false;
            };
            let Some(registered) = registry.get_registered(&spec.name) else {
                return false;
            };
            let enabled = profile.plugins.effective_enabled();
            if spec.name != "audited_rg"
                && registered.owner_plugin.as_deref().is_some_and(|id| {
                    KNOWN_MODULE_IDS.contains(&id) && !enabled.iter().any(|s| s == id)
                })
            {
                return false;
            }
            if self.plan.is_active()
                && !spec.read_only
                && !matches!(
                    spec.name.as_str(),
                    "schedule"
                        | "todo"
                        | "update_plan"
                        | "live_view"
                        | "spawn_subagent"
                        | "steer_subagent"
                        | "manage_room_member_memory"
                )
            {
                return false;
            }
            if spec.name == "steer_subagent"
                && !profile
                    .plugins
                    .config
                    .m11_multi_agent_orchestrator
                    .leader_to_subagent_steering
            {
                return false;
            }
            if matches!(spec.name.as_str(), "ast_grep" | "ast_grep_wrapper")
                && !profile.plugins.config.m01_exact_search.enable_ast_grep
            {
                return false;
            }
            if matches!(spec.name.as_str(), "code_mode" | "code_mode_batch")
                && (!enabled.iter().any(|id| id == "m03_deferred_tools")
                    || !profile.plugins.config.m03_deferred_tools.enable_codemode)
            {
                return false;
            }
            if profile
                .plugins
                .disabled_tools
                .iter()
                .any(|disabled| disabled.trim() == spec.name)
            {
                return false;
            }
            if matches!(
                spec.name.as_str(),
                "web_search" | "web_fetch" | "browser_research"
            ) && !profile.plugins.config.web_research.enabled
            {
                return false;
            }
            if spec.name == "asset_write"
                && profile
                    .plugins
                    .config
                    .m16_asset_space
                    .as_ref()
                    .is_some_and(|cfg| !cfg.allow_agent_writes)
            {
                return false;
            }
            if matches!(
                spec.name.as_str(),
                "fact_record" | "fact_revise" | "fact_feedback"
            ) && !profile.plugins.config.m15_fact_cloud.allow_agent_writes
            {
                return false;
            }
            if matches!(
                spec.name.as_str(),
                "pyrit_auto_jailbreak"
                    | "pyrit_convert_prompt"
                    | "pyrit_score_response"
                    | "pyrit_get_transcript"
            ) && (!enabled.iter().any(|id| id == "m18_pyrit_redteam")
                || profile
                    .plugins
                    .config
                    .m18_pyrit_redteam
                    .as_ref()
                    .is_some_and(|cfg| !cfg.expose_tools))
            {
                return false;
            }
            if matches!(spec.name.as_str(), "bash_pty" | "mux_session") {
                if profile.sandbox.allow_shell == Some(false) {
                    return false;
                }
                if profile.sandbox.allow_shell == Some(true) && !self.plan.is_active() {
                    return true;
                }
            }
            if spec.name == "python_repl"
                && (!profile.sandbox.enable_python_repl
                    || profile.sandbox.allow_shell == Some(false))
            {
                return false;
            }
            if profile.sandbox.read_only_rootfs {
                if matches!(
                    spec.name.as_str(),
                    "web_search" | "web_fetch" | "browser_research"
                ) {
                    return profile.plugins.config.web_research.enabled;
                }
                return matches!(
                    spec.name.as_str(),
                    "read"
                        | "glob"
                        | "ls"
                        | "audited_rg"
                        | "ast_grep"
                        | "ast_grep_wrapper"
                        | "tool_search"
                        | "harness_status"
                        | "switch_scenario"
                        | "ask_user"
                        | "todo"
                        | "update_plan"
                        | "live_view"
                        | "bb_read"
                        | "bb_list"
                        | "bb_write"
                        | "bb_record_fact"
                        | "fact_search"
                        | "fact_get"
                        | "fact_graph"
                        | "asset_search"
                );
            }
            !matches!(
                spec.name.as_str(),
                "pump_frontier_wave" | "orchestrate_team"
            )
        })
    }

    pub fn scenario_mask(&self, profile: &ProfileConfig) -> Vec<String> {
        let specs = self
            .registry
            .upgrade()
            .and_then(|registry| registry.read().ok().map(|r| r.all_specs()))
            .unwrap_or_default();
        let role_mask =
            super::guards::effective_role_visible_tools(profile, &profile.scenario.default_role);
        specs
            .iter()
            .filter(|spec| {
                role_mask
                    .as_ref()
                    .map_or(!spec.deferred, |mask| mask.contains(&spec.name))
                    && self.visible(profile, spec)
            })
            .map(|spec| spec.name.clone())
            .collect()
    }

    fn allows(&self, profile: &ProfileConfig, call: &ToolCallSpec) -> bool {
        let spec = self.registry.upgrade().and_then(|registry| {
            registry
                .read()
                .ok()?
                .get_registered(&call.name)
                .map(|reg| reg.spec.clone())
        });
        spec.is_some_and(|spec| self.visible(profile, &spec))
            && (!self.plan.is_active()
                || call.name != "schedule"
                || matches!(
                    call.arguments.get("action").and_then(Value::as_str),
                    Some("list" | "history")
                ))
            && (call.name != "spawn_subagent"
                || if self.plan.is_active() {
                    is_local_read_only_delegation(&call.arguments)
                } else {
                    is_allowed_hosted_delegation(profile, &call.arguments)
                })
    }
}

fn is_local_read_only_delegation(arguments: &Value) -> bool {
    let native = arguments
        .get("executor")
        .is_none_or(|v| v.as_str() == Some("native"));
    let read_only = arguments
        .get("strategy")
        .is_none_or(|v| v.as_str() == Some("static_search"));
    native && read_only
}

fn is_allowed_hosted_delegation(profile: &ProfileConfig, arguments: &Value) -> bool {
    let executor = arguments
        .get("executor")
        .and_then(Value::as_str)
        .unwrap_or("native");
    if executor == "native" {
        if !profile.sandbox.read_only_rootfs {
            return true;
        }
        return arguments
            .get("strategy")
            .is_none_or(|v| v.as_str() == Some("static_search"));
    }
    if executor.starts_with("acp:") {
        return profile
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .allow_mixed_acp_native;
    }
    false
}

/// Runs before tool hooks, including hooks that handle a call without invoking `next`.
pub(crate) struct HostedToolGate {
    metadata: PluginMetadata,
    policy: Arc<RuntimePolicyPlugin>,
}

impl HostedToolGate {
    pub fn new(policy: Arc<RuntimePolicyPlugin>) -> Self {
        Self {
            metadata: PluginMetadata {
                id: "desktop_tool_gate".to_owned(),
                name: "desktop_tool_gate".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces live desktop tool eligibility before plugin dispatch."
                    .to_owned(),
            },
            policy,
        }
    }
}

#[async_trait]
impl HarnessPlugin for HostedToolGate {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let profile = self.policy.profile_snapshot();
        if self
            .policy
            .hosted_tools()
            .is_some_and(|tools| !tools.allows(&profile, &call))
        {
            return Ok(ToolOutput::err(format!(
                "Tool '{}' is unavailable in this session's active scenario or work mode.",
                call.name,
            )));
        }
        let result = if call.name == "spawn_subagent" {
            DELEGATION_CALL_ID
                .scope(call.call_id.to_string(), next.call(call))
                .await
        } else {
            next.call(call).await
        };
        match result {
            Err(CoreError::HookBlocked { reason, .. }) => Ok(ToolOutput::err(reason)),
            result => result,
        }
    }
}
