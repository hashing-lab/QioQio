pub mod anti_hallucination;
pub mod frontier_gate;
pub mod runner;
pub mod types;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, CoreError, CoreResult, Durability, EventEnvelope, EventPayload,
    HarnessPlugin, HookDecision, PluginContext, PluginMetadata, SandboxHandle, SandboxProvider,
    SessionId, StopContext, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use crate::m10_safety_guard::HitlApprover;

pub use anti_hallucination::{
    VerificationEvidence, audit_stop_lineage, claims_verification_pass, is_verification_command,
};
pub use frontier_gate::{
    MuxLivenessChecker, audit_breakthrough_claims, claims_breakthrough_complete,
    evaluate_frontier_completeness,
};
pub use runner::{
    first_permission_denial_line, is_sandbox_permission_denial, run_commands_report,
    run_commands_report_with_hitl, run_verifier_command, run_verifier_command_unsandboxed,
    run_verifier_command_with_hitl,
};
pub use types::{
    CommandCheckOutcome, DeterministicVerifierConfig, DeterministicVerifierOptions,
    LightCheckRule, PLUGIN_ID, VerificationReport, VerifierCommand,
};

pub struct DeterministicVerifierPlugin {
    meta: PluginMetadata,
    config: DeterministicVerifierConfig,
    options: DeterministicVerifierOptions,
    hitl: Option<Arc<dyn HitlApprover>>,
    mux_liveness: Option<MuxLivenessChecker>,
    writes_observed: Mutex<HashSet<(SessionId, AgentId)>>,
}

impl DeterministicVerifierPlugin {
    pub fn new(config: DeterministicVerifierConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "deterministic_verifier".to_owned(),
                version: "0.3.0".to_owned(),
                durability: Durability::Substrate,
                description: "PostToolUse lightweight syntax/lint checks, bounded on_stop deterministic checklist verification, FrontierMatrix universal-coverage gate, and breakthrough ground-truth audit.".to_owned(),
            },
            config,
            options: DeterministicVerifierOptions::default(),
            hitl: None,
            mux_liveness: None,
            writes_observed: Mutex::new(HashSet::new()),
        }
    }

    pub fn with_mux_liveness_checker(mut self, checker: MuxLivenessChecker) -> Self {
        self.mux_liveness = Some(checker);
        self
    }

    pub fn with_hitl(mut self, hitl: Arc<dyn HitlApprover>) -> Self {
        self.hitl = Some(hitl);
        self
    }

    pub fn with_options(mut self, options: DeterministicVerifierOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_anti_hallucination_audit(mut self, enabled: bool) -> Self {
        self.options.anti_hallucination_audit = enabled;
        self
    }

    pub fn config(&self) -> &DeterministicVerifierConfig {
        &self.config
    }

    pub fn options(&self) -> &DeterministicVerifierOptions {
        &self.options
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

        let target_paths =
            runner::extract_modified_paths(&call.name, &call.arguments, &tool_ctx.work_dir);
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
                        && let Some(fail) = runner::validate_structured_file(path, &ext_str)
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
                        let outcome = run_verifier_command_with_hitl(
                            &expanded,
                            &tool_ctx.work_dir,
                            tool_ctx.sandbox.as_ref(),
                            tool_ctx.sandbox_handle.as_ref(),
                            self.hitl.as_ref(),
                            &ctx.session_id,
                            &ctx.agent_id,
                        )
                        .await;
                        if !outcome.passed {
                            diags.push(format!("{}: {}", outcome.name, outcome.diagnostic));
                            failures.push(outcome);
                        }
                    }
                }
            }
        }

        for cmd in &self.config.post_tool_commands {
            let outcome = run_verifier_command_with_hitl(
                cmd,
                &tool_ctx.work_dir,
                tool_ctx.sandbox.as_ref(),
                tool_ctx.sandbox_handle.as_ref(),
                self.hitl.as_ref(),
                &ctx.session_id,
                &ctx.agent_id,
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

        let checklist_should_run = if self.config.stop_checklist.is_empty() {
            false
        } else if !self.config.run_stop_without_writes {
            let guard = self.writes_observed.lock().map_err(|_| {
                CoreError::InvalidState("deterministic verifier mutex poisoned".to_owned())
            })?;
            guard.contains(&(ctx.session_id.clone(), ctx.agent_id.clone()))
        } else {
            true
        };

        if checklist_should_run {
            let hitl_ctx = self
                .hitl
                .as_ref()
                .map(|h| (h, &ctx.session_id, &ctx.agent_id));
            let report = run_commands_report_with_hitl(
                &self.config.stop_checklist,
                self.config.require_all_stop_checks_pass,
                &stop_ctx.work_dir,
                ctx.sandbox.as_ref(),
                ctx.sandbox_handle.as_ref(),
                hitl_ctx,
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

            return if report.passed {
                Ok(HookDecision::Continue)
            } else {
                let feedback = format!(
                    "[DeterministicVerifier] {}:\n{}",
                    report.summary,
                    report.diagnostics.join("\n\n")
                );
                Ok(HookDecision::Retry { feedback })
            };
        }

        if self.options.anti_hallucination_audit
            && let Some(reason) = audit_stop_lineage(
                ctx,
                stop_ctx,
                self.options.require_non_empty_verification_output,
            )
            .await?
        {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "m07_anti_hallucination".to_owned(),
                        passed: false,
                        summary: reason.clone(),
                        diagnostics: vec![reason.clone()],
                    },
                ))
                .await?;
            return Ok(HookDecision::Retry {
                feedback: format!(
                    "[DeterministicVerifier] Anti-hallucination audit rejected stop: {reason}"
                ),
            });
        }

        if let Some(reason) = evaluate_frontier_completeness(ctx, &self.options).await? {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "m07_frontier_gate".to_owned(),
                        passed: false,
                        summary: reason.clone(),
                        diagnostics: vec![reason.clone()],
                    },
                ))
                .await?;
            return Ok(HookDecision::Retry {
                feedback: format!("[DeterministicVerifier] Frontier gate blocked early stop: {reason}"),
            });
        }

        if self.options.enforce_breakthrough_audit
            && let Some(reason) =
                audit_breakthrough_claims(ctx, stop_ctx, self.mux_liveness.as_ref()).await?
        {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "m07_breakthrough_audit".to_owned(),
                        passed: false,
                        summary: reason.clone(),
                        diagnostics: vec![reason.clone()],
                    },
                ))
                .await?;
            return Ok(HookDecision::Retry {
                feedback: format!(
                    "[DeterministicVerifier] Breakthrough ground-truth audit rejected stop: {reason}"
                ),
            });
        }

        Ok(HookDecision::Continue)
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
