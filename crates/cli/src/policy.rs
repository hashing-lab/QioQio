use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, poll_fn};
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock, Weak};
use std::task::Poll;
use std::time::Instant;

use async_trait::async_trait;
use globset::{Glob, GlobSet, GlobSetBuilder};
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, BlackboardStore, BudgetLimits, BudgetUsage, CacheHint,
    ChatMessage, ConflictReport, CoreError, CoreResult, Durability, EventEnvelope, EventId,
    EventLog, EventPayload, ExecutorKind, FollowUpTask, HarnessPlugin, HookDecision, HookStage,
    LlmRequest, LlmResponse, MergeOutcome, ModelCallNext, ModelHookContext, PluginContext,
    PluginManager, PluginMetadata, ReasoningEffort, SandboxHandle, SandboxKind, SessionId,
    SessionState, SessionStatus, SteeringMessage, StopContext, TokenUsage, Tool, ToolCallId,
    ToolCallNext, ToolCallSpec, ToolContext, ToolDispatcher, ToolOutput, ToolRegistry, ToolResult,
    ToolRunner, ToolSpec, WorktreeMergeQueue, canonicalize_json_value,
};
use qioqio_plugins::m08_clean_critic::{CitationVerifier, CleanCriticPlugin};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
};
use qioqio_profiles::{ProfileConfig, ReasoningSandwichConfig, TopologyKind};
use qioqio_tools::CodeModeConfig;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::mock_script::ScriptedMockLlm;
use crate::progress::ProgressReporter;

/// Wraps any `Tool` to mark its `ToolSpec::deferred` flag as `true` while preserving execution behavior.
pub struct DeferredToolWrapper {
    inner: Arc<dyn Tool>,
}

impl DeferredToolWrapper {
    pub fn new(inner: Arc<dyn Tool>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl Tool for DeferredToolWrapper {
    fn spec(&self) -> ToolSpec {
        self.inner.spec().with_deferred(true)
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        self.inner.execute(args, ctx).await
    }
}

/// Interactive stdin HITL approver for `ask_user` and `request_approval` (fail-closed on EOF).
pub struct StdinHitlApprover;

#[async_trait]
impl HitlApprover for StdinHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        let prompt_line = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim().to_owned()),
            }
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("stdin approval task failed: {e}")))?;

        match prompt_line {
            Some(ans) if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes" | "approve") => {
                Ok(ApprovalResponse {
                    approved: true,
                    note: Some(ans),
                })
            }
            Some(ans) => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!("denied by operator response '{ans}' for '{}'", req.tool_name)),
            }),
            None => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: EOF waiting for approval of '{}'",
                    req.tool_name
                )),
            }),
        }
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        let line_opt = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_owned()),
            }
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("stdin ask_user task failed: {e}")))?;

        match line_opt {
            Some(ans) if !ans.trim().is_empty() => Ok(AskUserResponse {
                answered: true,
                answer: ans,
            }),
            _ => {
                if let Some(default_opt) = req.default_option {
                    Ok(AskUserResponse {
                        answered: true,
                        answer: default_opt,
                    })
                } else {
                    Ok(AskUserResponse {
                        answered: false,
                        answer: "fail-closed: no user response provided on stdin".to_owned(),
                    })
                }
            }
        }
    }
}

/// Shared secret redactor matching `.env` secret literals and common credential patterns.
#[derive(Clone)]
pub struct SecretRedactor {
    enabled: bool,
    secret_regexes: Vec<Regex>,
    secret_literals: Vec<String>,
}

impl SecretRedactor {
    pub fn from_profile(profile: &ProfileConfig, mut secret_literals: Vec<String>) -> Self {
        let m10_enabled = profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m10_safety_guard");
        let enabled =
            m10_enabled && profile.plugins.config.m10_safety_guard.redact_secrets_in_output;
        secret_literals.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secret_literals.dedup();
        let secret_regexes = [
            r"sk-[A-Za-z0-9_-]{16,}",
            r"sk-ant-[A-Za-z0-9_-]{16,}",
            r"ghp_[A-Za-z0-9]{20,}",
            r"AKIA[0-9A-Z]{16}",
            r"AIza[0-9A-Za-z_-]{30,}",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            r"(?i)(?:Authorization:\s*Bearer\s+|api_key=|password=|secret=)\S+",
        ]
        .into_iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect();
        Self {
            enabled,
            secret_regexes,
            secret_literals,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn redact_str(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_owned();
        }
        let mut out = raw.to_owned();
        for lit in &self.secret_literals {
            if !lit.is_empty() && out.contains(lit) {
                out = out.replace(lit, "[REDACTED]");
            }
        }
        for re in &self.secret_regexes {
            out = re.replace_all(&out, "[REDACTED]").into_owned();
        }
        out
    }

    pub fn redact_value(&self, val: Value) -> Value {
        if !self.enabled {
            return val;
        }
        match val {
            Value::String(s) => Value::String(self.redact_str(&s)),
            Value::Array(arr) => {
                Value::Array(arr.into_iter().map(|v| self.redact_value(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, self.redact_value(v)))
                    .collect(),
            ),
            other => other,
        }
    }
}

/// Wraps `DefaultSessionState` (or any `SessionState`) to populate `EventPayload::ModelRequest::reasoning_effort`
/// according to Reasoning Sandwich / profile role / model configuration and redact secrets in persisted events
/// when `m10_safety_guard.redact_secrets_in_output` is active.
pub struct EventEnrichingSession {
    inner: Arc<dyn SessionState>,
    sandwich: ReasoningSandwichConfig,
    role_efforts: BTreeMap<String, ReasoningEffort>,
    default_effort: Option<ReasoningEffort>,
    current_role: RwLock<String>,
    redactor: SecretRedactor,
    progress: Option<Arc<ProgressReporter>>,
    event_observer: Option<mpsc::UnboundedSender<EventEnvelope>>,
}

impl EventEnrichingSession {
    pub fn new(
        inner: Arc<dyn SessionState>,
        profile: &ProfileConfig,
        initial_role: &str,
        secret_literals: Vec<String>,
    ) -> Self {
        let mut role_efforts = BTreeMap::new();
        for (role, binding) in &profile.roles {
            if let Some(effort) = binding.reasoning_effort {
                role_efforts.insert(role.to_ascii_lowercase(), effort);
            }
        }
        let redactor = SecretRedactor::from_profile(profile, secret_literals);
        Self {
            inner,
            sandwich: profile.model.reasoning_sandwich,
            role_efforts,
            default_effort: profile.model.reasoning_effort,
            current_role: RwLock::new(initial_role.to_owned()),
            redactor,
            progress: None,
            event_observer: None,
        }
    }

    pub fn with_progress(mut self, reporter: Arc<ProgressReporter>) -> Self {
        self.progress = Some(reporter);
        self
    }

    pub fn with_event_observer(mut self, tx: mpsc::UnboundedSender<EventEnvelope>) -> Self {
        self.event_observer = Some(tx);
        self
    }

    pub fn set_current_role(&self, role: &str) {
        if let Ok(mut guard) = self.current_role.write() {
            *guard = role.to_owned();
        }
    }

    async fn resolve_effort(&self, visible_tools: &[String], message_count: usize) -> ReasoningEffort {
        let role = self
            .current_role
            .read()
            .map(|g| g.to_ascii_lowercase())
            .unwrap_or_else(|_| "worker".to_owned());

        if self.sandwich.enabled {
            if matches!(role.as_str(), "planner" | "architect" | "plan" | "strategist") {
                return self.sandwich.planning;
            }
            if matches!(role.as_str(), "reviewer" | "critic" | "verifier" | "auditor" | "verify") {
                return self.sandwich.verification;
            }
            if matches!(role.as_str(), "worker" | "coder" | "executor" | "execute") {
                return self.sandwich.execution;
            }
            let steps = self.inner.budget_usage().await.steps;
            if steps == 0 && message_count <= 2 {
                return self.sandwich.planning;
            }
            let _ = visible_tools;
            return self.sandwich.execution;
        }

        self.role_efforts
            .get(&role)
            .copied()
            .or(self.default_effort)
            .unwrap_or(ReasoningEffort::Medium)
    }
}

#[async_trait]
impl SessionState for EventEnrichingSession {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn append_event(&self, mut event: EventEnvelope) -> CoreResult<EventId> {
        if let EventPayload::ModelRequest {
            visible_tools,
            message_count,
            reasoning_effort,
            ..
        } = &mut event.payload
            && reasoning_effort.is_none()
        {
            let resolved = self.resolve_effort(visible_tools, *message_count).await;
            *reasoning_effort = Some(resolved);
        }
        if self.redactor.is_enabled() {
            match &mut event.payload {
                EventPayload::ModelResponse {
                    content,
                    tool_calls,
                    ..
                } => {
                    *content = self.redactor.redact_str(content);
                    for tc in tool_calls {
                        let args = std::mem::take(&mut tc.arguments);
                        tc.arguments = self.redactor.redact_value(args);
                    }
                }
                EventPayload::ToolCall { arguments, .. } => {
                    let args = std::mem::take(arguments);
                    *arguments = self.redactor.redact_value(args);
                }
                EventPayload::ToolResult { output, .. } => {
                    output.content = self.redactor.redact_str(&output.content);
                    for val in output.metadata.values_mut() {
                        let taken = std::mem::take(val);
                        *val = self.redactor.redact_value(taken);
                    }
                }
                EventPayload::ExternalAgentOutput { content, .. } => {
                    *content = self.redactor.redact_str(content);
                }
                EventPayload::HookDecision { reason, .. } => {
                    if let Some(r) = reason.as_mut() {
                        *r = self.redactor.redact_str(r);
                    }
                }
                EventPayload::VerificationResult {
                    summary,
                    diagnostics,
                    ..
                } => {
                    *summary = self.redactor.redact_str(summary);
                    for d in diagnostics {
                        *d = self.redactor.redact_str(d);
                    }
                }
                EventPayload::CompactionCheckpoint {
                    summary,
                    kept_messages,
                    ..
                } => {
                    *summary = self.redactor.redact_str(summary);
                    for msg in kept_messages {
                        msg.content = self.redactor.redact_str(&msg.content);
                        if let Some(rc) = msg.reasoning_content.as_mut() {
                            *rc = self.redactor.redact_str(rc);
                        }
                        for tc in &mut msg.tool_calls {
                            let args = std::mem::take(&mut tc.arguments);
                            tc.arguments = self.redactor.redact_value(args);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(reporter) = &self.progress {
            reporter.on_event(&event);
        }
        let fallback = self.event_observer.as_ref().map(|_| event.clone());
        let event_id = self.inner.append_event(event).await?;
        if let Some(tx) = &self.event_observer {
            let observed = match self.inner.event_log().get(&event_id).await {
                Ok(Some(persisted)) => persisted,
                _ => fallback.expect("fallback cloned when observer is present"),
            };
            let _ = tx.send(observed);
        }
        Ok(event_id)
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        self.inner.rollback_to(event_id).await
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.push_steering(msg).await
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        self.inner.drain_steering().await
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.budget_limits().await
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.set_budget_limits(limits).await
    }

    async fn budget_usage(&self) -> BudgetUsage {
        self.inner.budget_usage().await
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        self.inner.record_usage(usage).await
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        self.inner.increment_step().await
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.pinned_constraints().await
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        self.inner.pin_constraint(rule).await
    }
}

pub const DEFAULT_ORCHESTRATOR_PLANNER_PROMPT: &str = "You are the Planner in orchestrator_worker mode. Perform read-only reconnaissance only; do NOT edit files or duplicate Worker implementation work. Produce a concise, actionable, step-by-step plan (files, symbols, verification steps) that will be written to blackboard key 'planner/plan' for the downstream Worker.";

pub const ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS: &[&str] = &[
    "write",
    "hashline_edit",
    "apply_patch",
    "bash_pty",
    "code_mode",
    "bb_delete",
];

/// Returns `true` when `role == "planner"` in `orchestrator_worker` topology without an explicit
/// `roles.planner.visible_tools` override, so write/execution tools are restricted to read-only reconnaissance.
pub fn is_default_readonly_orchestrator_planner(profile: &ProfileConfig, role: &str) -> bool {
    profile.scenario.topology == TopologyKind::OrchestratorWorker
        && role == "planner"
        && profile
            .roles
            .get("planner")
            .is_none_or(|b| b.visible_tools.is_none())
}

/// Returns the effective role instruction prompt for `role`, falling back to the default
/// read-only `planner` prompt in `orchestrator_worker` topology when unset.
pub fn effective_role_prompt<'a>(profile: &'a ProfileConfig, role: &str) -> Option<&'a str> {
    if let Some(trimmed) = profile
        .roles
        .get(role)
        .and_then(|b| b.role_prompt.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(trimmed);
    }
    if profile.scenario.topology == TopologyKind::OrchestratorWorker && role == "planner" {
        return Some(DEFAULT_ORCHESTRATOR_PLANNER_PROMPT);
    }
    None
}

pub type ActivePluginContexts = Arc<RwLock<BTreeMap<(SessionId, String), PluginContext>>>;
type ActiveMasksMap = RwLock<BTreeMap<(SessionId, String), Option<BTreeSet<String>>>>;

/// Runtime policy plugin mounted in `crates/cli` to bridge profile policies into `HarnessEngine`:
/// - Enforces per-role `visible_tools` restriction in `before_model`
/// - Records active `visible_tool_mask` and blocks direct calls to masked/unrevealed deferred tools in `wrap_tool_call`
/// - Tracks active `PluginContext` per `(session_id, agent_id)` for nested `PolicyGuardedCodeModeTool` dispatch
/// - Redacts secrets in `LlmResponse.reasoning_content` / `content` / `tool_calls` in `after_model`
/// - Injects `model`, `cache_hint`, `temperature`, `max_tokens`, and `timeout_ms` defaults in `wrap_model_call`
pub struct RuntimePolicyPlugin {
    meta: PluginMetadata,
    profile: ProfileConfig,
    active_masks: ActiveMasksMap,
    active_contexts: ActivePluginContexts,
    redactor: SecretRedactor,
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
        Self {
            meta: PluginMetadata {
                id: "cli_runtime_policy".to_owned(),
                name: "cli_runtime_policy".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces profile visible_tool_mask gating, deferred tool invocation blocking, and model defaults.".to_owned(),
            },
            profile,
            active_masks: RwLock::new(BTreeMap::new()),
            active_contexts,
            redactor,
        }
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
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: &ToolCallSpec,
    ) -> CoreResult<()> {
        if !matches!(
            call.name.as_str(),
            "write" | "hashline_edit" | "apply_patch" | "bash_pty"
        ) {
            return Ok(());
        }

        if self.profile.sandbox.writable_paths.is_empty() {
            return Err(CoreError::SafetyViolation(format!(
                "sandbox policy forbids '{}' because writable_paths is empty (read_only_rootfs={})",
                call.name, self.profile.sandbox.read_only_rootfs
            )));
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
            || (self.profile.sandbox.kind == SandboxKind::GitWorktree && canon_wd != canon_ws);
        let effective_root = if is_worktree || !canon_wd.starts_with(&canon_ws) {
            canon_wd.clone()
        } else {
            canon_ws.clone()
        };

        let mut resolved_writable: Vec<PathBuf> = Vec::new();
        let mut covers_workspace = false;
        for raw_wp in &self.profile.sandbox.writable_paths {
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
                self.profile.sandbox.kind, self.profile.sandbox.read_only_rootfs
            )));
        }

        match call.name.as_str() {
            "write" | "hashline_edit" => {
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

pub(crate) fn policy_canonicalize_nearest(path: &Path) -> PathBuf {
    if path.exists()
        && let Ok(canon) = std::fs::canonicalize(path)
    {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    let mut base = if cur.exists() {
        std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf())
    } else {
        cur.to_path_buf()
    };
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    base
}

pub(crate) fn policy_normalize_rule_path(rule: &Path, base: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        base.join(rule)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => lexical.push(p.as_os_str()),
            Component::RootDir => lexical.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(s) => lexical.push(s),
        }
    }
    policy_canonicalize_nearest(&lexical)
}

fn percent_decode_uri_path(raw: &str) -> std::result::Result<String, String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("truncated percent escape in file URI".to_owned());
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or_else(|| "invalid hex escape in file URI".to_owned())?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or_else(|| "invalid hex escape in file URI".to_owned())?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return Err("NUL byte in file URI".to_owned());
            }
            decoded.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err("raw NUL byte in file URI".to_owned());
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(decoded).map_err(|_| "invalid UTF-8 in file URI".to_owned())?;
    if s.is_empty() || !s.starts_with('/') {
        return Err("file URI must decode to a non-empty absolute path".to_owned());
    }
    Ok(s)
}

pub(crate) fn parse_policy_uri_or_path(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("empty or NUL path".to_owned());
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        let rest = &trimmed[7..];
        let Some(slash_idx) = rest.find('/') else {
            return Err("file:// URI missing path component".to_owned());
        };
        let authority = &rest[..slash_idx];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Err(format!("non-local file:// URI host '{authority}' rejected fail-closed"));
        }
        let path_and_more = &rest[slash_idx..];
        let before_qf = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        return percent_decode_uri_path(before_qf);
    }
    if trimmed.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")) {
        let path_and_more = &trimmed[5..];
        let before_qf = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        return percent_decode_uri_path(before_qf);
    }
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
        return Err("malformed opaque file URI rejected fail-closed".to_owned());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn policy_path_within_writable(
    raw_path: &str,
    effective_root: &Path,
    canon_wd: &Path,
    resolved_writable: &[PathBuf],
) -> bool {
    let Ok(parsed_path) = parse_policy_uri_or_path(raw_path) else {
        return false;
    };
    if parsed_path.contains("://") {
        return false;
    }
    let raw = Path::new(&parsed_path);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canon_wd.join(raw)
    };
    let mut cur = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if std::fs::symlink_metadata(&cur).is_ok() {
                    let Ok(canon) = std::fs::canonicalize(&cur) else {
                        return false;
                    };
                    cur = canon;
                }
                if !cur.pop() {
                    return false;
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    let Ok(canon) = std::fs::canonicalize(&cur) else {
                        return false;
                    };
                    cur = canon;
                }
            }
        }
    }
    let resolved = policy_canonicalize_nearest(&cur);
    resolved.starts_with(effective_root) && resolved_writable.iter().any(|wp| resolved.starts_with(wp))
}

fn clean_policy_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    if unquoted.is_empty() {
        return None;
    }
    if strip_prefix == 0 {
        return Some(unquoted.to_owned());
    }
    if strip_prefix == 1 {
        if let Some(rest) = unquoted
            .strip_prefix("a/")
            .or_else(|| unquoted.strip_prefix("b/"))
            && !rest.is_empty()
        {
            return Some(rest.to_owned());
        }
        return Some(unquoted.to_owned());
    }
    if unquoted.starts_with('/') || unquoted.starts_with("..") {
        return Some(unquoted.to_owned());
    }
    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
        Some(parts.join("/"))
    } else {
        Some(unquoted.to_owned())
    }
}

fn clean_raw_p_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if strip_prefix > 0 && parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
    } else if strip_prefix >= parts.len() {
        parts.clear();
    }
    if parts.is_empty() {
        (!unquoted.is_empty()).then(|| unquoted.to_owned())
    } else {
        Some(parts.join("/"))
    }
}

fn extract_raw_p_patch_targets(patch: &str, strip_prefix: usize) -> Vec<String> {
    let mut targets = Vec::new();
    for line in patch.lines() {
        if let Some(raw) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
            && let Some(cleaned) = clean_raw_p_diff_header_path(raw, strip_prefix)
            && !targets.contains(&cleaned)
        {
            targets.push(cleaned);
        }
    }
    targets
}

pub(crate) fn extract_patch_target_paths(patch: &str, strip_prefix: usize) -> Vec<String> {
    let mut targets = Vec::new();
    for line in patch.lines() {
        let trimmed_start = line.trim_start();
        if let Some(raw) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
        {
            if let Some(cleaned) = clean_policy_diff_header_path(raw, strip_prefix)
                && !targets.contains(&cleaned)
            {
                targets.push(cleaned);
            }
        } else if let Some(rest) = trimmed_start
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed_start.strip_prefix("*** Add File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Delete File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Move to: "))
            && let Some(cleaned) = clean_policy_diff_header_path(rest, 0)
            && !targets.contains(&cleaned)
        {
            targets.push(cleaned);
        }
    }
    targets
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
        if let Some(role_prompt) = effective_role_prompt(&self.profile, model_ctx.role) {
            model_ctx.messages.insert(
                0,
                ChatMessage::system(format!(
                    "[Role Instructions ({})]\n{}",
                    model_ctx.role, role_prompt
                )),
            );
        }
        if let Some(binding) = self.profile.roles.get(model_ctx.role)
            && let Some(role_visible) = &binding.visible_tools
        {
            let role_set: BTreeSet<String> = role_visible.iter().cloned().collect();
            match model_ctx.visible_tool_mask {
                Some(existing) => {
                    existing.retain(|name| role_set.contains(name));
                }
                None => {
                    *model_ctx.visible_tool_mask = Some(role_set);
                }
            }
        } else if is_default_readonly_orchestrator_planner(&self.profile, model_ctx.role) {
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
        let role_opt = ctx
            .metadata
            .get("role")
            .and_then(Value::as_str)
            .and_then(|r| self.profile.roles.get(r));

        if let Some(binding) = role_opt {
            if let Some(m) = &binding.model
                && !m.trim().is_empty()
                && req.model == self.profile.model.default_model
            {
                req.model = m.clone();
            }
            if req.temperature.is_none() {
                req.temperature = binding.temperature;
            }
            if req.max_tokens.is_none() {
                req.max_tokens = binding.max_tokens;
            }
            if req.reasoning_effort.is_none() {
                req.reasoning_effort = binding.reasoning_effort;
            }
        }

        if req.temperature.is_none() {
            req.temperature = self.profile.model.temperature;
        }
        if req.max_tokens.is_none() {
            req.max_tokens = self.profile.model.max_tokens;
        }
        if req.timeout_ms.is_none() {
            req.timeout_ms = self.profile.model.timeout_ms;
        }
        if req.cache_hint.is_none() && self.profile.model.cache_mode != qioqio_core::CacheMode::Off {
            req.cache_hint = Some(CacheHint {
                mode: self.profile.model.cache_mode,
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
        if self.redactor.is_enabled() {
            resp.content = self.redactor.redact_str(&resp.content);
            if let Some(rc) = resp.reasoning_content.as_mut() {
                *rc = self.redactor.redact_str(rc);
            }
            for tc in &mut resp.tool_calls {
                let args = std::mem::take(&mut tc.arguments);
                tc.arguments = self.redactor.redact_value(args);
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
        let role_name = ctx
            .metadata
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(&self.profile.scenario.default_role);
        let explicit_visible = self
            .profile
            .roles
            .get(role_name)
            .and_then(|binding| binding.visible_tools.as_ref());
        if let Some(role_visible) = explicit_visible {
            if !role_visible.iter().any(|n| n == &call.name) {
                return Ok(ToolOutput::err(format!(
                    "tool '{}' is blocked by role '{role_name}' visible_tools policy",
                    call.name
                )));
            }
        } else if is_default_readonly_orchestrator_planner(&self.profile, role_name)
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

        self.enforce_sandbox_write_policy(ctx, tool_ctx, &call)?;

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

tokio::task_local! {
    static POLICY_CODEMODE_DEPTH: usize;
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum CodeModeOnStepError {
    #[default]
    Abort,
    Continue,
}

#[derive(Clone, Debug, Deserialize)]
struct CodeModeStepInput {
    #[serde(default)]
    id: Option<String>,
    tool: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    on_error: CodeModeOnStepError,
}

#[derive(Debug, Deserialize)]
struct PolicyCodeModeArgs {
    #[serde(default)]
    steps: Option<Vec<CodeModeStepInput>>,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
struct PolicyStepResultRecord {
    id: String,
    tool: String,
    is_error: bool,
    duration_ms: u64,
    content: String,
}

struct PreparedPolicyStep {
    id: String,
    tool_name: String,
    is_concurrency_safe: bool,
    args: Value,
    on_error: CodeModeOnStepError,
    has_dependency: bool,
}

enum StepDispatchOutcome {
    Completed(PolicyStepResultRecord),
    PolicyBlocked(PolicyStepResultRecord),
    Fatal(CoreError),
}

fn parse_codemode_script(script: &str) -> CoreResult<Vec<CodeModeStepInput>> {
    let mut steps = Vec::new();
    for (idx, raw_line) in script.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('{') {
            let step: CodeModeStepInput = serde_json::from_str(line).map_err(|e| {
                CoreError::tool(
                    "code_mode",
                    format!("invalid JSON step on line {}: {e}", idx + 1),
                )
            })?;
            steps.push(step);
            continue;
        }
        let (tool_name, rest) = match line.split_once(char::is_whitespace) {
            Some((t, r)) => (t.trim(), r.trim()),
            None => (line, ""),
        };
        if tool_name.is_empty() {
            continue;
        }
        let args = if rest.is_empty() {
            json!({})
        } else {
            serde_json::from_str(rest).map_err(|e| {
                CoreError::tool(
                    "code_mode",
                    format!(
                        "invalid JSON args on script line {} for tool '{tool_name}': {e}",
                        idx + 1
                    ),
                )
            })?
        };
        steps.push(CodeModeStepInput {
            id: None,
            tool: tool_name.to_owned(),
            args,
            on_error: CodeModeOnStepError::Abort,
        });
    }
    Ok(steps)
}

fn cm_is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn cm_string_has_dependency(raw: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find('$') {
        let pos = cursor + rel;
        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if after_prev.starts_with('.') || !after_prev.chars().next().is_some_and(cm_is_ident_char)
            {
                return true;
            }
        } else if rem.starts_with("$steps.") {
            return true;
        }
        cursor = pos + 1;
    }
    false
}

fn cm_value_has_dependency(val: &Value) -> bool {
    match val {
        Value::String(s) => cm_string_has_dependency(s),
        Value::Array(arr) => arr.iter().any(cm_value_has_dependency),
        Value::Object(map) => map.values().any(cm_value_has_dependency),
        _ => false,
    }
}

fn cm_scan_ident(s: &str) -> &str {
    let end = s
        .find(|c: char| !cm_is_ident_char(c))
        .unwrap_or(s.len());
    &s[..end]
}

fn cm_resolve_exact_ref(
    token: &str,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Option<Value>> {
    if token == "$prev" || token == "$prev.json" {
        let p = prev.ok_or_else(|| {
            CoreError::tool(
                "code_mode",
                format!("'{token}' referenced before any previous step completed"),
            )
        })?;
        if let Ok(parsed) = serde_json::from_str::<Value>(&p.content) {
            return Ok(Some(parsed));
        }
        return Ok(Some(Value::String(p.content.clone())));
    }
    if token == "$prev.content" {
        let p = prev.ok_or_else(|| {
            CoreError::tool(
                "code_mode",
                "'$prev.content' referenced before any previous step completed",
            )
        })?;
        return Ok(Some(Value::String(p.content.clone())));
    }

    if let Some(rest) = token.strip_prefix("$steps.") {
        if let Some((step_id, field)) = rest.split_once('.') {
            if !step_id.is_empty()
                && step_id.chars().all(cm_is_ident_char)
                && !field.is_empty()
                && field.chars().all(cm_is_ident_char)
            {
                let rec = by_id.get(step_id).ok_or_else(|| {
                    CoreError::tool(
                        "code_mode",
                        format!("unknown step reference '$steps.{step_id}'"),
                    )
                })?;
                return match field {
                    "content" => Ok(Some(Value::String(rec.content.clone()))),
                    "json" => {
                        let v = serde_json::from_str::<Value>(&rec.content)
                            .unwrap_or_else(|_| Value::String(rec.content.clone()));
                        Ok(Some(v))
                    }
                    other => Err(CoreError::tool(
                        "code_mode",
                        format!("unsupported step field '.{other}' in '{token}'"),
                    )),
                };
            }
            return Ok(None);
        }
        if !rest.is_empty() && rest.chars().all(cm_is_ident_char) {
            let rec = by_id.get(rest).ok_or_else(|| {
                CoreError::tool("code_mode", format!("unknown step reference '$steps.{rest}'"))
            })?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&rec.content) {
                return Ok(Some(parsed));
            }
            return Ok(Some(Value::String(rec.content.clone())));
        }
    }

    Ok(None)
}

fn cm_interpolate_string(
    raw: &str,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Value> {
    if let Some(exact) = cm_resolve_exact_ref(raw, prev, by_id)? {
        return Ok(exact);
    }

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;

    while cursor < raw.len() {
        let Some(rel) = raw[cursor..].find('$') else {
            out.push_str(&raw[cursor..]);
            break;
        };
        let pos = cursor + rel;
        out.push_str(&raw[cursor..pos]);

        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if let Some(after_dot) = after_prev.strip_prefix('.') {
                let field = cm_scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!("unsupported '$prev' field '.{field}' in '{raw}'"),
                        ));
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = cm_scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(CoreError::tool(
                                "code_mode",
                                format!("unsupported '$prev' field '.{field}.{extra}' in '{raw}'"),
                            ));
                        }
                    }
                    let p = prev.ok_or_else(|| {
                        CoreError::tool(
                            "code_mode",
                            format!("'$prev.{field}' referenced before any previous step completed"),
                        )
                    })?;
                    out.push_str(&p.content);
                    cursor = pos + "$prev.".len() + field.len();
                    continue;
                }
                let p = prev.ok_or_else(|| {
                    CoreError::tool(
                        "code_mode",
                        "'$prev' referenced before any previous step completed",
                    )
                })?;
                out.push_str(&p.content);
                cursor = pos + "$prev".len();
                continue;
            }

            if after_prev.chars().next().is_some_and(cm_is_ident_char) {
                out.push_str("$prev");
                cursor = pos + "$prev".len();
                continue;
            }

            let p = prev.ok_or_else(|| {
                CoreError::tool(
                    "code_mode",
                    "'$prev' referenced before any previous step completed",
                )
            })?;
            out.push_str(&p.content);
            cursor = pos + "$prev".len();
            continue;
        }

        if let Some(after_prefix) = rem.strip_prefix("$steps.") {
            let step_id = cm_scan_ident(after_prefix);
            if step_id.is_empty() {
                return Err(CoreError::tool(
                    "code_mode",
                    format!("malformed '$steps.' reference in '{raw}'"),
                ));
            }
            let after_id = &after_prefix[step_id.len()..];
            let mut token_len = "$steps.".len() + step_id.len();
            if let Some(after_dot) = after_id.strip_prefix('.') {
                let field = cm_scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!(
                                "unsupported step field '.{field}' in '$steps.{step_id}.{field}'"
                            ),
                        ));
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = cm_scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(CoreError::tool(
                                "code_mode",
                                format!(
                                    "unsupported step field '.{field}.{extra}' in '$steps.{step_id}.{field}.{extra}'"
                                ),
                            ));
                        }
                    }
                    token_len += 1 + field.len();
                }
            }

            let rec = by_id.get(step_id).ok_or_else(|| {
                CoreError::tool(
                    "code_mode",
                    format!("unknown step reference '$steps.{step_id}'"),
                )
            })?;
            out.push_str(&rec.content);
            cursor = pos + token_len;
            continue;
        }

        out.push('$');
        cursor = pos + 1;
    }

    Ok(Value::String(out))
}

fn cm_resolve_interpolation(
    val: &Value,
    prev: Option<&PolicyStepResultRecord>,
    by_id: &BTreeMap<String, PolicyStepResultRecord>,
) -> CoreResult<Value> {
    match val {
        Value::String(s) => cm_interpolate_string(s, prev, by_id),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(cm_resolve_interpolation(item, prev, by_id)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), cm_resolve_interpolation(v, prev, by_id)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

async fn cm_join_all_borrowed<'a, T>(
    mut futs: Vec<Pin<Box<dyn Future<Output = T> + Send + 'a>>>,
) -> Vec<T> {
    let mut results: Vec<Option<T>> = (0..futs.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut all_done = true;
        for (idx, fut) in futs.iter_mut().enumerate() {
            if results[idx].is_none() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(val) => results[idx] = Some(val),
                    Poll::Pending => all_done = false,
                }
            }
        }
        if all_done {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    results
        .into_iter()
        .map(|item| item.expect("all futures completed"))
        .collect()
}

/// Replaces `CodeModeTool` in `crates/cli` so BOTH `steps` and `script` pipelines dispatch every
/// sub-call through the full `PluginManager::dispatch_tool_call` chain (`M10 SafetyGuardPlugin`,
/// `RuntimePolicyPlugin` `visible_tools` / `visible_tool_mask`, `M07`, `M12`, etc.) and record
/// `HookDecision` blocks via `session`.
pub struct PolicyGuardedCodeModeTool {
    spec_template: ToolSpec,
    plugin_manager: Weak<PluginManager>,
    registry: Arc<RwLock<ToolRegistry>>,
    session: Arc<dyn SessionState>,
    blackboard: Arc<dyn BlackboardStore>,
    active_contexts: ActivePluginContexts,
    default_role: String,
    config: CodeModeConfig,
}

impl PolicyGuardedCodeModeTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        plugin_manager: Weak<PluginManager>,
        registry: Arc<RwLock<ToolRegistry>>,
        session: Arc<dyn SessionState>,
        blackboard: Arc<dyn BlackboardStore>,
        active_contexts: ActivePluginContexts,
        default_role: String,
        config: CodeModeConfig,
    ) -> Self {
        let spec_template =
            qioqio_tools::CodeModeTool::with_config(Arc::clone(&registry), config).spec();
        Self {
            spec_template,
            plugin_manager,
            registry,
            session,
            blackboard,
            active_contexts,
            default_role,
            config,
        }
    }

    fn resolve_plugin_context(&self, tool_ctx: &ToolContext) -> PluginContext {
        let cached = self
            .active_contexts
            .read()
            .ok()
            .and_then(|guard| {
                let key = (
                    tool_ctx.session_id.clone(),
                    tool_ctx.agent_id.as_str().to_owned(),
                );
                guard.get(&key).cloned()
            });

        match cached {
            Some(mut ctx) => {
                ctx.work_dir = tool_ctx.work_dir.clone();
                ctx.sandbox_handle = tool_ctx.sandbox_handle.clone();
                if ctx.sandbox.is_none() {
                    ctx.sandbox = tool_ctx.sandbox.clone();
                }
                ctx
            }
            None => {
                let mut metadata = BTreeMap::new();
                metadata.insert("role".to_owned(), json!(self.default_role));
                PluginContext {
                    session_id: tool_ctx.session_id.clone(),
                    agent_id: tool_ctx.agent_id.clone(),
                    executor_kind: ExecutorKind::Native,
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: tool_ctx.work_dir.clone(),
                    session: Arc::clone(&self.session),
                    event_log: self.session.event_log(),
                    blackboard: Arc::clone(&self.blackboard),
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    metadata,
                }
            }
        }
    }

    async fn run_guarded_step(
        &self,
        id: String,
        tool_name: String,
        args: Value,
        tool_ctx: &ToolContext,
        plugin_ctx: &PluginContext,
    ) -> StepDispatchOutcome {
        let start = Instant::now();
        let elapsed_ms = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        let Some(pm) = self.plugin_manager.upgrade() else {
            return StepDispatchOutcome::Fatal(CoreError::InvalidState(
                "plugin manager dropped during code_mode execution".to_owned(),
            ));
        };

        let sub_call = ToolCallSpec::new(ToolCallId::new(), tool_name.clone(), args);
        let registry = Arc::clone(&self.registry);
        let res = pm
            .dispatch_tool_call(plugin_ctx, tool_ctx, sub_call, move |c| {
                let reg = Arc::clone(&registry);
                Box::pin(async move {
                    let tool_opt = {
                        let guard = reg.read().map_err(|_| {
                            CoreError::InvalidState("tool registry lock poisoned".to_owned())
                        })?;
                        guard.get(&c.name)
                    };
                    match tool_opt {
                        Some(tool) => tool.execute(c.arguments, tool_ctx).await,
                        None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
                    }
                })
            })
            .await;

        match res {
            Ok(output) => StepDispatchOutcome::Completed(PolicyStepResultRecord {
                id,
                tool: tool_name,
                is_error: output.is_error,
                duration_ms: elapsed_ms(),
                content: output.content,
            }),
            Err(err @ CoreError::Cancelled) | Err(err @ CoreError::BudgetExceeded(_)) => {
                StepDispatchOutcome::Fatal(err)
            }
            Err(err @ CoreError::SafetyViolation(_)) => {
                let reason = err.to_string();
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage: HookStage::WrapToolCall,
                            plugin_id: "m10_safety_guard".to_owned(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                StepDispatchOutcome::PolicyBlocked(PolicyStepResultRecord {
                    id,
                    tool: tool_name,
                    is_error: true,
                    duration_ms: elapsed_ms(),
                    content: reason,
                })
            }
            Err(CoreError::HookBlocked {
                stage,
                plugin_id,
                reason,
            }) => {
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage,
                            plugin_id: plugin_id.clone(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                StepDispatchOutcome::PolicyBlocked(PolicyStepResultRecord {
                    id,
                    tool: tool_name,
                    is_error: true,
                    duration_ms: elapsed_ms(),
                    content: format!("blocked at {stage:?} by '{plugin_id}': {reason}"),
                })
            }
            Err(err) => StepDispatchOutcome::Completed(PolicyStepResultRecord {
                id,
                tool: tool_name,
                is_error: true,
                duration_ms: elapsed_ms(),
                content: err.to_string(),
            }),
        }
    }

    async fn execute_inner(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let parsed: PolicyCodeModeArgs = serde_json::from_value(args)
            .map_err(|e| CoreError::tool("code_mode", e.to_string()))?;

        let raw_steps = match (parsed.steps, parsed.script) {
            (Some(s), None) => s,
            (None, Some(script)) => parse_codemode_script(&script)?,
            (Some(_), Some(_)) => {
                return Err(CoreError::tool(
                    "code_mode",
                    "provide either 'steps' or 'script', not both",
                ));
            }
            (None, None) => {
                return Err(CoreError::tool(
                    "code_mode",
                    "one of 'steps' or 'script' is required",
                ));
            }
        };

        if raw_steps.is_empty() {
            return Err(CoreError::tool(
                "code_mode",
                "pipeline must contain at least one step",
            ));
        }

        if parsed.max_steps == Some(0) {
            return Err(CoreError::tool("code_mode", "max_steps must be >= 1"));
        }

        let effective_max = parsed
            .max_steps
            .unwrap_or(self.config.default_max_steps)
            .min(self.config.hard_max_steps);
        if raw_steps.len() > effective_max {
            return Err(CoreError::tool(
                "code_mode",
                format!(
                    "step limit exceeded: requested {} steps, max {}",
                    raw_steps.len(),
                    effective_max
                ),
            ));
        }

        // Pre-flight validation and tool metadata snapshot (drop RwLock before awaiting).
        let mut prepared = Vec::with_capacity(raw_steps.len());
        {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            for (idx, step) in raw_steps.into_iter().enumerate() {
                if step.tool == "code_mode" || step.tool == "code_mode_batch" {
                    return Err(CoreError::tool(
                        "code_mode",
                        format!(
                            "nested '{}' recursion is forbidden (max_depth={})",
                            step.tool, self.config.max_recursion_depth
                        ),
                    ));
                }
                let reg_tool = guard
                    .get_registered(&step.tool)
                    .ok_or_else(|| CoreError::NotFound(format!("code_mode: {}", step.tool)))?;

                if !reg_tool.spec.read_only {
                    if ctx.read_only {
                        return Err(CoreError::SafetyViolation(format!(
                            "tool 'code_mode' attempted 'execute write tool \"{}\"' in read-only context",
                            step.tool
                        )));
                    }
                    if parsed.read_only {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!(
                                "step '{}' invokes non-read-only tool '{}' while read_only=true",
                                idx + 1,
                                step.tool
                            ),
                        ));
                    }
                }

                let normalized_args = if step.args.is_null() {
                    json!({})
                } else {
                    step.args
                };
                let has_dependency = cm_value_has_dependency(&normalized_args);
                let id = step.id.unwrap_or_else(|| format!("step_{}", idx + 1));

                prepared.push(PreparedPolicyStep {
                    id,
                    tool_name: step.tool,
                    is_concurrency_safe: reg_tool.tool.is_concurrency_safe(),
                    args: normalized_args,
                    on_error: step.on_error,
                    has_dependency,
                });
            }
        }

        let plugin_ctx = self.resolve_plugin_context(ctx);
        let mut results: Vec<PolicyStepResultRecord> = Vec::with_capacity(prepared.len());
        let mut by_id: BTreeMap<String, PolicyStepResultRecord> = BTreeMap::new();
        let mut prev: Option<PolicyStepResultRecord> = None;
        let mut aborted = false;

        let mut iter = prepared.into_iter().peekable();
        while let Some(peeked) = iter.peek() {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            let is_wave_eligible = peeked.is_concurrency_safe && !peeked.has_dependency;
            if !is_wave_eligible {
                let step = iter.next().expect("peeked step exists");
                let resolved_args = if step.has_dependency {
                    cm_resolve_interpolation(&step.args, prev.as_ref(), &by_id)?
                } else {
                    step.args
                };
                match self
                    .run_guarded_step(step.id, step.tool_name, resolved_args, ctx, &plugin_ctx)
                    .await
                {
                    StepDispatchOutcome::Fatal(err) => return Err(err),
                    StepDispatchOutcome::PolicyBlocked(rec) => {
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        aborted = true;
                        break;
                    }
                    StepDispatchOutcome::Completed(rec) => {
                        let failed_abort =
                            rec.is_error && step.on_error == CodeModeOnStepError::Abort;
                        prev = Some(rec.clone());
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        if failed_abort {
                            aborted = true;
                            break;
                        }
                    }
                }
                continue;
            }

            let mut wave = Vec::new();
            while let Some(next) = iter.peek() {
                if next.is_concurrency_safe && !next.has_dependency {
                    wave.push(iter.next().expect("peeked step exists"));
                } else {
                    break;
                }
            }

            if wave.len() == 1 {
                let step = wave.pop().expect("wave len == 1");
                match self
                    .run_guarded_step(step.id, step.tool_name, step.args, ctx, &plugin_ctx)
                    .await
                {
                    StepDispatchOutcome::Fatal(err) => return Err(err),
                    StepDispatchOutcome::PolicyBlocked(rec) => {
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        aborted = true;
                        break;
                    }
                    StepDispatchOutcome::Completed(rec) => {
                        let failed_abort =
                            rec.is_error && step.on_error == CodeModeOnStepError::Abort;
                        prev = Some(rec.clone());
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        if failed_abort {
                            aborted = true;
                            break;
                        }
                    }
                }
            } else {
                let on_errors: Vec<CodeModeOnStepError> = wave.iter().map(|s| s.on_error).collect();
                let futs: Vec<Pin<Box<dyn Future<Output = StepDispatchOutcome> + Send + '_>>> =
                    wave.into_iter()
                        .map(|step| {
                            Box::pin(self.run_guarded_step(
                                step.id,
                                step.tool_name,
                                step.args,
                                ctx,
                                &plugin_ctx,
                            ))
                                as Pin<Box<dyn Future<Output = StepDispatchOutcome> + Send + '_>>
                        })
                        .collect();
                let wave_res = cm_join_all_borrowed(futs).await;
                let mut should_abort = false;
                for (outcome, on_err) in wave_res.into_iter().zip(on_errors) {
                    match outcome {
                        StepDispatchOutcome::Fatal(err) => return Err(err),
                        StepDispatchOutcome::PolicyBlocked(rec) => {
                            should_abort = true;
                            prev = Some(rec.clone());
                            by_id.insert(rec.id.clone(), rec.clone());
                            results.push(rec);
                        }
                        StepDispatchOutcome::Completed(rec) => {
                            if rec.is_error && on_err == CodeModeOnStepError::Abort {
                                should_abort = true;
                            }
                            prev = Some(rec.clone());
                            by_id.insert(rec.id.clone(), rec.clone());
                            results.push(rec);
                        }
                    }
                }
                if should_abort {
                    aborted = true;
                    break;
                }
            }
        }

        let succeeded = results.iter().filter(|r| !r.is_error).count();
        let failed = results.iter().filter(|r| r.is_error).count();
        let final_content = results
            .last()
            .map(|r| r.content.clone())
            .unwrap_or_default();

        let payload = json!({
            "steps_executed": results.len(),
            "succeeded": succeeded,
            "failed": failed,
            "aborted": aborted,
            "final_content": final_content,
            "results": results,
        });

        let out = if aborted {
            ToolOutput::err(payload.to_string())
        } else {
            ToolOutput::ok(payload.to_string())
        };
        Ok(out
            .with_metadata("steps_executed", json!(results.len()))
            .with_metadata("succeeded", json!(succeeded))
            .with_metadata("failed", json!(failed))
            .with_metadata("aborted", json!(aborted)))
    }
}

#[async_trait]
impl Tool for PolicyGuardedCodeModeTool {
    fn spec(&self) -> ToolSpec {
        self.spec_template.clone()
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let depth = POLICY_CODEMODE_DEPTH.try_with(|d| *d).unwrap_or(0);
        if depth >= self.config.max_recursion_depth {
            return Err(CoreError::tool(
                "code_mode",
                format!(
                    "recursion limit exceeded: depth {depth} >= max {}",
                    self.config.max_recursion_depth
                ),
            ));
        }
        POLICY_CODEMODE_DEPTH
            .scope(depth + 1, self.execute_inner(args, ctx))
            .await
    }
}

/// Wraps `tool_search` (`M03` or `qioqio_tools::ToolSearchTool`) so deferred tool discovery runs
/// unchanged, while non-empty queries that match zero deferred tools can still return matching
/// already-visible specs (e.g., `apply_patch`) without mutating `visible_tool_mask` or `prefix_hash`.
pub struct ToolSearchBridgeTool {
    inner: Arc<dyn Tool>,
    registry: Arc<RwLock<ToolRegistry>>,
}

impl ToolSearchBridgeTool {
    pub fn new(inner: Arc<dyn Tool>, registry: Arc<RwLock<ToolRegistry>>) -> Self {
        Self { inner, registry }
    }
}

#[async_trait]
impl Tool for ToolSearchBridgeTool {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mut out = self.inner.execute(args.clone(), ctx).await?;
        if out.is_error {
            return Ok(out);
        }
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return Ok(out);
        }

        let Ok(mut payload) = serde_json::from_str::<Value>(&out.content) else {
            return Ok(out);
        };
        let existing_count = payload.get("count").and_then(Value::as_u64).unwrap_or(0);
        if existing_count > 0 {
            return Ok(out);
        }

        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(8)
            .clamp(1, 32);
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Ok(out);
        }

        let all_specs = {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            guard.all_specs()
        };
        let matches: Vec<Value> = all_specs
            .into_iter()
            .filter(|spec| !spec.deferred)
            .filter(|spec| {
                let name_l = spec.name.to_lowercase();
                let desc_l = spec.description.to_lowercase();
                let tags_l: Vec<String> = spec.tags.iter().map(|t| t.to_lowercase()).collect();
                tokens.iter().all(|tok| {
                    name_l.contains(tok)
                        || desc_l.contains(tok)
                        || tags_l.iter().any(|tg| tg.contains(tok))
                })
            })
            .take(limit)
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "read_only": s.read_only,
                    "tags": s.tags,
                    "already_visible": true,
                    "parameters_schema": canonicalize_json_value(&json!(s.parameters_schema)),
                })
            })
            .collect();

        if matches.is_empty() {
            return Ok(out);
        }

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("count".to_owned(), json!(matches.len()));
            obj.insert("tools".to_owned(), Value::Array(matches));
        }
        out.content = serde_json::to_string_pretty(&payload)?;
        Ok(out)
    }
}

/// Wraps `ToolDispatcher` so that if `M10`/`M06` aborts a tool call with `CoreError::SafetyViolation`
/// or `CoreError::HookBlocked`, a `HookDecision` event is persisted to the session `EventLog` before
/// the fatal error stops `HarnessEngine`.
pub struct SafetyObservingDispatcher {
    inner: Arc<dyn ToolDispatcher>,
    session: Arc<dyn SessionState>,
}

impl SafetyObservingDispatcher {
    pub fn new(inner: Arc<dyn ToolDispatcher>, session: Arc<dyn SessionState>) -> Self {
        Self { inner, session }
    }
}

struct SafetyObservingRunner<'a> {
    inner: &'a dyn ToolRunner,
    session: &'a dyn SessionState,
}

#[async_trait]
impl ToolRunner for SafetyObservingRunner<'_> {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        self.inner.is_concurrency_safe(tool_name)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        match self.inner.run_tool(call, ctx).await {
            Ok(out) => Ok(out),
            Err(err @ CoreError::SafetyViolation(_)) => {
                let reason_str = err.to_string();
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        qioqio_core::ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage: HookStage::WrapToolCall,
                            plugin_id: "m10_safety_guard".to_owned(),
                            decision: "block".to_owned(),
                            reason: Some(reason_str.clone()),
                        },
                    ))
                    .await;
                if reason_str.contains("escapes allowed scope") {
                    Ok(ToolOutput::err(reason_str))
                } else {
                    Err(err)
                }
            }
            Err(err @ CoreError::HookBlocked { .. }) => {
                if let CoreError::HookBlocked {
                    stage,
                    ref plugin_id,
                    ref reason,
                } = err
                {
                    let _ = self
                        .session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            qioqio_core::ExecutorKind::Native,
                            EventPayload::HookDecision {
                                stage,
                                plugin_id: plugin_id.clone(),
                                decision: "block".to_owned(),
                                reason: Some(reason.clone()),
                            },
                        ))
                        .await;
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl ToolDispatcher for SafetyObservingDispatcher {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let observing = SafetyObservingRunner {
            inner: runner,
            session: self.session.as_ref(),
        };
        self.inner.dispatch_batch(calls, ctx, &observing).await
    }
}

/// Wraps `CleanCriticPlugin` so `on_stop` only triggers an LLM critic review when either live LLM
/// mode is active OR an unconsumed `"reviewer"` turn exists in `ScriptedMockLlm` (preventing
/// double-consumption when `critic_review` tool was already called), while still enforcing
/// citation verification when citations exist.
pub struct ConditionalCleanCriticPlugin {
    inner: CleanCriticPlugin,
    mock_script: Option<Arc<ScriptedMockLlm>>,
    verify_citations: bool,
    strict_citations: bool,
}

impl ConditionalCleanCriticPlugin {
    pub fn new(
        inner: CleanCriticPlugin,
        mock_script: Option<Arc<ScriptedMockLlm>>,
        verify_citations: bool,
        strict_citations: bool,
    ) -> Self {
        Self {
            inner,
            mock_script,
            verify_citations,
            strict_citations,
        }
    }
}

#[async_trait]
impl HarnessPlugin for ConditionalCleanCriticPlugin {
    fn metadata(&self) -> &PluginMetadata {
        self.inner.metadata()
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.inner.tools()
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        if ctx
            .metadata
            .get("skip_stop_critic")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(HookDecision::Continue);
        }
        let should_run_full = match &self.mock_script {
            Some(script) => script.has_unconsumed_role("reviewer"),
            None => true,
        };
        if should_run_full {
            return self.inner.on_stop(ctx, stop_ctx).await;
        }

        if self.verify_citations
            && let Some(last_resp) = &stop_ctx.last_response
        {
            let citations = CitationVerifier::extract_citations(last_resp);
            if !citations.is_empty() {
                let report = CitationVerifier::verify_in_workspace(
                    &stop_ctx.work_dir,
                    &citations,
                    self.strict_citations,
                );
                if !report.all_valid {
                    let details: Vec<String> = report
                        .broken_citations
                        .iter()
                        .map(|b| format!("{}: {}", b.citation.raw, b.reason))
                        .collect();
                    return Ok(HookDecision::Retry {
                        feedback: format!("Citation verification failed: {}", details.join("; ")),
                    });
                }
            }
        }
        Ok(HookDecision::Continue)
    }
}

/// Bridges `qioqio_tools::AuditedRgTool` (which enforces `SandboxPathChecker` and distinguishes
/// exit 1 vs exit 2) with M01's `"matches"` mode alias and profile-level `denied_paths` filtering.
pub struct AuditedRgBridgeTool {
    inner: qioqio_tools::AuditedRgTool,
    denied_globs: GlobSet,
    denied_literals: Vec<String>,
}

impl AuditedRgBridgeTool {
    pub fn new(profile: &ProfileConfig) -> Self {
        let mut gsb = GlobSetBuilder::new();
        let mut denied_literals = Vec::new();
        for pat in profile
            .safety
            .denied_paths
            .iter()
            .chain(profile.sandbox.denied_paths.iter())
        {
            denied_literals.push(pat.clone());
            if let Ok(g) = Glob::new(pat) {
                gsb.add(g);
            }
            if !pat.contains('/')
                && let Ok(g) = Glob::new(&format!("**/{pat}"))
            {
                gsb.add(g);
            }
        }
        Self {
            inner: qioqio_tools::AuditedRgTool::new(),
            denied_globs: gsb.build().unwrap_or_else(|_| GlobSet::empty()),
            denied_literals,
        }
    }

    fn is_denied_path_str(&self, candidate: &str) -> bool {
        let trimmed = candidate.trim().trim_start_matches("./");
        if trimmed.is_empty() {
            return false;
        }
        if self.denied_globs.is_match(trimmed) {
            return true;
        }
        self.denied_literals.iter().any(|lit| {
            let l = lit.trim_start_matches("./");
            trimmed == l || trimmed.ends_with(&format!("/{l}"))
        })
    }
}

#[async_trait]
impl Tool for AuditedRgBridgeTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.inner.spec();
        if let Some(Value::Object(props)) = spec.parameters_schema.get_mut("properties")
            && let Some(Value::Object(mode_obj)) = props.get_mut("mode")
        {
            mode_obj.insert(
                "enum".to_owned(),
                serde_json::json!(["files_with_matches", "matches", "content", "count"]),
            );
        }
        spec
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, mut args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if let Some(obj) = args.as_object_mut()
            && obj.get("mode").and_then(Value::as_str) == Some("matches")
        {
            obj.insert("mode".to_owned(), Value::String("content".to_owned()));
        }
        if let Some(path_arg) = args.get("path").and_then(Value::as_str)
            && self.is_denied_path_str(path_arg)
        {
            return Ok(ToolOutput::err(format!(
                "audited_rg denied access to protected path '{path_arg}'"
            )));
        }

        // Synthesize a temporary sandbox handle carrying denied_paths if M06 is disabled (e.g. code-audit)
        let mut effective_ctx = ctx.clone();
        if effective_ctx.sandbox_handle.is_none() && !self.denied_literals.is_empty() {
            effective_ctx.sandbox_handle = Some(SandboxHandle {
                id: "rg-policy".to_owned(),
                kind: qioqio_core::SandboxKind::Local,
                workspace_root: ctx.workspace_root.clone(),
                work_dir: ctx.work_dir.clone(),
                branch: None,
                container_id: None,
                writable_paths: Vec::new(),
                denied_paths: self.denied_literals.iter().map(PathBuf::from).collect(),
                network_allowed: false,
                metadata: BTreeMap::new(),
            });
        }

        let mut out = self.inner.execute(args, &effective_ctx).await?;
        if !out.is_error && !out.content.is_empty() {
            let filtered: Vec<&str> = out
                .content
                .lines()
                .filter(|line| {
                    let path_part = line.split(':').next().unwrap_or(line);
                    !self.is_denied_path_str(path_part)
                })
                .collect();
            if filtered.len() != out.content.lines().count() {
                out.content = if filtered.is_empty() {
                    "No matches found.".to_owned()
                } else {
                    filtered.join("\n")
                };
            }
        }
        Ok(out)
    }
}

/// Wraps `TemporaryScaffoldsPlugin` (M12, `Durability::Scaffold`) so that in finite scripted
/// `--mock-script` mode, `Reflector` / `PreCompletionChecklist` do not force unscripted extra
/// model turns while still remaining mounted, active in `agents` / `wrap_tool_call`, and toggleable
/// via `--disable-scaffolds`. In live LLM mode (`mock_script = None`), all M12 hooks run unmodified.
pub struct ScriptAwareScaffoldsPlugin {
    inner: qioqio_plugins::m12_temporary_scaffolds::TemporaryScaffoldsPlugin,
    has_mock_script: bool,
}

impl ScriptAwareScaffoldsPlugin {
    pub fn new(
        inner: qioqio_plugins::m12_temporary_scaffolds::TemporaryScaffoldsPlugin,
        has_mock_script: bool,
    ) -> Self {
        Self {
            inner,
            has_mock_script,
        }
    }
}

#[async_trait]
impl HarnessPlugin for ScriptAwareScaffoldsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        self.inner.metadata()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut qioqio_core::AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.inner.before_agent(ctx, start).await
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.inner.wrap_tool_call(ctx, tool_ctx, call, next).await
    }

    async fn after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        let decision = self.inner.after_model(ctx, resp).await?;
        if self.has_mock_script && matches!(decision, HookDecision::Retry { .. }) {
            return Ok(HookDecision::Continue);
        }
        Ok(decision)
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        let decision = self.inner.on_stop(ctx, stop_ctx).await?;
        if self.has_mock_script && matches!(decision, HookDecision::Retry { .. }) {
            return Ok(HookDecision::Continue);
        }
        Ok(decision)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.inner.after_agent(ctx, outcome).await
    }
}

/// Wraps a `WorktreeMergeQueue` (`GitWorktreeProvider`) to automatically stage & commit clean
/// uncommitted tool edits inside `handle.work_dir` (excluding `.qioqio/`) before `detect_conflicts`
/// and `enqueue_rebase_merge`.
pub struct AutoCommitWorktreeQueue {
    inner: Arc<dyn WorktreeMergeQueue>,
}

impl AutoCommitWorktreeQueue {
    pub fn new(inner: Arc<dyn WorktreeMergeQueue>) -> Self {
        Self { inner }
    }

    async fn auto_commit_if_dirty(&self, work_dir: &Path) -> CoreResult<()> {
        let status_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["status", "--porcelain"])
            .output()
            .await?;
        let status_str = String::from_utf8_lossy(&status_out.stdout);
        let has_real_changes = status_str.lines().any(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && !trimmed.contains(".qioqio/")
                && !trimmed.ends_with(".qioqio")
        });
        if !has_real_changes {
            return Ok(());
        }

        let add_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["add", "-A", "--", ".", ":(exclude).qioqio"])
            .output()
            .await?;
        if !add_out.status.success() {
            // Fallback without pathspec exclude if git is older
            let _ = tokio::process::Command::new("git")
                .arg("-C")
                .arg(work_dir)
                .args(["add", "-A"])
                .output()
                .await?;
        }

        let staged_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["diff", "--cached", "--quiet"])
            .output()
            .await?;
        if staged_out.status.code() == Some(0) {
            return Ok(());
        }

        let commit_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args([
                "-c",
                "user.name=qioqio",
                "-c",
                "user.email=qioqio@localhost",
                "commit",
                "--no-gpg-sign",
                "-m",
                "qioqio worktree auto-commit",
            ])
            .output()
            .await?;
        if !commit_out.status.success() {
            let err = String::from_utf8_lossy(&commit_out.stderr);
            return Err(CoreError::Sandbox(format!(
                "worktree auto-commit failed in '{}': {err}",
                work_dir.display()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl WorktreeMergeQueue for AutoCommitWorktreeQueue {
    async fn detect_conflicts(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<ConflictReport> {
        self.auto_commit_if_dirty(&handle.work_dir).await?;
        self.inner.detect_conflicts(handle, target_branch).await
    }

    async fn enqueue_rebase_merge(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<MergeOutcome> {
        self.auto_commit_if_dirty(&handle.work_dir).await?;
        self.inner.enqueue_rebase_merge(handle, target_branch).await
    }
}

/// Resolves `"HEAD"` to the actual checked-out branch name in `workspace_root` (e.g. `"main"`).
pub fn resolve_git_target_branch(workspace_root: &Path, configured: &str) -> String {
    if configured.trim() != "HEAD" {
        return configured.to_owned();
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if branch.is_empty() {
                "HEAD".to_owned()
            } else {
                branch
            }
        }
        _ => "HEAD".to_owned(),
    }
}

/// Ensures `.qioqio/` is ignored inside git info/exclude if `workspace_root` is a git repo.
pub fn ensure_qioqio_git_excluded(workspace_root: &Path) {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--git-common-dir"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let common_dir = {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            workspace_root.join(p)
        }
    };
    let info_dir = common_dir.join("info");
    if std::fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".qioqio/") {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".qioqio/\n");
    let _ = std::fs::write(&exclude_path, updated);
}

/// Reads `.env` / `.env.*` files directly under `workspace_root` to extract configured secret
/// literals (`len >= 8`) so M10 SafetyGuard & EventEnrichingSession can redact credential leakage
/// in tool outputs and persisted event logs.
pub fn collect_workspace_env_secrets(workspace_root: &Path) -> Vec<String> {
    let mut secrets = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspace_root) else {
        return secrets;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str != ".env" && !name_str.starts_with(".env.") {
            continue;
        }
        if name_str == ".env.example" || name_str == ".env.template" {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let stripped = line.strip_prefix("export ").unwrap_or(line).trim();
            let Some((_, raw_val)) = stripped.split_once('=') else {
                continue;
            };
            let mut val = raw_val.trim();
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = &val[1..val.len() - 1];
            }
            let lower = val.to_ascii_lowercase();
            if val.len() >= 8
                && !matches!(
                    lower.as_str(),
                    "true" | "false" | "localhost" | "127.0.0.1" | "development" | "production"
                )
            {
                secrets.push(val.to_owned());
            }
        }
    }
    secrets.sort();
    secrets.dedup();
    secrets
}

/// Wraps the critic `LlmProvider` so legacy rubric responses keyed by `correctness`/`evidence`/`safety`
/// map cleanly onto custom profile `rubric_weights` criteria (e.g., `evidence_citation`, `feasibility`)
/// while preserving rubric thresholds and never altering responses that already target the active criteria.
pub struct RubricNormalizingLlm {
    inner: Arc<dyn qioqio_core::LlmProvider>,
}

impl RubricNormalizingLlm {
    pub fn new(inner: Arc<dyn qioqio_core::LlmProvider>) -> Self {
        Self { inner }
    }

    fn extract_rubric_criteria_ids(prompt_text: &str) -> Vec<String> {
        let Some(after_label) = prompt_text.split("Rubric:\n").nth(1) else {
            return Vec::new();
        };
        let Some(rubric_block) = after_label.split("\n\nSubmission Label:").next() else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_str::<Value>(rubric_block.trim()) else {
            return Vec::new();
        };
        val.get("criteria")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn normalize_response_content(criteria_ids: &[String], content: &str) -> Option<String> {
        if criteria_ids.is_empty() {
            return None;
        }
        let trimmed = content.trim();
        let json_slice = if let (Some(open), Some(close)) = (trimmed.find('{'), trimmed.rfind('}'))
            && close >= open
        {
            &trimmed[open..=close]
        } else {
            return None;
        };
        let mut obj = serde_json::from_str::<Value>(json_slice).ok()?;
        let scores_map = obj.get_mut("scores")?.as_object_mut()?;
        if scores_map.is_empty() {
            return None;
        }
        if criteria_ids.iter().any(|id| scores_map.contains_key(id)) {
            return None;
        }
        let nums: Vec<f64> = scores_map.values().filter_map(Value::as_f64).collect();
        if nums.is_empty() {
            return None;
        }
        let mean = nums.iter().sum::<f64>() / (nums.len() as f64);
        for id in criteria_ids {
            scores_map.insert(id.clone(), Value::from(mean));
        }
        serde_json::to_string(&obj).ok()
    }
}

#[async_trait]
impl qioqio_core::LlmProvider for RubricNormalizingLlm {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let criteria_ids = request
            .messages
            .first()
            .map(|m| Self::extract_rubric_criteria_ids(&m.content))
            .unwrap_or_default();
        let mut resp = self.inner.complete(request).await?;
        if let Some(updated) = Self::normalize_response_content(&criteria_ids, &resp.content) {
            resp.content = updated;
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static POLICY_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct PolicyTempDir(PathBuf);

    impl PolicyTempDir {
        fn new(prefix: &str) -> Self {
            let seq = POLICY_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "qioqio_policy_test_{prefix}_{}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for PolicyTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_policy_uri_or_path_handles_local_file_uris_and_rejects_remote_or_malformed() {
        assert_eq!(parse_policy_uri_or_path("file:///etc/passwd").unwrap(), "/etc/passwd");
        assert_eq!(
            parse_policy_uri_or_path("file://localhost/etc/passwd").unwrap(),
            "/etc/passwd"
        );
        assert_eq!(
            parse_policy_uri_or_path("FILE:///etc/passwd?foo=1#bar").unwrap(),
            "/etc/passwd"
        );
        assert_eq!(parse_policy_uri_or_path("file:/etc/passwd").unwrap(), "/etc/passwd");
        assert_eq!(
            parse_policy_uri_or_path("file:///%2e%2e/etc/passwd").unwrap(),
            "/../etc/passwd"
        );
        assert_eq!(parse_policy_uri_or_path("reports/ok.txt").unwrap(), "reports/ok.txt");

        assert!(parse_policy_uri_or_path("file://evil.com/etc/passwd").is_err());
        assert!(parse_policy_uri_or_path("file://localhost").is_err());
        assert!(parse_policy_uri_or_path("file:///%00/etc/passwd").is_err());
        assert!(parse_policy_uri_or_path("file:rel/path.txt").is_err());
        assert!(parse_policy_uri_or_path("").is_err());
    }

    #[test]
    fn policy_path_within_writable_rejects_file_uri_escapes_and_symlinks() {
        let tmp = PolicyTempDir::new("writable");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
            std::os::unix::fs::symlink(
                "nonexistent_dir/../../outside_secret.txt",
                ws.join("sub/sym_tricky_dangling"),
            )
            .unwrap();
        }

        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let writable = vec![canon_ws.clone()];

        let ok_uri = format!("file://localhost{}/reports/ok.txt", canon_ws.display());
        assert!(policy_path_within_writable(&ok_uri, &canon_ws, &canon_ws, &writable));

        assert!(!policy_path_within_writable(
            "file:///tmp/pwned.txt",
            &canon_ws,
            &canon_ws,
            &writable
        ));
        assert!(!policy_path_within_writable(
            &format!("file://evil.com{}/reports/ok.txt", canon_ws.display()),
            &canon_ws,
            &canon_ws,
            &writable
        ));
        #[cfg(unix)]
        {
            assert!(!policy_path_within_writable(
                "dir_link_to_etc/cron.d/pwn",
                &canon_ws,
                &canon_ws,
                &writable
            ));
            assert!(!policy_path_within_writable(
                "sub/sym_tricky_dangling",
                &canon_ws,
                &canon_ws,
                &writable
            ));
        }
    }

    #[test]
    fn extract_patch_target_paths_includes_move_to_headers() {
        let patch = "*** Begin Patch\n*** Update File: reports/ok.txt\n*** Move to: ../outside.txt\n*** End Patch\n";
        let targets = extract_patch_target_paths(patch, 1);
        assert_eq!(
            targets,
            vec!["reports/ok.txt".to_owned(), "../outside.txt".to_owned()]
        );
    }

    #[tokio::test]
    async fn active_masks_does_not_leak_across_agents_in_same_session() {
        use qioqio_core::{AgentId, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog};
        use qioqio_profiles::{ExecutorKindTag, RoleBinding};

        let tmp = PolicyTempDir::new("mask_iso");
        let mut profile = ProfileConfig::default();
        profile.scenario.topology = TopologyKind::OrchestratorWorker;
        profile.roles.insert(
            "worker".to_owned(),
            RoleBinding {
                executor: ExecutorKindTag::Native,
                visible_tools: Some(vec!["read".to_owned(), "write".to_owned()]),
                ..RoleBinding::default()
            },
        );
        let plugin = RuntimePolicyPlugin::new(profile);
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::from_string("sess-iso"),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());

        let mut worker_meta = BTreeMap::new();
        worker_meta.insert("role".to_owned(), json!("worker"));
        let worker_pctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: tmp.path().to_path_buf(),
            work_dir: tmp.path().to_path_buf(),
            session: Arc::clone(&session),
            event_log: Arc::clone(&log),
            blackboard: Arc::clone(&bb),
            sandbox: None,
            sandbox_handle: None,
            metadata: worker_meta,
        };
        let mut messages = Vec::new();
        let mut mask = Some(["read".to_owned(), "write".to_owned()].into_iter().collect());
        let pinned = Vec::new();
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: "FROZEN",
            messages: &mut messages,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &pinned,
            role: "worker",
        };
        plugin.before_model(&worker_pctx, &mut mctx).await.unwrap();

        // Another agent in the same session without its own mask entry must NOT inherit worker's active_mask
        let mut other_meta = BTreeMap::new();
        other_meta.insert("role".to_owned(), json!("reviewer"));
        let other_pctx = PluginContext {
            agent_id: AgentId::from_string("other_agent"),
            metadata: other_meta,
            ..worker_pctx.clone()
        };
        let other_tctx = ToolContext::new(
            session.session_id().clone(),
            AgentId::from_string("other_agent"),
            tmp.path().to_path_buf(),
        );
        let out = plugin
            .wrap_tool_call(
                &other_pctx,
                &other_tctx,
                ToolCallSpec::new(ToolCallId::from_string("c1"), "audited_rg", json!({})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("allowed")) })),
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "allowed");

        // And a planner in the same session enforces its own role policy independently
        let mut planner_meta = BTreeMap::new();
        planner_meta.insert("role".to_owned(), json!("planner"));
        let planner_pctx = PluginContext {
            agent_id: AgentId::from_string("planner"),
            metadata: planner_meta,
            ..worker_pctx
        };
        let planner_tctx = ToolContext::new(
            session.session_id().clone(),
            AgentId::from_string("planner"),
            tmp.path().to_path_buf(),
        );
        let planner_out = plugin
            .wrap_tool_call(
                &planner_pctx,
                &planner_tctx,
                ToolCallSpec::new(ToolCallId::from_string("c2"), "write", json!({"path": "a.txt", "content": "x"})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })),
            )
            .await
            .unwrap();
        assert!(planner_out.is_error);
        assert!(planner_out.content.contains("blocked for read-only planner"));
    }

    #[test]
    fn resolve_plugin_context_does_not_leak_across_agents_in_same_session() {
        use qioqio_core::{AgentId, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog};

        let tmp = PolicyTempDir::new("ctx_iso");
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::from_string("sess-ctx"),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let active_contexts: ActivePluginContexts = Arc::new(RwLock::new(BTreeMap::new()));

        let mut worker_meta = BTreeMap::new();
        worker_meta.insert("role".to_owned(), json!("worker"));
        let worker_ctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: tmp.path().to_path_buf(),
            work_dir: tmp.path().to_path_buf(),
            session: Arc::clone(&session),
            event_log: Arc::clone(&log),
            blackboard: Arc::clone(&bb),
            sandbox: None,
            sandbox_handle: None,
            metadata: worker_meta,
        };
        active_contexts
            .write()
            .unwrap()
            .insert((session.session_id().clone(), "worker".to_owned()), worker_ctx);

        let pm = Arc::new(PluginManager::new(1));
        let reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let cm = PolicyGuardedCodeModeTool::new(
            Arc::downgrade(&pm),
            reg,
            Arc::clone(&session),
            bb,
            active_contexts,
            "planner".to_owned(),
            CodeModeConfig::default(),
        );

        let other_tool_ctx = ToolContext::new(
            session.session_id().clone(),
            AgentId::from_string("other_agent"),
            tmp.path().to_path_buf(),
        );
        let resolved = cm.resolve_plugin_context(&other_tool_ctx);
        assert_eq!(resolved.agent_id, AgentId::from_string("other_agent"));
        assert_eq!(
            resolved.metadata.get("role").and_then(Value::as_str),
            Some("planner")
        );
    }

    #[tokio::test]
    async fn event_enriching_session_observer_receives_redacted_persisted_envelope_and_ignores_dropped_rx() {
        use qioqio_core::{AgentId, DefaultSessionState, InMemoryEventLog};

        let mut profile = ProfileConfig::default();
        profile.plugins.config.m10_safety_guard.redact_secrets_in_output = true;

        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let inner: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::from_string("sess-obs"),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = EventEnrichingSession::new(
            inner,
            &profile,
            "worker",
            vec!["SuperSecretLiteral42".to_owned()],
        )
        .with_event_observer(tx);

        let id1 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "first prompt".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .expect("append first event");

        let id2 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "mock".to_owned(),
                    content: "leaked SuperSecretLiteral42".to_owned(),
                    tool_calls: Vec::new(),
                    usage: qioqio_core::TokenUsage::default(),
                    finish_reason: qioqio_core::FinishReason::Stop,
                },
            ))
            .await
            .expect("append second event");

        let ev1 = rx.recv().await.expect("observer receives event 1");
        assert_eq!(ev1.id, id1);
        assert_eq!(ev1.parent_id, None);

        let ev2 = rx.recv().await.expect("observer receives event 2");
        assert_eq!(ev2.id, id2);
        assert_eq!(ev2.parent_id, Some(id1));
        match ev2.payload {
            EventPayload::ModelResponse { content, .. } => {
                assert!(!content.contains("SuperSecretLiteral42"));
                assert!(content.contains("[REDACTED]"));
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        // Drop receiver and verify append_event continues cleanly without error.
        drop(rx);
        let id3 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "after drop".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .expect("append after receiver dropped must succeed");
        let persisted3 = log.get(&id3).await.expect("get event 3").expect("exists");
        assert_eq!(persisted3.parent_id, Some(id2));
    }
}
