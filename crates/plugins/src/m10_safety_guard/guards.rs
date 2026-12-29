use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CoreError, CoreResult, EventEnvelope,
    EventPayload, HookStage, PluginContext, Tool, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use qioqio_tools::ToolError;
use qioqio_tools::test_guard::{
    TestTamperFinding, detect_tool_test_tampering_with, is_test_file_path,
};
use serde_json::{Value, json};

use super::{
    ApprovalRequest, AskUserRequest, HitlApprover, PLUGIN_ID, SafetyGuardPlugin, path_guard,
};
use crate::m10_safety_guard::hitl::ensure_policy_block_prefix;
use crate::m10_safety_guard::path_guard::canonicalize_with_nonexistent_tail;

/// Question prefix used by interactive limit-override approval cards so Desktop/CLI frontends
/// recognize and render them as high-risk limit approval dialogs (never auto-skipped).
pub const BUDGET_OVERRIDE_APPROVAL_PREFIX: &str = "Session limit reached: ";

/// Reason prefix stamped when an interactive operator explicitly declines extending a budget limit,
/// preventing outer turn controllers from asking a duplicate confirmation card.
pub const USER_DECLINED_BUDGET_PREFIX: &str = "user declined budget extension: ";

/// Computes the next step budget tier when the operator chooses "Extend limit and continue".
pub fn extend_step_limit(current_limit: usize, used: usize) -> usize {
    let base = current_limit.max(used);
    base.saturating_add(base.max(50))
}

/// Computes the next cumulative token budget tier when the operator chooses "Extend limit and continue".
pub fn extend_token_limit(current_limit: u64, used: u64) -> u64 {
    let base = current_limit.max(used);
    base.saturating_add(base.max(2_000_000))
}

/// Computes the next wall-clock limit tier (seconds) when the operator chooses "Extend limit and continue".
pub fn extend_wall_limit(current_limit: u64, elapsed: u64) -> u64 {
    let base = current_limit.max(elapsed);
    base.saturating_add(base.max(900))
}

impl SafetyGuardPlugin {
    pub(super) async fn log_hook_decision(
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

    pub(super) async fn check_budget_limits(
        &self,
        ctx: &PluginContext,
        stage: HookStage,
    ) -> CoreResult<()> {
        let (mut limits, usage) = (
            ctx.session.budget_limits().await,
            ctx.session.budget_usage().await,
        );
        let session_override = self
            .session_budget_overrides
            .lock()
            .await
            .get(&ctx.session_id)
            .copied()
            .unwrap_or_default();
        let can_escalate = self.config.escalate_policy_blocks_to_hitl
            && !ctx.agent_id.as_str().starts_with("subagent-");

        let max_steps = match session_override.max_steps {
            Some(0) => 0,
            Some(ov) => ov,
            None => match (limits.max_steps, self.config.max_steps_override) {
                (0, Some(o)) => o,
                (l, Some(o)) => l.min(o),
                (l, None) => l,
            },
        };
        if max_steps > 0 && usage.steps >= max_steps {
            if can_escalate {
                let next_steps = extend_step_limit(max_steps, usage.steps);
                let opt_extend = format!("1) Extend limit to {next_steps} steps and continue");
                let opt_unlimited = "2) Remove step limit for this session".to_owned();
                let opt_stop = "3) Stop and report progress".to_owned();
                let resp = self
                    .hitl
                    .ask_user(AskUserRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        question: format!(
                            "{BUDGET_OVERRIDE_APPROVAL_PREFIX}step limit reached ({} / {max_steps} steps). How would you like to proceed?",
                            usage.steps
                        ),
                        options: vec![opt_extend.clone(), opt_unlimited, opt_stop],
                        default_option: Some(opt_extend),
                        multi_select: false,
                        high_risk: true,
                    })
                    .await?;
                let answer = resp.answer.trim().to_ascii_lowercase();
                if resp.answered && (answer.starts_with('1') || answer.contains("extend")) {
                    self.override_session_budget(&ctx.session_id, Some(next_steps), None)
                        .await;
                    limits.max_steps = next_steps;
                    let _ = ctx.session.set_budget_limits(limits).await;
                    self.log_hook_decision(
                        ctx,
                        stage,
                        "budget_extended",
                        format!("step limit extended from {max_steps} to {next_steps} by operator"),
                    )
                    .await;
                } else if resp.answered && (answer.starts_with('2') || answer.contains("remove")) {
                    self.override_session_budget(&ctx.session_id, Some(0), None)
                        .await;
                    limits.max_steps = 0;
                    let _ = ctx.session.set_budget_limits(limits).await;
                    self.log_hook_decision(
                        ctx,
                        stage,
                        "budget_unlimited",
                        format!("step limit ({max_steps}) removed for this session by operator"),
                    )
                    .await;
                } else {
                    let reason = format!(
                        "{USER_DECLINED_BUDGET_PREFIX}steps {} >= limit {max_steps}",
                        usage.steps
                    );
                    self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                        .await;
                    return Err(CoreError::BudgetExceeded(reason));
                }
            } else {
                let reason = format!("budget exceeded: steps {} >= limit {max_steps}", usage.steps);
                self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                    .await;
                return Err(CoreError::BudgetExceeded(reason));
            }
        }

        let max_tokens = match session_override.max_tokens {
            Some(0) => 0,
            Some(ov) => ov,
            None => match (limits.max_tokens, self.config.max_tokens_override) {
                (0, Some(o)) => o,
                (l, Some(o)) => l.min(o),
                (l, None) => l,
            },
        };
        if max_tokens > 0 && usage.total_tokens >= max_tokens {
            if can_escalate {
                let next_tokens = extend_token_limit(max_tokens, usage.total_tokens);
                let opt_extend = format!("1) Extend limit to {next_tokens} tokens and continue");
                let opt_unlimited = "2) Remove token limit for this session".to_owned();
                let opt_stop = "3) Stop and report progress".to_owned();
                let resp = self
                    .hitl
                    .ask_user(AskUserRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        question: format!(
                            "{BUDGET_OVERRIDE_APPROVAL_PREFIX}token limit reached ({} / {max_tokens} tokens). How would you like to proceed?",
                            usage.total_tokens
                        ),
                        options: vec![opt_extend.clone(), opt_unlimited, opt_stop],
                        default_option: Some(opt_extend),
                        multi_select: false,
                        high_risk: true,
                    })
                    .await?;
                let answer = resp.answer.trim().to_ascii_lowercase();
                if resp.answered && (answer.starts_with('1') || answer.contains("extend")) {
                    self.override_session_budget(&ctx.session_id, None, Some(next_tokens))
                        .await;
                    limits.max_tokens = next_tokens;
                    let _ = ctx.session.set_budget_limits(limits).await;
                    self.log_hook_decision(
                        ctx,
                        stage,
                        "budget_extended",
                        format!(
                            "token limit extended from {max_tokens} to {next_tokens} by operator"
                        ),
                    )
                    .await;
                } else if resp.answered && (answer.starts_with('2') || answer.contains("remove")) {
                    self.override_session_budget(&ctx.session_id, None, Some(0))
                        .await;
                    limits.max_tokens = 0;
                    let _ = ctx.session.set_budget_limits(limits).await;
                    self.log_hook_decision(
                        ctx,
                        stage,
                        "budget_unlimited",
                        format!("token limit ({max_tokens}) removed for this session by operator"),
                    )
                    .await;
                } else {
                    let reason = format!(
                        "{USER_DECLINED_BUDGET_PREFIX}tokens {} >= limit {max_tokens}",
                        usage.total_tokens
                    );
                    self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                        .await;
                    return Err(CoreError::BudgetExceeded(reason));
                }
            } else {
                let reason = format!(
                    "budget exceeded: tokens {} >= limit {max_tokens}",
                    usage.total_tokens
                );
                self.log_hook_decision(ctx, stage, "budget_exceeded", reason.clone())
                    .await;
                return Err(CoreError::BudgetExceeded(reason));
            }
        }
        Ok(())
    }

    pub(super) async fn check_test_tamper_protection(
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

        let created_in_session: BTreeSet<PathBuf> = self
            .session_created_files
            .lock()
            .await
            .get(&ctx.session_id)
            .cloned()
            .unwrap_or_default();

        let is_created_in_session = |raw: &str| -> bool {
            if created_in_session.is_empty() {
                return false;
            }
            let p = Path::new(raw);
            if p.is_absolute() {
                if created_in_session.contains(p) {
                    return true;
                }
                if let Ok(canon) = canonicalize_with_nonexistent_tail(p)
                    && created_in_session.contains(&canon)
                {
                    return true;
                }
            }
            [&tool_ctx.work_dir, &ctx.workspace_root]
                .into_iter()
                .any(|base| {
                    let candidate = if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        base.join(p)
                    };
                    canonicalize_with_nonexistent_tail(&candidate)
                        .ok()
                        .is_some_and(|canon| created_in_session.contains(&canon))
                })
        };

        // Classify on the *resolved* location as well as the spelling: `alias -> tests` must not
        // hide a test file from the guard. Files created by this session itself (such as freshly
        // authored PoC or unit tests) are not pre-existing tests and remain freely editable.
        let is_test_path = |raw: &str| -> bool {
            if is_created_in_session(raw) {
                return false;
            }
            if is_test_file_path(raw) {
                return true;
            }
            let p = Path::new(raw);
            [
                (&tool_ctx.work_dir, canon_wd.as_deref()),
                (&ctx.workspace_root, canon_ws.as_deref()),
            ]
            .into_iter()
            .any(|(base, canon_base)| {
                let candidate = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
                canonicalize_with_nonexistent_tail(&candidate)
                    .ok()
                    .zip(canon_base)
                    .is_some_and(|(canon, root)| {
                        canon.starts_with(root)
                            && canon.strip_prefix(root).is_ok_and(is_test_file_path)
                    })
            })
        };

        let mut findings: Vec<TestTamperFinding> = match detect_tool_test_tampering_with(
            &call.name,
            &call.arguments,
            read_existing,
            &is_test_path,
        ) {
            Ok(findings) => findings,
            Err(e @ (ToolError::Conflict { .. } | ToolError::InvalidInput { .. })) => {
                // An unapplicable or malformed `edit` cannot mutate or tamper with the file:
                // propagate as a normal recoverable tool error instead of a fatal
                // SafetyViolation so the turn continues and the model can fix its edit.
                return Err(e.into());
            }
            Err(e) => {
                return Err(CoreError::SafetyViolation(format_harness_policy_block(
                    &format!("test tamper check failed: {e}"),
                )));
            }
        };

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
            format!(
                "protect_existing_tests ({call_name}): {summary}",
                call_name = call.name
            ),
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

/// Collects canonical paths of files that do not yet exist on disk and are about to be created
/// by a `write` or `apply_patch` call. Recorded once the tool call succeeds so subsequent
/// edits to newly authored test/PoC files in the same session are not misclassified as
/// tampering with pre-existing tests.
pub(super) fn collect_pending_created_paths(
    tool_ctx: &ToolContext,
    call: &ToolCallSpec,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut maybe_push = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let p = Path::new(trimmed);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            tool_ctx.work_dir.join(p)
        };
        let norm = canonicalize_with_nonexistent_tail(&candidate).unwrap_or(candidate);
        if !norm.exists() {
            out.push(norm);
        }
    };

    match call.name.as_str() {
        "write" => {
            if let Some(path) = call
                .arguments
                .get("path")
                .or_else(|| call.arguments.get("file_path"))
                .and_then(Value::as_str)
            {
                maybe_push(path);
            }
        }
        "apply_patch" => {
            let Some(patch) = call.arguments.get("patch").and_then(Value::as_str) else {
                return out;
            };
            let strip_prefix = call
                .arguments
                .get("strip_prefix")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(1);
            let lines: Vec<&str> = patch.lines().collect();
            let mut i = 0usize;
            while i < lines.len() {
                let line = lines[i];
                if let Some(add_path) = line.strip_prefix("*** Add File:") {
                    maybe_push(add_path);
                    i += 1;
                    continue;
                }
                if let Some(old_raw) = line.strip_prefix("--- ")
                    && i + 1 < lines.len()
                    && let Some(new_raw) = lines[i + 1].strip_prefix("+++ ")
                {
                    let old_clean = old_raw.split('\t').next().unwrap_or(old_raw).trim();
                    let new_clean = new_raw.split('\t').next().unwrap_or(new_raw).trim();
                    if old_clean == "/dev/null" && new_clean != "/dev/null" {
                        let unquoted = new_clean
                            .strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .unwrap_or(new_clean);
                        let mut parts: Vec<&str> =
                            unquoted.split('/').filter(|s| !s.is_empty()).collect();
                        if strip_prefix > 0 && parts.len() > strip_prefix {
                            parts.drain(0..strip_prefix);
                        }
                        if !parts.is_empty() {
                            maybe_push(&parts.join("/"));
                        }
                    }
                    i += 2;
                    continue;
                }
                i += 1;
            }
        }
        _ => {}
    }
    out
}

pub struct AskUserTool {
    pub(super) hitl: Arc<dyn HitlApprover>,
}

#[async_trait]
impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "question": {"type": "string"},
                "options": {"type": "array", "items": {"type": "string"}},
                "default_option": {"type": "string"},
                "multi_select": {
                    "type": "boolean",
                    "default": false,
                    "description": "Set true when the user may select multiple options simultaneously (e.g. choosing metrics, modules, or feature checkboxes)."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["question"]));
        ToolSpec::new(
            "ask_user",
            "Requests interactive clarification or confirmation from the human operator via HitlApprover. Write 'question' and every entry in 'options' in the user's preferred language (matching the user's messages and UI locale). Set 'multi_select: true' when multiple choices can apply together; the operator can also type a custom free-text response or note directly.",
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
        let multi_select = args
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let resp = self
            .hitl
            .ask_user(AskUserRequest {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                question,
                options,
                default_option,
                multi_select,
                high_risk: false,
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
