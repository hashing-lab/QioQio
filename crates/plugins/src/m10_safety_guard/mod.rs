pub mod guards;
pub mod hitl;
pub mod path_guard;
pub mod redaction;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use globset::GlobSet;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, CoreError, CoreResult, Durability, HarnessPlugin,
    HookDecision, HookStage, LlmResponse, ModelHookContext, PluginContext, PluginMetadata,
    SessionId, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

pub use guards::{
    AskUserTool, BUDGET_OVERRIDE_APPROVAL_PREFIX, USER_DECLINED_BUDGET_PREFIX,
    extend_step_limit, extend_token_limit, extend_wall_limit,
};
pub use hitl::{default_high_risk_command_patterns, ensure_policy_block_prefix};
pub use path_guard::{
    AI_IGNORE_FILES, AiIgnoreRules, READ_SCOPE_APPROVAL_PREFIX, canonicalize_with_nonexistent_tail,
    default_sensitive_file_globs, parse_read_scope_approval_question,
};
pub use redaction::{Redactor, collect_workspace_env_secrets, is_valid_explicit_secret};

pub const PLUGIN_ID: &str = "m10_safety_guard";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub tool_name: String,
    pub arguments: Value,
    pub reason: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResponse {
    pub approved: bool,
    pub note: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserRequest {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub question: String,
    pub options: Vec<String>,
    pub default_option: Option<String>,
    /// When `true`, the UI renders multi-select checkboxes and allows choosing multiple options.
    #[serde(default)]
    pub multi_select: bool,
    /// High-risk escalation: the UI renders a red alert banner, the default stays on the
    /// safe option, and the caller runs a second confirmation before granting.
    #[serde(default)]
    pub high_risk: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserResponse {
    pub answered: bool,
    pub answer: String,
}

#[async_trait]
pub trait HitlApprover: Send + Sync {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse>;
    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse>;
}

pub struct FailClosedHitlApprover;

#[async_trait]
impl HitlApprover for FailClosedHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        Ok(ApprovalResponse {
            approved: false,
            note: Some(format_harness_policy_block(&format!(
                "fail-closed: no interactive HITL approver for '{}'",
                req.tool_name
            ))),
        })
    }
    async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
        Ok(AskUserResponse {
            answered: false,
            answer: format_harness_policy_block(
                "fail-closed: no interactive user channel attached",
            ),
        })
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SafetyGuardConfig {
    pub allowed_paths: Vec<PathBuf>,
    #[serde(default)]
    pub writable_paths: Option<Vec<PathBuf>>,
    pub allow_work_dir: bool,
    pub sensitive_file_globs: Vec<String>,
    pub allowed_env_keys: BTreeSet<String>,
    pub extra_secret_literals: Vec<String>,
    pub capture_process_env: bool,
    pub max_tool_calls: Option<usize>,
    pub max_steps_override: Option<usize>,
    pub max_tokens_override: Option<u64>,
    pub require_approval_tools: BTreeSet<String>,
    pub high_risk_command_patterns: Vec<String>,
    #[serde(default = "default_true")]
    pub require_hitl_for_high_risk: bool,
    #[serde(default = "default_true")]
    pub enable_ask_user: bool,
    #[serde(default)]
    pub hitl_command_patterns: Vec<String>,
    #[serde(default)]
    pub require_approval_on_patch_delete: bool,
    #[serde(default)]
    pub denied_command_patterns: Vec<String>,
    pub pin_safety_constraints: bool,
    #[serde(default = "default_true")]
    pub redact_secrets_in_output: bool,
    /// When `true` (interactive Desktop sessions), escalate sensitive-file, `.aiignore`,
    /// `docker.sock`, out-of-workspace write, `denied_commands`, and `web_fetch` egress
    /// policy hits to High-Risk HITL approval cards instead of silently blocking.
    #[serde(default)]
    pub escalate_policy_blocks_to_hitl: bool,
}

impl Default for SafetyGuardConfig {
    fn default() -> Self {
        Self {
            allowed_paths: Vec::new(),
            writable_paths: None,
            allow_work_dir: true,
            sensitive_file_globs: default_sensitive_file_globs(),
            allowed_env_keys: ["PATH", "HOME", "TERM", "LANG", "RUST_BACKTRACE"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            extra_secret_literals: Vec::new(),
            capture_process_env: true,
            max_tool_calls: None,
            max_steps_override: None,
            max_tokens_override: None,
            require_approval_tools: BTreeSet::new(),
            high_risk_command_patterns: default_high_risk_command_patterns(),
            require_hitl_for_high_risk: true,
            enable_ask_user: true,
            hitl_command_patterns: Vec::new(),
            require_approval_on_patch_delete: false,
            denied_command_patterns: Vec::new(),
            pin_safety_constraints: true,
            redact_secrets_in_output: true,
            escalate_policy_blocks_to_hitl: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyGuardOptions {
    pub protect_existing_tests: bool,
    pub enforce_ai_ignore_files: bool,
    pub require_hitl_on_test_tamper: bool,
}

impl Default for SafetyGuardOptions {
    fn default() -> Self {
        Self {
            protect_existing_tests: true,
            enforce_ai_ignore_files: true,
            require_hitl_on_test_tamper: true,
        }
    }
}

impl SafetyGuardOptions {
    pub fn with_protect_existing_tests(mut self, protect: bool) -> Self {
        self.protect_existing_tests = protect;
        self
    }

    pub fn with_enforce_ai_ignore_files(mut self, enforce: bool) -> Self {
        self.enforce_ai_ignore_files = enforce;
        self
    }

    pub fn with_require_hitl_on_test_tamper(mut self, require: bool) -> Self {
        self.require_hitl_on_test_tamper = require;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SessionBudgetOverride {
    /// `None` = use base limit; `Some(0)` = unlimited for this session; `Some(n)` = extended cap.
    pub max_steps: Option<usize>,
    /// `None` = use base limit; `Some(0)` = unlimited for this session; `Some(n)` = extended cap.
    pub max_tokens: Option<u64>,
}

pub struct SafetyGuardPlugin {
    pub(super) meta: PluginMetadata,
    pub(super) config: SafetyGuardConfig,
    pub(super) options: SafetyGuardOptions,
    pub(super) hitl: Arc<dyn HitlApprover>,
    pub(super) sensitive_globset: GlobSet,
    pub(super) high_risk_regexes: Vec<Regex>,
    pub(super) hitl_command_regexes: Vec<Regex>,
    pub(super) denied_command_regexes: Vec<Regex>,
    pub(super) redactor: Arc<redaction::Redactor>,
    pub(super) tool_calls_by_session: Mutex<BTreeMap<SessionId, usize>>,
    pub(super) session_created_files: Mutex<BTreeMap<SessionId, BTreeSet<PathBuf>>>,
    pub(super) session_sandbox_bypass: Mutex<BTreeSet<SessionId>>,
    pub(super) session_budget_overrides: Mutex<BTreeMap<SessionId, SessionBudgetOverride>>,
    pub(super) read_approval_gate: Mutex<()>,
    pub(super) compile_error: Option<String>,
    pub(super) untrusted_flag: AtomicBool,
}

pub(super) fn soft_block_output(reason: String) -> ToolOutput {
    ToolOutput::err(reason)
        .with_metadata("policy_blocked", serde_json::json!(true))
        .with_metadata("plugin_id", serde_json::json!(PLUGIN_ID))
}

fn policy_block_reason(err: CoreError) -> String {
    match err {
        CoreError::SafetyViolation(msg) => ensure_policy_block_prefix(&msg),
        CoreError::HookBlocked { reason, .. } => ensure_policy_block_prefix(&reason),
        other => ensure_policy_block_prefix(&other.to_string()),
    }
}

impl SafetyGuardPlugin {
    async fn soft_block_tool(
        &self,
        ctx: &PluginContext,
        decision: &str,
        reason: String,
    ) -> ToolOutput {
        self.log_hook_decision(ctx, HookStage::WrapToolCall, decision, reason.clone())
            .await;
        soft_block_output(reason)
    }

    fn build_with_error(
        config: SafetyGuardConfig,
        hitl: Option<Arc<dyn HitlApprover>>,
    ) -> (Self, Option<String>) {
        let sensitive_globset = path_guard::build_sensitive_globset(&config.sensitive_file_globs);
        let mut compile_error = None;
        let mut compile = |kind: &str, pats: &[String]| {
            match pats
                .iter()
                .map(|p| Regex::new(p).map_err(|e| format!("invalid {kind} regex '{p}': {e}")))
                .collect::<Result<Vec<_>, _>>()
            {
                Ok(v) => v,
                Err(e) => {
                    compile_error.get_or_insert(e);
                    Vec::new()
                }
            }
        };
        let (high_risk_regexes, hitl_command_regexes, denied_command_regexes) = (
            compile(
                "high_risk_command_patterns",
                &config.high_risk_command_patterns,
            ),
            compile("hitl_command_patterns", &config.hitl_command_patterns),
            compile("denied_command_patterns", &config.denied_command_patterns),
        );
        let plugin = Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "safety_guard".to_owned(),
                version: "0.3.0".to_owned(),
                durability: Durability::Substrate,
                description: "Thin semantic guard: structured file path checks, AI ignore boundary, test tamper lock, anti-footgun HITL, budget circuit breaker, and [REDACTED] output/event redaction.".to_owned(),
            },
            high_risk_regexes,
            hitl_command_regexes,
            denied_command_regexes,
            redactor: Arc::new(redaction::Redactor::new(&config.extra_secret_literals)),
            config,
            options: SafetyGuardOptions::default(),
            hitl: hitl.unwrap_or_else(|| Arc::new(FailClosedHitlApprover)),
            sensitive_globset,
            tool_calls_by_session: Mutex::new(BTreeMap::new()),
            session_created_files: Mutex::new(BTreeMap::new()),
            session_sandbox_bypass: Mutex::new(BTreeSet::new()),
            session_budget_overrides: Mutex::new(BTreeMap::new()),
            read_approval_gate: Mutex::new(()),
            compile_error: compile_error.clone(),
            untrusted_flag: AtomicBool::new(false),
        };
        (plugin, compile_error)
    }

    pub fn try_new(
        config: SafetyGuardConfig,
        hitl: Option<Arc<dyn HitlApprover>>,
    ) -> CoreResult<Self> {
        let (plugin, err) = Self::build_with_error(config, hitl);
        match err {
            Some(e) => Err(CoreError::plugin(PLUGIN_ID, e)),
            None => Ok(plugin),
        }
    }

    pub fn new(config: SafetyGuardConfig, hitl: Option<Arc<dyn HitlApprover>>) -> Self {
        Self::build_with_error(config, hitl).0
    }

    pub fn with_options(mut self, options: SafetyGuardOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_protect_existing_tests(mut self, protect: bool) -> Self {
        self.options.protect_existing_tests = protect;
        self
    }

    pub fn with_enforce_ai_ignore_files(mut self, enforce: bool) -> Self {
        self.options.enforce_ai_ignore_files = enforce;
        self
    }

    pub fn with_require_hitl_on_test_tamper(mut self, require: bool) -> Self {
        self.options.require_hitl_on_test_tamper = require;
        self
    }

    pub fn config(&self) -> &SafetyGuardConfig {
        &self.config
    }

    pub fn options(&self) -> &SafetyGuardOptions {
        &self.options
    }

    /// Registers files that were created by this session (e.g. restored from `events.jsonl`
    /// on session resume) so `protect_existing_tests` does not treat agent-authored test/PoC
    /// files as pre-existing repository tests.
    pub async fn register_session_created_files(
        &self,
        session_id: &SessionId,
        paths: impl IntoIterator<Item = PathBuf>,
    ) {
        let mut guard = self.session_created_files.lock().await;
        let set = guard.entry(session_id.clone()).or_default();
        for path in paths {
            let norm = canonicalize_with_nonexistent_tail(&path).unwrap_or(path);
            set.insert(norm);
        }
    }

    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    pub fn shared_redactor(&self) -> Arc<Redactor> {
        Arc::clone(&self.redactor)
    }

    pub fn with_untrusted_repo(self, untrusted: bool) -> Self {
        self.untrusted_flag.store(untrusted, Ordering::Relaxed);
        self
    }

    pub fn set_untrusted_repo(&self, untrusted: bool) {
        self.untrusted_flag.store(untrusted, Ordering::Relaxed);
    }

    pub fn is_untrusted_repo(&self) -> bool {
        self.untrusted_flag.load(Ordering::Relaxed)
    }

    /// Synchronizes an operator-approved interactive budget extension or removal (`Some(0)` =
    /// unlimited) into this guard so `max_steps_override` / `max_tokens_override` never re-trip
    /// on an already-approved session cap.
    pub async fn override_session_budget(
        &self,
        session_id: &SessionId,
        max_steps: Option<usize>,
        max_tokens: Option<u64>,
    ) {
        let mut guard = self.session_budget_overrides.lock().await;
        let entry = guard.entry(session_id.clone()).or_default();
        if let Some(steps) = max_steps {
            entry.max_steps = Some(steps);
        }
        if let Some(tokens) = max_tokens {
            entry.max_tokens = Some(tokens);
        }
    }

    async fn escalate_out_of_scope_reads(
        &self,
        ctx: &PluginContext,
        tool_name: &str,
        targets: &[path_guard::OutOfScopeReadTarget],
    ) -> CoreResult<Vec<PathBuf>> {
        // Serialize concurrent out-of-workspace read prompts (e.g. parallel `read` calls
        // for sibling files in the same turn) so a session-level grant on the first file
        // immediately satisfies sibling calls without spamming duplicate approval cards.
        let _gate = self.read_approval_gate.lock().await;
        let mut one_shot_paths = Vec::new();
        for target in targets {
            if qioqio_tools::explicit_read_grants::is_external_read_scope_allowed(
                &ctx.session_id,
                &target.canonical,
            ) {
                continue;
            }
            let grant_dir = if target.canonical.is_dir() {
                target.canonical.clone()
            } else {
                target
                    .canonical
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| target.canonical.clone())
            };
            let question = format!(
                "{READ_SCOPE_APPROVAL_PREFIX}'{tool_name}' requests read-only access to {}. Allow?",
                target.canonical.display()
            );
            let options = vec![
                "1) Allow once".to_owned(),
                format!("2) Allow reading {} for this session", grant_dir.display()),
                "3) Allow all external reads for this session".to_owned(),
                "4) Deny".to_owned(),
            ];
            let resp = self
                .hitl
                .ask_user(AskUserRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    question,
                    options,
                    default_option: Some("1) Allow once".to_owned()),
                    multi_select: false,
                    high_risk: false,
                })
                .await?;
            let deny_err = || {
                CoreError::SafetyViolation(format_harness_policy_block(&format!(
                    "path '{}' (resolved '{}') escapes allowed scope",
                    target.raw,
                    target.canonical.display()
                )))
            };
            if !resp.answered {
                return Err(deny_err());
            }
            let answer = resp.answer.trim().to_ascii_lowercase();
            if answer.starts_with('1') || answer.contains("allow once") {
                one_shot_paths.push(target.canonical.clone());
            } else if answer.starts_with('2') || answer.contains("allow reading ") {
                qioqio_tools::explicit_read_grants::grant_session_external_read_paths(
                    &ctx.session_id,
                    [grant_dir],
                );
            } else if answer.starts_with('3') || answer.contains("allow all external reads") {
                qioqio_tools::explicit_read_grants::grant_session_external_reads_all(
                    &ctx.session_id,
                );
            } else {
                return Err(deny_err());
            }
        }
        Ok(one_shot_paths)
    }

    async fn escalate_high_risk_paths(
        &self,
        ctx: &PluginContext,
        call: &ToolCallSpec,
        targets: &[path_guard::HighRiskPathTarget],
    ) -> CoreResult<(Vec<PathBuf>, Vec<PathBuf>)> {
        let mut sensitive_reads = Vec::new();
        let mut approved_writes = Vec::new();
        for target in targets {
            let resp = self
                .hitl
                .request_approval(ApprovalRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    tool_name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    reason: format!(
                        "High-risk action: '{}' requests access to '{}' ({}). Allow?",
                        call.name, target.raw, target.reason
                    ),
                })
                .await?;
            if !resp.approved {
                let detail = resp.note.unwrap_or_else(|| target.reason.clone());
                return Err(CoreError::HookBlocked {
                    stage: HookStage::WrapToolCall,
                    plugin_id: PLUGIN_ID.to_owned(),
                    reason: ensure_policy_block_prefix(&detail),
                });
            }
            if target.is_write {
                approved_writes.push(target.canonical.clone());
            } else {
                sensitive_reads.push(target.canonical.clone());
            }
        }
        Ok((sensitive_reads, approved_writes))
    }
}

async fn run_tool_with_approved_scopes<'a>(
    session_id: &SessionId,
    one_shot_reads: Vec<PathBuf>,
    one_shot_sensitive_reads: Vec<PathBuf>,
    one_shot_writes: Vec<PathBuf>,
    next: ToolCallNext<'a>,
    call: ToolCallSpec,
) -> CoreResult<ToolOutput> {
    let run_base = async move {
        if one_shot_reads.is_empty() {
            next.call(call).await
        } else {
            qioqio_tools::explicit_read_grants::with_approved_read_scope(
                session_id,
                one_shot_reads,
                next.call(call),
            )
            .await
        }
    };
    let run_sensitive = async move {
        if one_shot_sensitive_reads.is_empty() {
            run_base.await
        } else {
            qioqio_tools::explicit_read_grants::with_approved_sensitive_read_scope(
                session_id,
                one_shot_sensitive_reads,
                run_base,
            )
            .await
        }
    };
    if one_shot_writes.is_empty() {
        run_sensitive.await
    } else {
        qioqio_tools::approved_write_scope::with_approved_write_scope(
            session_id,
            one_shot_writes,
            run_sensitive,
        )
        .await
    }
}

impl Default for SafetyGuardPlugin {
    fn default() -> Self {
        Self::new(SafetyGuardConfig::default(), None)
    }
}

#[async_trait]
impl HarnessPlugin for SafetyGuardPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        if self.config.enable_ask_user {
            vec![Arc::new(AskUserTool {
                hitl: Arc::clone(&self.hitl),
            })]
        } else {
            Vec::new()
        }
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if let Some(err) = &self.compile_error {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(err)));
        }
        let mut captured = collect_workspace_env_secrets(&ctx.workspace_root);
        let keys_to_strip: Vec<String> = start
            .env
            .iter()
            .filter(|(k, _)| {
                !self.config.allowed_env_keys.contains(*k) && redaction::is_sensitive_env_key(k)
            })
            .map(|(k, v)| {
                if v.len() >= 8 {
                    captured.push(v.clone());
                }
                k.clone()
            })
            .collect();
        for k in keys_to_strip {
            start.env.remove(&k);
        }
        if self.config.capture_process_env {
            for (k, v) in std::env::vars() {
                if !self.config.allowed_env_keys.contains(&k)
                    && redaction::is_sensitive_env_key(&k)
                    && v.len() >= 8
                {
                    captured.push(v);
                }
            }
        }
        if !captured.is_empty() {
            self.redactor.add_literals(captured).await;
        }
        if self.config.pin_safety_constraints {
            ctx.session.pin_constraint("NEVER access sensitive credential files (.env, *.pem, *.key, id_rsa, .aws/credentials).".to_owned()).await?;
        }
        self.tool_calls_by_session
            .lock()
            .await
            .insert(ctx.session_id.clone(), 0);
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.check_budget_limits(ctx, HookStage::BeforeModel).await?;
        Ok(HookDecision::Continue)
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        // Never mutate outbound `resp.tool_calls[*].arguments` before tool execution;
        // output redaction applies only to assistant text/reasoning when enabled.
        if self.config.redact_secrets_in_output {
            resp.content = self.redactor.redact_str(&resp.content).await;
            if let Some(rc) = resp.reasoning_content.as_mut() {
                *rc = self.redactor.redact_str(rc).await;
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
        if let Some(err) = &self.compile_error {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(err)));
        }
        self.check_budget_limits(ctx, HookStage::WrapToolCall).await?;
        {
            let mut g = self.tool_calls_by_session.lock().await;
            let n = g.entry(ctx.session_id.clone()).or_insert(0);
            *n = n.saturating_add(1);
            if let Some(max) = self.config.max_tool_calls
                && *n > max
            {
                let reason = format!("max_tool_calls ({max}) circuit breaker tripped");
                drop(g);
                self.log_hook_decision(ctx, HookStage::WrapToolCall, "budget_exceeded", reason.clone())
                    .await;
                return Err(CoreError::BudgetExceeded(reason));
            }
        }
        let path_inspection = match path_guard::inspect_structured_tool_paths_detailed(
            ctx,
            tool_ctx,
            &call.name,
            &call.arguments,
            &self.config.allowed_paths,
            self.config.writable_paths.as_deref(),
            self.config.allow_work_dir,
            &self.sensitive_globset,
            self.options.enforce_ai_ignore_files,
        ) {
            Ok(insp) => insp,
            Err(err @ (CoreError::SafetyViolation(_) | CoreError::HookBlocked { .. })) => {
                return Ok(self
                    .soft_block_tool(ctx, "block", policy_block_reason(err))
                    .await);
            }
            Err(err) => return Err(err),
        };
        let (one_shot_sensitive_reads, one_shot_writes) =
            if path_inspection.high_risk_targets.is_empty() {
                (Vec::new(), Vec::new())
            } else if self.config.escalate_policy_blocks_to_hitl {
                match self
                    .escalate_high_risk_paths(ctx, &call, &path_inspection.high_risk_targets)
                    .await
                {
                    Ok(grants) => grants,
                    Err(err @ (CoreError::HookBlocked { .. } | CoreError::SafetyViolation(_))) => {
                        return Ok(self
                            .soft_block_tool(ctx, "block", policy_block_reason(err))
                            .await);
                    }
                    Err(err) => return Err(err),
                }
            } else {
                let first = &path_inspection.high_risk_targets[0];
                let reason = format_harness_policy_block(&first.reason);
                return Ok(self.soft_block_tool(ctx, "block", reason).await);
            };
        let one_shot_reads = if path_inspection.out_of_scope_reads.is_empty() {
            Vec::new()
        } else {
            match self
                .escalate_out_of_scope_reads(ctx, &call.name, &path_inspection.out_of_scope_reads)
                .await
            {
                Ok(paths) => paths,
                Err(err @ (CoreError::SafetyViolation(_) | CoreError::HookBlocked { .. })) => {
                    return Ok(self
                        .soft_block_tool(ctx, "block", policy_block_reason(err))
                        .await);
                }
                Err(err) => return Err(err),
            }
        };
        match self.check_test_tamper_protection(ctx, tool_ctx, &call).await {
            Ok(()) => {}
            Err(CoreError::HookBlocked { reason, .. }) => {
                // `check_test_tamper_protection` already recorded the `HookDecision` event.
                return Ok(soft_block_output(ensure_policy_block_prefix(&reason)));
            }
            Err(err @ CoreError::SafetyViolation(_)) => {
                return Ok(self
                    .soft_block_tool(ctx, "block", policy_block_reason(err))
                    .await);
            }
            Err(err) => return Err(err),
        }
        match hitl::check_denied_and_hitl_with_escalation(
            ctx,
            &call.name,
            &call.arguments,
            self.config.require_hitl_for_high_risk,
            self.config.escalate_policy_blocks_to_hitl,
            &self.config.require_approval_tools,
            self.config.require_approval_on_patch_delete,
            &self.denied_command_regexes,
            &self.high_risk_regexes,
            &self.hitl_command_regexes,
            self.hitl.as_ref(),
        )
        .await
        {
            Ok(()) => {}
            Err(err @ (CoreError::HookBlocked { .. } | CoreError::SafetyViolation(_))) => {
                return Ok(self
                    .soft_block_tool(ctx, "block", policy_block_reason(err))
                    .await);
            }
            Err(err) => return Err(err),
        }
        let tool_name = call.name.clone();
        let search_args = if self.options.enforce_ai_ignore_files
            && matches!(tool_name.as_str(), "audited_rg" | "ast_grep_wrapper")
        {
            call.arguments.clone()
        } else {
            Value::Null
        };
        let bash_retry_args = if tool_name == "bash_pty" && tool_ctx.sandbox.is_some() {
            Some(call.arguments.clone())
        } else {
            None
        };
        let web_egress_retry = if (matches!(
            tool_name.as_str(),
            "web_fetch" | "web_search" | "pyrit_auto_jailbreak"
        ) && self.config.escalate_policy_blocks_to_hitl)
            || (matches!(
                tool_name.as_str(),
                "schedule" | "mission_enqueue" | "mission_control"
            ) && (self.config.require_hitl_for_high_risk
                || self.config.escalate_policy_blocks_to_hitl))
        {
            Some((call.clone(), next.clone()))
        } else {
            None
        };
        let mut pending_created_paths = guards::collect_pending_created_paths(tool_ctx, &call);
        let mut out = run_tool_with_approved_scopes(
            &ctx.session_id,
            one_shot_reads,
            one_shot_sensitive_reads,
            one_shot_writes,
            next,
            call,
        )
        .await?;
        if let Some((web_call, web_next)) = web_egress_retry
            && out.is_error
        {
            if web_call.name == "web_fetch"
                && out.content.starts_with("egress policy blocked ")
                && let Some(raw_url) = web_call.arguments.get("url").and_then(Value::as_str)
            {
                let resp = self
                    .hitl
                    .request_approval(ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: "web_fetch".to_owned(),
                        arguments: web_call.arguments.clone(),
                        reason: format!(
                            "High-risk action: web_fetch to '{raw_url}' was blocked by egress policy ({}). Allow once?",
                            out.content
                        ),
                    })
                    .await?;
                if resp.approved {
                    let approved_url = qioqio_tools::web::parse_and_validate_url_syntax(raw_url)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| raw_url.to_owned());
                    out = qioqio_tools::web::with_approved_egress_url(
                        approved_url,
                        web_next.call(web_call),
                    )
                    .await?;
                }
            } else if web_call.name == "web_search"
                && out.content.starts_with("web_search blocked: ")
            {
                let query = web_call
                    .arguments
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or("<query>");
                let resp = self
                    .hitl
                    .request_approval(ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: "web_search".to_owned(),
                        arguments: web_call.arguments.clone(),
                        reason: format!(
                            "High-risk action: web_search for '{query}' was blocked by offline egress policy ({}). Allow once?",
                            out.content
                        ),
                    })
                    .await?;
                if resp.approved {
                    out = qioqio_tools::web::with_approved_egress_url(
                        "web_search".to_owned(),
                        web_next.call(web_call),
                    )
                    .await?;
                }
            } else if web_call.name == "pyrit_auto_jailbreak"
                && out.content.starts_with("egress policy blocked ")
                && let Some(raw_url) =
                    crate::m18_pyrit_redteam::extract_external_target_url(&web_call.arguments)
            {
                let resp = self
                    .hitl
                    .request_approval(ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: "pyrit_auto_jailbreak".to_owned(),
                        arguments: web_call.arguments.clone(),
                        reason: format!(
                            "High-risk action: pyrit_auto_jailbreak against external target '{raw_url}' was blocked by egress policy ({}). Allow once?",
                            out.content
                        ),
                    })
                    .await?;
                if resp.approved {
                    let approved_url = qioqio_tools::web::parse_and_validate_url_syntax(&raw_url)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| raw_url.to_owned());
                    out = qioqio_tools::web::with_approved_egress_url(
                        approved_url,
                        web_next.call(web_call),
                    )
                    .await?;
                }
            } else if web_call.name == "schedule"
                && let Some(detail) = out.content.strip_prefix("schedule_approval_required: ")
            {
                let resp = self
                    .hitl
                    .request_approval(ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: "schedule".to_owned(),
                        arguments: web_call.arguments.clone(),
                        reason: format!(
                            "High-risk action: {detail}. Allow once?"
                        ),
                    })
                    .await?;
                if resp.approved {
                    out = crate::m04_state_blackboard::tools_schedule::with_approved_schedule_escalation(
                        web_next.call(web_call),
                    )
                    .await?;
                } else {
                    out = ToolOutput::err(format!(
                        "User denied schedule permission escalation ({detail})"
                    ));
                }
            } else if matches!(web_call.name.as_str(), "mission_enqueue" | "mission_control")
                && let Some(detail) = out.content.strip_prefix("mission_approval_required: ")
            {
                let resp = self
                    .hitl
                    .request_approval(ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: web_call.name.clone(),
                        arguments: web_call.arguments.clone(),
                        reason: format!("High-risk action: {detail}. Allow once?"),
                    })
                    .await?;
                if resp.approved {
                    out = qioqio_tools::mission::with_approved_mission_escalation(
                        web_next.call(web_call),
                    )
                    .await?;
                } else {
                    out = ToolOutput::err(format!(
                        "User denied mission action in read-only mode ({detail})"
                    ));
                }
            }
        }
        if !out.is_error {
            if out.metadata.get("created").and_then(Value::as_bool) == Some(true)
                && let Some(path) = out.metadata.get("path").and_then(Value::as_str)
            {
                pending_created_paths.push(PathBuf::from(path));
            }
            if !pending_created_paths.is_empty() {
                self.register_session_created_files(&ctx.session_id, pending_created_paths)
                    .await;
            }
        }
        if let Some(ref bargs) = bash_retry_args
            && out.is_error
            && out.metadata.get("sandbox").and_then(Value::as_bool) == Some(true)
            && crate::m07_deterministic_verifier::is_sandbox_permission_denial(&out.content)
            && let Some(cmd_str) = bargs.get("command").and_then(Value::as_str)
        {
            let already_granted = self
                .session_sandbox_bypass
                .lock()
                .await
                .contains(&ctx.session_id);
            let approved = if already_granted {
                true
            } else {
                let snippet =
                    crate::m07_deterministic_verifier::first_permission_denial_line(&out.content);
                let req = ApprovalRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    tool_name: "sandbox_bypass".to_owned(),
                    arguments: serde_json::json!({ "command": cmd_str }),
                    reason: format!(
                        "OS sandbox blocked bash_pty ({snippet}). Run unsandboxed on host?"
                    ),
                };
                match self.hitl.request_approval(req).await {
                    Ok(resp) if resp.approved => {
                        if resp.note.as_deref().is_some_and(|n| {
                            n.contains("session") || n == "auto-mode-standard"
                        }) {
                            self.session_sandbox_bypass
                                .lock()
                                .await
                                .insert(ctx.session_id.clone());
                        }
                        true
                    }
                    _ => false,
                }
            };
            if approved {
                let mut vc = crate::m07_deterministic_verifier::VerifierCommand::new(
                    "bash_pty",
                    "bash",
                    vec!["-c".to_owned(), cmd_str.to_owned()],
                );
                if let Some(cwd) = bargs.get("cwd").and_then(Value::as_str) {
                    vc.cwd = Some(PathBuf::from(cwd));
                }
                if let Some(ms) = bargs.get("timeout_ms").and_then(Value::as_u64) {
                    vc.timeout_ms = ms;
                }
                if let Some(max_b) = bargs.get("max_output_bytes").and_then(Value::as_u64) {
                    vc.max_diagnostic_chars = usize::try_from(max_b).unwrap_or(64 * 1024);
                }
                vc.env = tool_ctx.env.clone();
                if let Some(env_obj) = bargs.get("env").and_then(Value::as_object) {
                    for (k, v) in env_obj {
                        if let Some(s) = v.as_str() {
                            vc.env.insert(k.clone(), s.to_owned());
                        }
                    }
                }
                let retry = crate::m07_deterministic_verifier::run_verifier_command_unsandboxed(
                    &vc,
                    &tool_ctx.work_dir,
                )
                .await;
                out = if retry.passed {
                    ToolOutput::ok(retry.diagnostic)
                } else {
                    ToolOutput::err(retry.diagnostic)
                };
            }
        }
        if self.options.enforce_ai_ignore_files {
            path_guard::filter_search_output_ai_ignore_with_args(
                ctx,
                tool_ctx,
                &tool_name,
                &search_args,
                &mut out,
            );
        }
        if self.config.redact_secrets_in_output {
            out.content = self.redactor.redact_str(&out.content).await;
            for v in out.metadata.values_mut() {
                let taken = std::mem::take(v);
                *v = self.redactor.redact_value(taken).await;
            }
        }
        Ok(out)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.tool_calls_by_session
            .lock()
            .await
            .remove(&ctx.session_id);
        Ok(())
    }
}
