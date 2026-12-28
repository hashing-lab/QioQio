use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CacheHint, ChatMessage, CoreError, CoreResult, Durability,
    HarnessPlugin, HookDecision, LlmRequest, LlmResponse, ModelCallNext, ModelHookContext,
    PluginContext, PluginMetadata, SandboxKind, SessionId, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput,
};
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_profiles::ProfileConfig;
use serde_json::Value;

use super::guards::{
    ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS, effective_role_prompt, effective_role_visible_tools,
    extract_patch_target_paths, extract_raw_p_patch_targets,
    is_default_readonly_orchestrator_planner, policy_canonicalize_nearest,
    policy_normalize_rule_path, policy_path_within_writable,
};
use super::redactor::SecretRedactor;
use super::hosted_tools::HostedTools;

pub type ActivePluginContexts = Arc<RwLock<BTreeMap<(SessionId, String), PluginContext>>>;
pub type ActiveMasksMap = Arc<RwLock<BTreeMap<(SessionId, String), Option<BTreeSet<String>>>>>;

/// Runtime policy plugin mounted in `crates/cli` to bridge profile policies into `HarnessEngine`:
/// - Enforces per-role `visible_tools` restriction in `before_model`
/// - Records active `visible_tool_mask` and blocks direct calls to masked/unrevealed deferred tools in `wrap_tool_call`
/// - Tracks active `PluginContext` per `(session_id, agent_id)` for nested `PolicyGuardedCodeModeTool` dispatch
/// - Redacts secrets in `LlmResponse.reasoning_content` / `content` in `after_model` (never mutating tool call arguments)
/// - Injects `model`, `cache_hint`, `temperature`, `max_tokens`, and `timeout_ms` defaults in `wrap_model_call`
pub struct RuntimePolicyPlugin {
    meta: PluginMetadata,
    profile: RwLock<ProfileConfig>,
    active_masks: ActiveMasksMap,
    active_contexts: ActivePluginContexts,
    redactor: SecretRedactor,
    progressive_skills: RwLock<Option<Arc<ProgressiveSkillsPlugin>>>,
    hosted_tools: Option<HostedTools>,
}

impl RuntimePolicyPlugin {
    pub fn new(profile: ProfileConfig) -> Self {
        Self::with_context_tracking(
            profile,
            Arc::new(RwLock::new(BTreeMap::new())),
            Vec::new(),
        )
    }

    pub fn with_context_tracking(
        profile: ProfileConfig,
        active_contexts: ActivePluginContexts,
        secret_literals: Vec<String>,
    ) -> Self {
        let redactor = SecretRedactor::from_profile(&profile, secret_literals);
        Self::with_shared_redactor(profile, active_contexts, redactor)
    }

    pub fn with_shared_redactor(
        profile: ProfileConfig,
        active_contexts: ActivePluginContexts,
        redactor: SecretRedactor,
    ) -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_runtime_policy".to_owned(),
                name: "cli_runtime_policy".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces profile visible_tool_mask gating, deferred tool invocation blocking, and model defaults.".to_owned(),
            },
            profile: RwLock::new(profile),
            active_masks: Arc::new(RwLock::new(BTreeMap::new())),
            active_contexts,
            redactor,
            progressive_skills: RwLock::new(None),
            hosted_tools: None,
        }
    }

    pub(crate) fn with_hosted_tools(mut self, tools: HostedTools) -> Self {
        self.hosted_tools = Some(tools);
        self
    }

    pub(crate) fn hosted_tools(&self) -> Option<&HostedTools> {
        self.hosted_tools.as_ref()
    }

    pub fn bind_progressive_skills(&self, m02: Arc<ProgressiveSkillsPlugin>) {
        if let Ok(mut g) = self.progressive_skills.write() {
            *g = Some(m02);
        }
    }

    fn skill_unlocked_tools(&self, session_id: &SessionId) -> BTreeSet<String> {
        self.progressive_skills
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|m02| m02.active_unlocked_tools(session_id)))
            .unwrap_or_default()
    }

    pub fn active_masks(&self) -> ActiveMasksMap {
        Arc::clone(&self.active_masks)
    }

    pub fn sync_profile(&self, profile: ProfileConfig) {
        if let Ok(mut guard) = self.profile.write() {
            *guard = profile;
        }
    }

    pub fn profile_snapshot(&self) -> ProfileConfig {
        self.profile
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn record_context(&self, ctx: &PluginContext) {
        if let Ok(mut guard) = self.active_contexts.write() {
            guard.insert(
                (ctx.session_id.clone(), ctx.agent_id.as_str().to_owned()),
                ctx.clone(),
            );
        }
    }

    fn enforce_sandbox_write_policy(
        &self,
        profile: &ProfileConfig,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: &ToolCallSpec,
    ) -> CoreResult<()> {
        if !matches!(
            call.name.as_str(),
            "write" | "edit" | "apply_patch" | "bash_pty" | "mux_session"
        ) {
            return Ok(());
        }

        if matches!(call.name.as_str(), "bash_pty" | "mux_session") {
            match profile.sandbox.allow_shell {
                Some(false) => {
                    return Err(CoreError::SafetyViolation(format!(
                        "scenario policy disables '{}' shell execution",
                        call.name
                    )));
                }
                Some(true) => return Ok(()),
                None if call.name == "mux_session" => return Ok(()),
                None => {}
            }
        }

        let canon_ws = std::fs::canonicalize(&ctx.workspace_root)
            .unwrap_or_else(|_| policy_canonicalize_nearest(&ctx.workspace_root));
        let canon_wd = if !tool_ctx.work_dir.as_os_str().is_empty() && tool_ctx.work_dir.exists() {
            std::fs::canonicalize(&tool_ctx.work_dir).unwrap_or_else(|_| canon_ws.clone())
        } else {
            canon_ws.clone()
        };
        let is_worktree = tool_ctx
            .sandbox_handle
            .as_ref()
            .is_some_and(|h| h.kind == SandboxKind::GitWorktree)
            || (profile.sandbox.kind == SandboxKind::GitWorktree && canon_wd != canon_ws);
        let effective_root = if is_worktree || !canon_wd.starts_with(&canon_ws) {
            canon_wd.clone()
        } else {
            canon_ws.clone()
        };

        let is_target_write_approved = |raw_path: &str| -> bool {
            let p = Path::new(raw_path);
            let candidate = if p.is_absolute() {
                p.to_path_buf()
            } else {
                canon_wd.join(p)
            };
            let norm = policy_normalize_rule_path(&candidate, &effective_root);
            let canon = policy_canonicalize_nearest(&norm);
            qioqio_tools::approved_write_scope::is_write_approved(&ctx.session_id, &candidate)
                || qioqio_tools::approved_write_scope::is_write_approved(&ctx.session_id, &norm)
                || qioqio_tools::approved_write_scope::is_write_approved(&ctx.session_id, &canon)
        };

        // If the operator explicitly approved the exact write target(s) via HITL in M06/M10,
        // honor the one-shot grant here so confirmed writes are never silently re-blocked.
        match call.name.as_str() {
            "write" | "edit" => {
                if let Some(raw_path) = call
                    .arguments
                    .get("path")
                    .or_else(|| call.arguments.get("file_path"))
                    .and_then(Value::as_str)
                    && is_target_write_approved(raw_path)
                {
                    return Ok(());
                }
            }
            "apply_patch" => {
                if let Some(patch) = call.arguments.get("patch").and_then(Value::as_str) {
                    let strip_prefix = call
                        .arguments
                        .get("strip_prefix")
                        .and_then(Value::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .unwrap_or(1);
                    let mut targets = extract_patch_target_paths(patch, strip_prefix);
                    if strip_prefix > 0 {
                        for raw_target in extract_raw_p_patch_targets(patch, strip_prefix) {
                            if !targets.contains(&raw_target) {
                                targets.push(raw_target);
                            }
                        }
                    }
                    if !targets.is_empty() && targets.iter().all(|t| is_target_write_approved(t)) {
                        return Ok(());
                    }
                }
            }
            _ => {}
        }

        if profile.sandbox.writable_paths.is_empty() {
            return Err(CoreError::SafetyViolation(format!(
                "sandbox policy forbids '{}' because writable_paths is empty (read_only_rootfs={})",
                call.name, profile.sandbox.read_only_rootfs
            )));
        }

        let mut resolved_writable: Vec<PathBuf> = Vec::new();
        let mut covers_workspace = false;
        for raw_wp in &profile.sandbox.writable_paths {
            if raw_wp == "." {
                covers_workspace = true;
                if is_worktree {
                    resolved_writable.push(canon_wd.clone());
                } else {
                    resolved_writable.push(canon_ws.clone());
                    if canon_wd != canon_ws {
                        resolved_writable.push(canon_wd.clone());
                    }
                }
            } else {
                let wp_path = Path::new(raw_wp);
                if wp_path.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(wp_path, &canon_ws);
                    if is_worktree {
                        if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_workspace = true;
                            }
                            resolved_writable.push(remapped);
                        } else {
                            if norm_abs == canon_wd {
                                covers_workspace = true;
                            }
                            resolved_writable.push(norm_abs);
                        }
                    } else {
                        if norm_abs == canon_ws || norm_abs == canon_wd {
                            covers_workspace = true;
                        }
                        resolved_writable.push(norm_abs);
                    }
                } else if is_worktree {
                    let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                    if norm_wd_wp == canon_wd {
                        covers_workspace = true;
                    }
                    resolved_writable.push(norm_wd_wp);
                } else {
                    let norm_ws_wp = policy_normalize_rule_path(wp_path, &canon_ws);
                    if norm_ws_wp == canon_ws {
                        covers_workspace = true;
                    }
                    resolved_writable.push(norm_ws_wp);
                    if canon_wd != canon_ws {
                        let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                        if norm_wd_wp == canon_wd {
                            covers_workspace = true;
                        }
                        resolved_writable.push(norm_wd_wp);
                    }
                }
            }
        }

        if covers_workspace {
            return Ok(());
        }

        if call.name == "bash_pty" {
            return Err(CoreError::SafetyViolation(format!(
                "sandbox policy forbids 'bash_pty' in {:?} mode (read_only_rootfs={}) without full workspace in writable_paths",
                profile.sandbox.kind, profile.sandbox.read_only_rootfs
            )));
        }

        match call.name.as_str() {
            "write" | "edit" => {
                if let Some(raw_path) = call.arguments.get("path").and_then(Value::as_str)
                    && !policy_path_within_writable(
                        raw_path,
                        &effective_root,
                        &canon_wd,
                        &resolved_writable,
                    )
                {
                    return Err(CoreError::SafetyViolation(format!(
                        "sandbox policy forbids '{}' target '{}' outside writable_paths",
                        call.name, raw_path
                    )));
                }
            }
            "apply_patch" => {
                if let Some(patch) = call.arguments.get("patch").and_then(Value::as_str) {
                    let strip_prefix = call
                        .arguments
                        .get("strip_prefix")
                        .and_then(Value::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .unwrap_or(1);
                    let mut targets = extract_patch_target_paths(patch, strip_prefix);
                    if strip_prefix > 0 {
                        for raw_target in extract_raw_p_patch_targets(patch, strip_prefix) {
                            if !targets.contains(&raw_target) {
                                targets.push(raw_target);
                            }
                        }
                    }
                    for target in targets {
                        if !policy_path_within_writable(
                            &target,
                            &effective_root,
                            &canon_wd,
                            &resolved_writable,
                        ) {
                            return Err(CoreError::SafetyViolation(format!(
                                "sandbox policy forbids 'apply_patch' target '{}' outside writable_paths",
                                target
                            )));
                        }
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }
}

#[async_trait]
impl HarnessPlugin for RuntimePolicyPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.record_context(ctx);
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.record_context(ctx);
        let profile = self.profile_snapshot();
        if let Some(role_prompt) = effective_role_prompt(&profile, model_ctx.role) {
            model_ctx.messages.insert(
                0,
                ChatMessage::system(format!(
                    "[Role Instructions ({})]\n{}",
                    model_ctx.role, role_prompt
                )),
            );
        }
        if let Some(mut role_set) = effective_role_visible_tools(&profile, model_ctx.role) {
            role_set.extend(self.skill_unlocked_tools(&ctx.session_id));
            match model_ctx.visible_tool_mask {
                Some(existing) => {
                    existing.retain(|name| role_set.contains(name));
                }
                None => {
                    *model_ctx.visible_tool_mask = Some(role_set);
                }
            }
        } else if is_default_readonly_orchestrator_planner(&profile, model_ctx.role) {
            match model_ctx.visible_tool_mask {
                Some(existing) => {
                    existing.retain(|name| {
                        !ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS.contains(&name.as_str())
                    });
                }
                None => {
                    let allowed: BTreeSet<String> = model_ctx
                        .tools
                        .iter()
                        .map(|t| t.name.clone())
                        .filter(|name| {
                            !ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS.contains(&name.as_str())
                        })
                        .collect();
                    *model_ctx.visible_tool_mask = Some(allowed);
                }
            }
        }

        if let Some(tools) = &self.hosted_tools {
            let current = model_ctx.visible_tool_mask.take();
            let allowed: BTreeSet<String> =
                model_ctx.tools.iter()
                    .filter(|spec| current.as_ref().map_or(!spec.deferred, |mask| mask.contains(&spec.name)))
                    .filter(|spec| tools.visible(&profile, spec))
                    .map(|spec| spec.name.clone())
                    .collect();
            if allowed.contains("mux_session")
                && !model_ctx
                    .static_system_prefix
                    .contains(qioqio_tools::INTERACTIVE_TERMINAL_RULE)
                && !model_ctx
                    .messages
                    .iter()
                    .any(|m| m.content.contains(qioqio_tools::INTERACTIVE_TERMINAL_RULE))
            {
                model_ctx.messages.push(ChatMessage::plugin_context(
                    "cli_runtime_policy",
                    qioqio_tools::INTERACTIVE_TERMINAL_RULE,
                ));
            }
            *model_ctx.visible_tool_mask = Some(allowed);
        }
        let snapshot = model_ctx.visible_tool_mask.clone();
        if let Ok(mut guard) = self.active_masks.write() {
            guard.insert(
                (ctx.session_id.clone(), ctx.agent_id.as_str().to_owned()),
                snapshot,
            );
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        ctx: &PluginContext,
        mut req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        let profile = self.profile_snapshot();
        let role_opt = ctx
            .metadata
            .get("role")
            .and_then(Value::as_str)
            .and_then(|r| profile.roles.get(r));

        if let Some(binding) = role_opt {
            if let Some(m) = &binding.model
                && !m.trim().is_empty()
                && req.model == profile.model.default_model
            {
                req.model = m.clone();
            }
            if req.temperature.is_none() {
                req.temperature = binding.temperature;
            }
            if req.max_tokens.is_none() {
                req.max_tokens = binding.max_tokens;
            }
            if let Some(effort) = binding.reasoning_effort {
                // Explicit per-role reasoning_effort (e.g., cyber-commander `[roles.planner] = "low"`)
                // takes precedence over generic M09 stage-sandwich defaults.
                req.reasoning_effort = Some(effort);
            }
        }

        if req.reasoning_effort.is_none() {
            req.reasoning_effort = profile.model.reasoning_effort;
        }
        if req.temperature.is_none() {
            req.temperature = profile.model.temperature;
        }
        if req.max_tokens.is_none() {
            req.max_tokens = profile.model.max_tokens;
        }
        if req.timeout_ms.is_none() {
            req.timeout_ms = profile.model.timeout_ms;
        }
        if req.cache_hint.is_none() && profile.model.cache_mode != qioqio_core::CacheMode::Off {
            req.cache_hint = Some(CacheHint {
                mode: profile.model.cache_mode,
                cache_key: None,
            });
        }

        next.call(req).await
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        // Never redact outbound `resp.tool_calls[*].arguments` before tool execution;
        // doing so breaks shell quoting and legitimate auth headers/form fields.
        if self.redactor.is_enabled() {
            resp.content = self.redactor.redact_str(&resp.content);
            if let Some(rc) = resp.reasoning_content.as_mut() {
                *rc = self.redactor.redact_str(rc);
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.record_context(ctx);
        let profile = self.profile_snapshot();
        let role_name = ctx
            .metadata
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(&profile.scenario.default_role);
        let explicit_visible = effective_role_visible_tools(&profile, role_name);
        if let Some(mut role_visible) = explicit_visible {
            role_visible.extend(self.skill_unlocked_tools(&ctx.session_id));
            if !role_visible.contains(&call.name) {
                return Ok(ToolOutput::err(format!(
                    "tool '{}' is blocked by role '{role_name}' visible_tools policy",
                    call.name
                )));
            }
        } else if is_default_readonly_orchestrator_planner(&profile, role_name)
            && ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS.contains(&call.name.as_str())
        {
            return Ok(ToolOutput::err(format!(
                "tool '{}' is blocked for read-only planner in orchestrator_worker topology",
                call.name
            )));
        }

        let active_mask = self
            .active_masks
            .read()
            .ok()
            .and_then(|g| {
                let key = (ctx.session_id.clone(), ctx.agent_id.as_str().to_owned());
                g.get(&key).cloned()
            })
            .flatten();

        if let Some(mask) = active_mask
            && !mask.contains(&call.name)
        {
            return Ok(ToolOutput::err(format!(
                "tool '{}' is blocked because it is not unlocked/visible in current visible_tool_mask",
                call.name
            )));
        }

        self.enforce_sandbox_write_policy(&profile, ctx, tool_ctx, &call)?;

        next.call(call).await
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let key = (ctx.session_id.clone(), ctx.agent_id.as_str().to_owned());
        if let Ok(mut guard) = self.active_masks.write() {
            guard.remove(&key);
        }
        if let Ok(mut guard) = self.active_contexts.write() {
            guard.remove(&key);
        }
        Ok(())
    }
}
