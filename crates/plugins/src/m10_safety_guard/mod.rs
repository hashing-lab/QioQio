pub mod hitl;
pub mod path_guard;
pub mod redaction;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use globset::GlobSet;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, BlackboardEntry, BlackboardEntryKind,
    BlackboardLayer, CoreError, CoreResult, Durability, EventEnvelope, EventPayload, HarnessPlugin,
    HookDecision, HookStage, LlmResponse, ModelHookContext, PluginContext, PluginMetadata,
    SessionId, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use qioqio_tools::test_guard::{TestTamperFinding, detect_tool_test_tampering};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

pub use hitl::{default_high_risk_command_patterns, ensure_policy_block_prefix};
pub use path_guard::{
    AI_IGNORE_FILES, AiIgnoreRules, canonicalize_with_nonexistent_tail,
    default_sensitive_file_globs,
};
pub use redaction::{Redactor, collect_workspace_env_secrets};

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

pub struct SafetyGuardPlugin {
    meta: PluginMetadata,
    config: SafetyGuardConfig,
    options: SafetyGuardOptions,
    hitl: Arc<dyn HitlApprover>,
    sensitive_globset: GlobSet,
    high_risk_regexes: Vec<Regex>,
    hitl_command_regexes: Vec<Regex>,
    denied_command_regexes: Vec<Regex>,
    redactor: redaction::Redactor,
    tool_calls_by_session: Mutex<BTreeMap<SessionId, usize>>,
    compile_error: Option<String>,
}

impl SafetyGuardPlugin {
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
            redactor: redaction::Redactor::new(&config.extra_secret_literals),
            config,
            options: SafetyGuardOptions::default(),
            hitl: hitl.unwrap_or_else(|| Arc::new(FailClosedHitlApprover)),
            sensitive_globset,
            tool_calls_by_session: Mutex::new(BTreeMap::new()),
            compile_error: compile_error.clone(),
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

    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    async fn log_hook_decision(
        &self,
        ctx: &PluginContext,
        stage: HookStage,
        decision: &str,
        reason: String,
    ) {
        let _ = ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                ctx.executor_kind.clone(),
                EventPayload::HookDecision {
                    stage,
                    plugin_id: PLUGIN_ID.to_owned(),
                    decision: decision.to_owned(),
                    reason: Some(reason),
                },
            ))
            .await;
    }

    async fn check_budget_limits(&self, ctx: &PluginContext, stage: HookStage) -> CoreResult<()> {
        let (limits, usage) = (
            ctx.session.budget_limits().await,
            ctx.session.budget_usage().await,
        );
        let max_steps = match (limits.max_steps, self.config.max_steps_override) {
            (0, Some(o)) => o,
            (l, Some(o)) => l.min(o),
            (l, None) => l,
        };
        if max_steps > 0 && usage.steps >= max_steps {
            let reason = format!("budget exceeded: steps {} >= limit {max_steps}", usage.steps);
            self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                .await;
            return Err(CoreError::BudgetExceeded(reason));
        }
        let max_tokens = match (limits.max_tokens, self.config.max_tokens_override) {
            (0, Some(o)) => o,
            (l, Some(o)) => l.min(o),
            (l, None) => l,
        };
        if max_tokens > 0 && usage.total_tokens >= max_tokens {
            let reason = format!(
                "budget exceeded: tokens {} >= limit {max_tokens}",
                usage.total_tokens
            );
            self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                .await;
            return Err(CoreError::BudgetExceeded(reason));
        }
        Ok(())
    }

    async fn check_test_tamper_protection(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: &ToolCallSpec,
    ) -> CoreResult<()> {
        let protect = ctx
            .metadata
            .get("protect_existing_tests")
            .and_then(Value::as_bool)
            .unwrap_or(self.options.protect_existing_tests);
        if !protect || !path_guard::WRITE_FILE_TOOLS.contains(&call.name.as_str()) {
            return Ok(());
        }

        let canon_wd = canonicalize_with_nonexistent_tail(&tool_ctx.work_dir).ok();
        let canon_ws = canonicalize_with_nonexistent_tail(&ctx.workspace_root).ok();
        let read_existing = |raw_path: &str| -> Option<String> {
            let p = Path::new(raw_path);
            for (base, canon_base) in [
                (&tool_ctx.work_dir, canon_wd.as_deref()),
                (&ctx.workspace_root, canon_ws.as_deref()),
            ] {
                let candidate = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                };
                let Ok(canon) = canonicalize_with_nonexistent_tail(&candidate) else {
                    continue;
                };
                if let Some(cb) = canon_base
                    && canon.starts_with(cb)
                    && canon.is_file()
                    && let Ok(text) = std::fs::read_to_string(&canon)
                {
                    return Some(text);
                }
            }
            None
        };

        let mut findings: Vec<TestTamperFinding> =
            detect_tool_test_tampering(&call.name, &call.arguments, read_existing).map_err(
                |e| {
                    CoreError::SafetyViolation(format_harness_policy_block(&format!(
                        "test tamper check failed: {e}"
                    )))
                },
            )?;

        if call.name == "apply_patch" {
            findings.retain(|f| {
                tool_ctx.work_dir.join(&f.path).exists()
                    || ctx.workspace_root.join(&f.path).exists()
            });
        }

        if findings.is_empty() {
            return Ok(());
        }

        let summary = findings
            .iter()
            .map(|f| f.summary.as_str())
            .collect::<Vec<_>>()
            .join("; ");

        let (approved, blocked, hitl_note) = if self.options.require_hitl_on_test_tamper {
            let resp = self
                .hitl
                .request_approval(ApprovalRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    tool_name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    reason: format!(
                        "protect_existing_tests: {} assertion tamper finding(s) on '{}': {}",
                        findings.len(),
                        call.name,
                        summary
                    ),
                })
                .await?;
            (resp.approved, !resp.approved, resp.note)
        } else {
            (false, false, None)
        };

        let tamper_key = format!(
            "safety/test_tamper/{}/{}",
            ctx.session_id.as_str(),
            call.call_id.as_str()
        );
        let payload = json!({
            "session_id": ctx.session_id.as_str(),
            "agent_id": ctx.agent_id.as_str(),
            "tool_name": call.name,
            "findings": findings,
            "summary": summary,
            "hitl_approved": approved,
            "blocked": blocked,
            "timestamp": Utc::now().to_rfc3339(),
        });
        ctx.blackboard
            .write(BlackboardEntry::new(
                tamper_key,
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                payload,
                ctx.agent_id.clone(),
            ))
            .await?;

        let decision = if approved {
            "hitl_approved"
        } else if blocked {
            "block"
        } else {
            "flag_test_tamper"
        };
        self.log_hook_decision(
            ctx,
            HookStage::WrapToolCall,
            decision,
            format!("protect_existing_tests ({call_name}): {summary}", call_name = call.name),
        )
        .await;

        if blocked {
            let detail = hitl_note.unwrap_or_else(|| {
                format!(
                    "existing test assertion tampering detected in '{}': {}",
                    call.name, summary
                )
            });
            return Err(CoreError::HookBlocked {
                stage: HookStage::WrapToolCall,
                plugin_id: PLUGIN_ID.to_owned(),
                reason: ensure_policy_block_prefix(&detail),
            });
        }

        Ok(())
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
        resp.content = self.redactor.redact_str(&resp.content).await;
        if let Some(rc) = resp.reasoning_content.as_mut() {
            *rc = self.redactor.redact_str(rc).await;
        }
        for tc in &mut resp.tool_calls {
            let args = std::mem::take(&mut tc.arguments);
            tc.arguments = self.redactor.redact_value(args).await;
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
        if let Err(err) = path_guard::check_structured_tool_paths_with_options(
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
            self.log_hook_decision(ctx, HookStage::WrapToolCall, "safety_violation", err.to_string())
                .await;
            return Err(err);
        }
        self.check_test_tamper_protection(ctx, tool_ctx, &call).await?;
        if let Err(err) = hitl::check_denied_and_hitl(
            ctx,
            &call.name,
            &call.arguments,
            self.config.require_hitl_for_high_risk,
            &self.config.require_approval_tools,
            self.config.require_approval_on_patch_delete,
            &self.denied_command_regexes,
            &self.high_risk_regexes,
            &self.hitl_command_regexes,
            self.hitl.as_ref(),
        )
        .await
        {
            self.log_hook_decision(ctx, HookStage::WrapToolCall, "block", err.to_string())
                .await;
            return Err(err);
        }
        let tool_name = call.name.clone();
        let search_args = if self.options.enforce_ai_ignore_files
            && matches!(tool_name.as_str(), "audited_rg" | "ast_grep_wrapper")
        {
            call.arguments.clone()
        } else {
            Value::Null
        };
        let mut out = next.call(call).await?;
        if self.options.enforce_ai_ignore_files {
            path_guard::filter_search_output_ai_ignore_with_args(
                ctx,
                tool_ctx,
                &tool_name,
                &search_args,
                &mut out,
            );
        }
        out.content = self.redactor.redact_str(&out.content).await;
        for v in out.metadata.values_mut() {
            let taken = std::mem::take(v);
            *v = self.redactor.redact_value(taken).await;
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

pub struct AskUserTool {
    hitl: Arc<dyn HitlApprover>,
}

#[async_trait]
impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({
            "question": {"type": "string"}, "options": {"type": "array", "items": {"type": "string"}}, "default_option": {"type": "string"}
        }));
        s.insert("required".to_owned(), json!(["question"]));
        ToolSpec::new(
            "ask_user",
            "Requests interactive clarification or confirmation from the human operator via HitlApprover.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["hitl".to_owned(), "safety".to_owned()])
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let question = args
            .get("question")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("ask_user", "missing required string 'question'"))?
            .to_owned();
        let options = args
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let default_option = args
            .get("default_option")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let resp = self
            .hitl
            .ask_user(AskUserRequest {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                question,
                options,
                default_option,
            })
            .await?;
        if !resp.answered {
            return Err(CoreError::HookBlocked {
                stage: HookStage::WrapToolCall,
                plugin_id: PLUGIN_ID.to_owned(),
                reason: ensure_policy_block_prefix(&resp.answer),
            });
        }
        Ok(ToolOutput::ok(resp.answer))
    }
}
