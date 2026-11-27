use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, CoreError, CoreResult, Durability, EventEnvelope, EventPayload,
    ExecRequest, HarnessPlugin, HookDecision, PluginContext, PluginMetadata, SandboxHandle,
    SandboxProvider, SessionId, StopContext, Tool, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput, ToolSpec,
};
use qioqio_sandbox::{LocalSandboxConfig, SandboxPolicyInputs, run_sandboxed_exec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PLUGIN_ID: &str = "m07_deterministic_verifier";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifierCommand {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: u64,
    pub max_diagnostic_chars: usize,
    pub required: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl VerifierCommand {
    pub fn new(name: impl Into<String>, program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args,
            cwd: None,
            timeout_ms: 120_000,
            max_diagnostic_chars: 4_000,
            required: true,
            env: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightCheckRule {
    pub extension: String,
    pub command: Option<VerifierCommand>,
    pub validate_structured_syntax: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeterministicVerifierConfig {
    pub watched_write_tools: BTreeSet<String>,
    pub post_tool_rules: Vec<LightCheckRule>,
    pub post_tool_commands: Vec<VerifierCommand>,
    pub post_tool_fail_hard: bool,
    pub stop_checklist: Vec<VerifierCommand>,
    pub require_all_stop_checks_pass: bool,
    pub run_stop_without_writes: bool,
    pub expose_verify_tool: bool,
}

impl Default for DeterministicVerifierConfig {
    fn default() -> Self {
        Self {
            watched_write_tools: ["write", "hashline_edit", "apply_patch"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            post_tool_rules: vec![
                LightCheckRule {
                    extension: "json".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
                LightCheckRule {
                    extension: "yaml".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
                LightCheckRule {
                    extension: "yml".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
            ],
            post_tool_commands: Vec::new(),
            post_tool_fail_hard: false,
            stop_checklist: Vec::new(),
            require_all_stop_checks_pass: true,
            run_stop_without_writes: true,
            expose_verify_tool: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandCheckOutcome {
    pub name: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub diagnostic: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub outcomes: Vec<CommandCheckOutcome>,
    pub summary: String,
    pub diagnostics: Vec<String>,
}

pub struct DeterministicVerifierPlugin {
    meta: PluginMetadata,
    config: DeterministicVerifierConfig,
    writes_observed: Mutex<HashSet<(SessionId, AgentId)>>,
}

impl DeterministicVerifierPlugin {
    pub fn new(config: DeterministicVerifierConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "deterministic_verifier".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "PostToolUse lightweight syntax/lint checks and bounded on_stop deterministic checklist verification.".to_owned(),
            },
            config,
            writes_observed: Mutex::new(HashSet::new()),
        }
    }

    pub fn config(&self) -> &DeterministicVerifierConfig {
        &self.config
    }

    pub async fn run_checklist(
        &self,
        work_dir: &Path,
        sandbox: Option<&Arc<dyn SandboxProvider>>,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> VerificationReport {
        run_commands_report(
            &self.config.stop_checklist,
            self.config.require_all_stop_checks_pass,
            work_dir,
            sandbox,
            sandbox_handle,
        )
        .await
    }
}

impl Default for DeterministicVerifierPlugin {
    fn default() -> Self {
        Self::new(DeterministicVerifierConfig::default())
    }
}

fn truncate_diagnostic(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let total = trimmed.chars().count();
    if total <= max_chars {
        return trimmed.to_owned();
    }
    let half = (max_chars / 2).max(16);
    let head: String = trimmed.chars().take(half).collect();
    let tail: String = trimmed.chars().skip(total.saturating_sub(half)).collect();
    format!("{head}\n... [truncated] ...\n{tail}")
}

pub async fn run_verifier_command(
    cmd: &VerifierCommand,
    default_work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
) -> CommandCheckOutcome {
    let effective_cwd = match &cmd.cwd {
        Some(p) if p.is_absolute() => p.clone(),
        Some(rel) => default_work_dir.join(rel),
        None => default_work_dir.to_path_buf(),
    };

    let started = Instant::now();
    if let (Some(sb), Some(handle)) = (sandbox, sandbox_handle) {
        let mut req = ExecRequest::new(cmd.program.clone(), cmd.args.clone());
        req.cwd = Some(effective_cwd);
        req.env = cmd.env.clone();
        req.timeout_ms = Some(cmd.timeout_ms);
        req.max_output_bytes = Some(cmd.max_diagnostic_chars.saturating_mul(4).max(4_096));

        return match sb.exec(handle, req).await {
            Ok(out) => {
                let passed = !out.timed_out && out.exit_code == 0;
                let combined = if out.stderr.trim().is_empty() {
                    out.stdout
                } else if out.stdout.trim().is_empty() {
                    out.stderr
                } else {
                    format!("{}\n{}", out.stdout.trim_end(), out.stderr.trim_start())
                };
                CommandCheckOutcome {
                    name: cmd.name.clone(),
                    passed,
                    exit_code: Some(out.exit_code),
                    timed_out: out.timed_out,
                    duration_ms: out.duration_ms,
                    diagnostic: truncate_diagnostic(&combined, cmd.max_diagnostic_chars),
                }
            }
            Err(err) => CommandCheckOutcome {
                name: cmd.name.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                diagnostic: truncate_diagnostic(&err.to_string(), cmd.max_diagnostic_chars),
            },
        };
    }

    let writable_paths = [default_work_dir.to_path_buf()];
    let cfg = LocalSandboxConfig::default();
    let inputs = SandboxPolicyInputs {
        workspace_root: default_work_dir,
        work_dir: default_work_dir,
        writable_paths: &writable_paths,
        denied_paths: &[],
        extra_read_paths: &[],
        network_allowed: false,
        read_only_rootfs: false,
        tmp_dir: None,
        cfg: &cfg,
    };
    let max_bytes = cmd.max_diagnostic_chars.saturating_mul(4).max(4_096);
    match run_sandboxed_exec(
        &cmd.program,
        &cmd.args,
        &effective_cwd,
        &cmd.env,
        None,
        Some(cmd.timeout_ms),
        Some(max_bytes),
        &inputs,
        None,
    )
    .await
    {
        Err(err) => CommandCheckOutcome {
            name: cmd.name.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            diagnostic: truncate_diagnostic(
                &format!("failed to execute '{}' in sandbox: {err}", cmd.program),
                cmd.max_diagnostic_chars,
            ),
        },
        Ok(out) => {
            let passed = !out.timed_out && out.exit_code == 0;
            let combined = if out.stderr.trim().is_empty() {
                out.stdout
            } else if out.stdout.trim().is_empty() {
                out.stderr
            } else {
                format!("{}\n{}", out.stdout.trim_end(), out.stderr.trim_start())
            };
            let diagnostic = if out.timed_out && combined.trim().is_empty() {
                format!("command '{}' timed out after {}ms", cmd.name, cmd.timeout_ms)
            } else {
                truncate_diagnostic(&combined, cmd.max_diagnostic_chars)
            };
            CommandCheckOutcome {
                name: cmd.name.clone(),
                passed,
                exit_code: (!out.timed_out).then_some(out.exit_code),
                timed_out: out.timed_out,
                duration_ms: out.duration_ms,
                diagnostic,
            }
        }
    }
}

async fn run_commands_report(
    commands: &[VerifierCommand],
    require_all: bool,
    work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
) -> VerificationReport {
    if commands.is_empty() {
        return VerificationReport {
            passed: true,
            outcomes: Vec::new(),
            summary: "0 checks configured (pass)".to_owned(),
            diagnostics: Vec::new(),
        };
    }

    let mut outcomes = Vec::with_capacity(commands.len());
    let mut diagnostics = Vec::new();
    let mut required_failed = false;
    let mut any_passed = false;

    for cmd in commands {
        let outcome = run_verifier_command(cmd, work_dir, sandbox, sandbox_handle).await;
        if outcome.passed {
            any_passed = true;
        } else {
            if cmd.required {
                required_failed = true;
            }
            let status_desc = if outcome.timed_out {
                "timed out".to_owned()
            } else {
                format!(
                    "exit {}",
                    outcome
                        .exit_code
                        .map_or_else(|| "none".to_owned(), |c| c.to_string())
                )
            };
            let diag = if outcome.diagnostic.is_empty() {
                format!("Check '{}' failed ({status_desc})", outcome.name)
            } else {
                format!(
                    "Check '{}' failed ({status_desc}):\n{}",
                    outcome.name, outcome.diagnostic
                )
            };
            diagnostics.push(diag);
        }
        outcomes.push(outcome);
    }

    let passed = if require_all {
        !required_failed
    } else {
        !required_failed && (outcomes.is_empty() || any_passed)
    };

    let pass_count = outcomes.iter().filter(|o| o.passed).count();
    let summary = format!("{pass_count}/{} deterministic checks passed", outcomes.len());

    VerificationReport {
        passed,
        outcomes,
        summary,
        diagnostics,
    }
}

fn push_resolved_path(raw: &str, work_dir: &Path, out: &mut Vec<PathBuf>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return;
    }
    let p = Path::new(trimmed);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        work_dir.join(p)
    };
    if !out.contains(&resolved) {
        out.push(resolved);
    }
}

fn extract_patch_modified_paths(patch_text: &str, work_dir: &Path, out: &mut Vec<PathBuf>) {
    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    let mut deleted = HashSet::new();
    let mut last_old: Option<String> = None;

    for line in patch_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed.strip_prefix("*** Add File: "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() && path != "/dev/null" {
                primary.push(path.to_owned());
            }
            last_old = None;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("*** Delete File: ") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() {
                deleted.insert(path.to_owned());
            }
            last_old = None;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("--- a/")
            .or_else(|| trimmed.strip_prefix("--- "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() && path != "/dev/null" {
                last_old = Some(path.to_owned());
                fallback.push(path.to_owned());
            } else {
                last_old = None;
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("+++ b/")
            .or_else(|| trimmed.strip_prefix("+++ "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if path == "/dev/null" {
                if let Some(old_path) = last_old.take() {
                    deleted.insert(old_path);
                }
            } else if !path.is_empty() {
                primary.push(path.to_owned());
                last_old = None;
            }
        }
    }

    let chosen = if !primary.is_empty() {
        primary
    } else {
        fallback
    };
    for raw in chosen {
        if !deleted.contains(&raw) {
            push_resolved_path(&raw, work_dir, out);
        }
    }
}

fn extract_modified_paths(tool_name: &str, args: &Value, work_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in ["path", "file_path", "target"] {
        if let Some(raw) = args.get(key).and_then(Value::as_str) {
            push_resolved_path(raw, work_dir, &mut out);
        }
    }
    if tool_name == "apply_patch" || args.get("patch").is_some() || args.get("diff").is_some() {
        for patch_key in ["patch", "diff"] {
            if let Some(patch_str) = args.get(patch_key).and_then(Value::as_str) {
                extract_patch_modified_paths(patch_str, work_dir, &mut out);
            }
        }
    }
    out
}

fn validate_structured_file(path: &Path, ext: &str) -> Option<CommandCheckOutcome> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            return Some(CommandCheckOutcome {
                name: format!("syntax_{ext}"),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("cannot read '{}': {err}", path.display()),
            });
        }
    };

    match ext {
        "json" => match serde_json::from_str::<Value>(&raw) {
            Ok(_) => None,
            Err(err) => Some(CommandCheckOutcome {
                name: "syntax_json".to_owned(),
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("invalid JSON in '{}': {err}", path.display()),
            }),
        },
        "yaml" | "yml" => match yaml_serde::from_str::<yaml_serde::Value>(&raw) {
            Ok(_) => None,
            Err(err) => Some(CommandCheckOutcome {
                name: format!("syntax_{ext}"),
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("invalid YAML in '{}': {err}", path.display()),
            }),
        },
        _ => None,
    }
}

#[async_trait]
impl HarnessPlugin for DeterministicVerifierPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        if self.config.expose_verify_tool {
            vec![Arc::new(DeterministicVerifyTool {
                config: self.config.clone(),
            })]
        } else {
            Vec::new()
        }
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let mut out = next.call(call.clone()).await?;
        if out.is_error || !self.config.watched_write_tools.contains(&call.name) {
            return Ok(out);
        }

        {
            let mut guard = self.writes_observed.lock().map_err(|_| {
                CoreError::InvalidState("deterministic verifier mutex poisoned".to_owned())
            })?;
            guard.insert((ctx.session_id.clone(), ctx.agent_id.clone()));
        }

        let target_paths = extract_modified_paths(&call.name, &call.arguments, &tool_ctx.work_dir);
        let mut failures: Vec<CommandCheckOutcome> = Vec::new();
        let mut diags: Vec<String> = Vec::new();

        for path in &target_paths {
            let Some(ext_str) = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_lowercase)
            else {
                continue;
            };
            for rule in &self.config.post_tool_rules {
                if rule.extension.eq_ignore_ascii_case(&ext_str) {
                    if rule.validate_structured_syntax
                        && let Some(fail) = validate_structured_file(path, &ext_str)
                    {
                        diags.push(fail.diagnostic.clone());
                        failures.push(fail);
                    }
                    if let Some(cmd) = &rule.command {
                        let mut expanded = cmd.clone();
                        let path_str = path.to_string_lossy().into_owned();
                        for arg in &mut expanded.args {
                            if arg.contains("{path}") {
                                *arg = arg.replace("{path}", &path_str);
                            }
                        }
                        let outcome = run_verifier_command(
                            &expanded,
                            &tool_ctx.work_dir,
                            tool_ctx.sandbox.as_ref(),
                            tool_ctx.sandbox_handle.as_ref(),
                        )
                        .await;
                        if !outcome.passed {
                            diags.push(format!(
                                "{}: {}",
                                outcome.name, outcome.diagnostic
                            ));
                            failures.push(outcome);
                        }
                    }
                }
            }
        }

        for cmd in &self.config.post_tool_commands {
            let outcome = run_verifier_command(
                cmd,
                &tool_ctx.work_dir,
                tool_ctx.sandbox.as_ref(),
                tool_ctx.sandbox_handle.as_ref(),
            )
            .await;
            if !outcome.passed {
                diags.push(format!("{}: {}", outcome.name, outcome.diagnostic));
                failures.push(outcome);
            }
        }

        if !failures.is_empty() {
            let summary = format!("{} post-tool check(s) failed", failures.len());
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "m07_post_tool".to_owned(),
                        passed: false,
                        summary: summary.clone(),
                        diagnostics: diags.clone(),
                    },
                ))
                .await?;
            out.metadata
                .insert("post_tool_verification".to_owned(), json!(failures));
            out.content.push_str("\n\n[PostToolUse Verifier]\n");
            out.content.push_str(&diags.join("\n"));
            if self.config.post_tool_fail_hard {
                out.is_error = true;
            }
        }

        Ok(out)
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if ctx
            .metadata
            .get("skip_stop_verify")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(HookDecision::Continue);
        }
        if !self.config.run_stop_without_writes {
            let saw_write = {
                let guard = self.writes_observed.lock().map_err(|_| {
                    CoreError::InvalidState("deterministic verifier mutex poisoned".to_owned())
                })?;
                guard.contains(&(ctx.session_id.clone(), ctx.agent_id.clone()))
            };
            if !saw_write {
                return Ok(HookDecision::Continue);
            }
        }

        if self.config.stop_checklist.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let report = run_commands_report(
            &self.config.stop_checklist,
            self.config.require_all_stop_checks_pass,
            &stop_ctx.work_dir,
            ctx.sandbox.as_ref(),
            ctx.sandbox_handle.as_ref(),
        )
        .await;

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                ctx.executor_kind.clone(),
                EventPayload::VerificationResult {
                    verifier: PLUGIN_ID.to_owned(),
                    passed: report.passed,
                    summary: report.summary.clone(),
                    diagnostics: report.diagnostics.clone(),
                },
            ))
            .await?;

        if report.passed {
            Ok(HookDecision::Continue)
        } else {
            let feedback = format!(
                "[DeterministicVerifier] {}:\n{}",
                report.summary,
                report.diagnostics.join("\n\n")
            );
            Ok(HookDecision::Retry { feedback })
        }
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if let Ok(mut guard) = self.writes_observed.lock() {
            guard.remove(&(ctx.session_id.clone(), ctx.agent_id.clone()));
        }
        Ok(())
    }
}

struct DeterministicVerifyTool {
    config: DeterministicVerifierConfig,
}

#[async_trait]
impl Tool for DeterministicVerifyTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({}));
        ToolSpec::new(
            "deterministic_verify",
            "Runs the configured deterministic stop checklist on demand and returns structured VerificationReport.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["verify".to_owned(), "deterministic".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let report = run_commands_report(
            &self.config.stop_checklist,
            self.config.require_all_stop_checks_pass,
            &ctx.work_dir,
            ctx.sandbox.as_ref(),
            ctx.sandbox_handle.as_ref(),
        )
        .await;
        let text = serde_json::to_string_pretty(&report)?;
        if report.passed {
            Ok(ToolOutput::ok(text))
        } else {
            Ok(ToolOutput::err(text))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentTask, BudgetLimits, DefaultSessionState, ExecutionContext, FinishReason,
        HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest,
        LlmResponse, PluginManager, RunTermination, SessionState, TokenUsage, ToolCallId,
        ToolRegistry,
    };
    use std::collections::VecDeque;
    use std::sync::RwLock as StdRwLock;
    use tempfile::TempDir;

    struct WriteBadJsonTool;

    #[async_trait]
    impl Tool for WriteBadJsonTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("write", "Writes file", BTreeMap::new())
        }

        async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let rel = args.get("path").and_then(Value::as_str).unwrap();
            let content = args.get("content").and_then(Value::as_str).unwrap();
            let target = ctx.work_dir.join(rel);
            std::fs::write(&target, content)?;
            Ok(ToolOutput::ok("written"))
        }
    }

    struct ScriptedLlm {
        responses: Mutex<VecDeque<LlmResponse>>,
    }

    #[async_trait]
    impl LlmProvider for ScriptedLlm {
        fn provider_id(&self) -> &str {
            "m07-mock"
        }

        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            Ok(self.responses.lock().unwrap().pop_front().unwrap())
        }
    }

    fn make_ctx(dir: &Path) -> ExecutionContext {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: dir.to_path_buf(),
            work_dir: dir.to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        }
    }

    #[tokio::test]
    async fn m07_post_tool_and_on_stop_retry_limit_and_self_heal() {
        let dir = TempDir::new().unwrap();
        let marker = dir.path().join("pass.flag");

        // Checklist checks presence of pass.flag via portable `test -f`
        let check_cmd = VerifierCommand::new(
            "flag_check",
            "sh",
            vec!["-c".to_owned(), "test -f pass.flag".to_owned()],
        );

        let cfg = DeterministicVerifierConfig {
            stop_checklist: vec![check_cmd],
            expose_verify_tool: true,
            ..Default::default()
        };
        let plugin = Arc::new(DeterministicVerifierPlugin::new(cfg));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(WriteBadJsonTool)).unwrap();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin, &mut reg).unwrap();

        // Scenario 1: PostToolUse detects malformed JSON, then on_stop fails 3 times -> MaxStopRetriesExceeded
        let llm_fail = Arc::new(ScriptedLlm {
            responses: Mutex::new(VecDeque::from([
                LlmResponse {
                    model: "m".to_owned(),
                    content: "writing bad json".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c1"),
                        "write",
                        json!({"path": "broken.json", "content": "{not json"}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "done 1".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "done 2".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "done 3".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ])),
        });

        let reg_arc = Arc::new(StdRwLock::new(reg));
        let engine = HarnessEngine::with_default_dispatcher(llm_fail, pm.clone(), reg_arc.clone());
        let ctx1 = make_ctx(dir.path());
        let outcome1 = engine
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "build".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx1,
            )
            .await
            .unwrap();
        assert!(!outcome1.verified);
        assert!(matches!(
            outcome1.termination,
            RunTermination::MaxStopRetriesExceeded { retries: 2, .. }
        ));

        let events1 = ctx1.event_log.all_events().await.unwrap();
        let tool_res = events1
            .iter()
            .find_map(|e| match &e.payload {
                EventPayload::ToolResult {
                    tool_name, output, ..
                } if tool_name == "write" => Some(output.clone()),
                _ => None,
            })
            .unwrap();
        assert!(tool_res.content.contains("[PostToolUse Verifier]"));
        assert!(tool_res.content.contains("invalid JSON"));

        // Scenario 2: Agent self-heals on retry 1 by writing pass.flag -> Completed & verified=true
        let llm_heal = Arc::new(ScriptedLlm {
            responses: Mutex::new(VecDeque::from([
                LlmResponse {
                    model: "m".to_owned(),
                    content: "first attempt".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "creating flag".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c2"),
                        "write",
                        json!({"path": "pass.flag", "content": "ok"}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "fixed".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ])),
        });
        let engine2 = HarnessEngine::with_default_dispatcher(llm_heal, pm, reg_arc);
        let ctx2 = make_ctx(dir.path());
        let outcome2 = engine2
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "build".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx2,
            )
            .await
            .unwrap();
        assert!(marker.exists());
        assert!(outcome2.verified);
        assert_eq!(outcome2.termination, RunTermination::Completed);
        let events2 = ctx2.event_log.all_events().await.unwrap();
        assert!(events2.iter().any(|e| matches!(
            &e.payload,
            EventPayload::VerificationResult { verifier, passed: true, .. } if verifier == PLUGIN_ID
        )));
    }

    #[tokio::test]
    async fn m07_apply_patch_header_extraction_and_required_flag_with_require_all_false() {
        struct ApplyPatchMockTool;
        #[async_trait]
        impl Tool for ApplyPatchMockTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec::new("apply_patch", "Applies patch", BTreeMap::new())
            }
            async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
                let text = args
                    .get("patch")
                    .or_else(|| args.get("diff"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if text.contains("bad.json") {
                    std::fs::write(ctx.work_dir.join("bad.json"), "{broken json")?;
                }
                if text.contains("bad.yaml") {
                    std::fs::write(ctx.work_dir.join("bad.yaml"), "a: [unclosed")?;
                }
                Ok(ToolOutput::ok("patched"))
            }
        }

        let dir = TempDir::new().unwrap();

        // 1. PostToolUse catches malformed JSON & YAML via apply_patch headers without top-level "path"
        let plugin = Arc::new(DeterministicVerifierPlugin::new(
            DeterministicVerifierConfig::default(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(ApplyPatchMockTool)).unwrap();
        let pm = PluginManager::new(2);
        pm.mount(plugin, &mut reg).unwrap();

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let tctx = ToolContext::new(
            pctx.session_id.clone(),
            AgentId::from_string("a1"),
            dir.path().to_path_buf(),
        );

        let json_out = pm
            .dispatch_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(
                    ToolCallId::from_string("p1"),
                    "apply_patch",
                    json!({
                        "patch": "--- a/bad.json\n+++ b/bad.json\n@@ -1 +1 @@\n-{}\n+{broken json"
                    }),
                ),
                |c| {
                    let tc = tctx.clone();
                    Box::pin(async move { ApplyPatchMockTool.execute(c.arguments, &tc).await })
                },
            )
            .await
            .unwrap();
        assert!(json_out.content.contains("[PostToolUse Verifier]"));
        assert!(json_out.content.contains("invalid JSON"));

        let yaml_out = pm
            .dispatch_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(
                    ToolCallId::from_string("p2"),
                    "apply_patch",
                    json!({
                        "diff": "*** Update File: bad.yaml\n@@ -1 +1 @@\n-a: 1\n+a: [unclosed"
                    }),
                ),
                |c| {
                    let tc = tctx.clone();
                    Box::pin(async move { ApplyPatchMockTool.execute(c.arguments, &tc).await })
                },
            )
            .await
            .unwrap();
        assert!(yaml_out.content.contains("[PostToolUse Verifier]"));
        assert!(yaml_out.content.contains("invalid YAML"));

        // 2. require_all_stop_checks_pass = false must STILL fail if a required=true check fails
        let req_fail = VerifierCommand {
            required: true,
            ..VerifierCommand::new("req_fail", "sh", vec!["-c".to_owned(), "exit 1".to_owned()])
        };
        let opt_pass = VerifierCommand {
            required: false,
            ..VerifierCommand::new("opt_pass", "sh", vec!["-c".to_owned(), "exit 0".to_owned()])
        };
        let report_fail = run_commands_report(
            &[req_fail, opt_pass.clone()],
            false,
            dir.path(),
            None,
            None,
        )
        .await;
        assert!(!report_fail.passed);

        // Required passes + optional fails with require_all = false -> passes
        let req_pass = VerifierCommand {
            required: true,
            ..VerifierCommand::new("req_pass", "sh", vec!["-c".to_owned(), "exit 0".to_owned()])
        };
        let opt_fail = VerifierCommand {
            required: false,
            ..VerifierCommand::new("opt_fail", "sh", vec!["-c".to_owned(), "exit 1".to_owned()])
        };
        let report_ok = run_commands_report(
            &[req_pass, opt_fail],
            false,
            dir.path(),
            None,
            None,
        )
        .await;
        assert!(report_ok.passed);
    }
}
