use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CoreError, CoreResult, EventEnvelope,
    EventPayload, HookStage, PluginContext, Tool, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use qioqio_tools::test_guard::{
    TestTamperFinding, detect_tool_test_tampering_with, is_test_file_path,
};
use serde_json::{Value, json};

use super::{
    ApprovalRequest, AskUserRequest, HitlApprover, PLUGIN_ID, SafetyGuardPlugin, path_guard,
};
use crate::m10_safety_guard::hitl::ensure_policy_block_prefix;
use crate::m10_safety_guard::path_guard::canonicalize_with_nonexistent_tail;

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

        // Classify on the *resolved* location as well as the spelling: `alias -> tests` must not
        // hide a test file from the guard.
        let is_test_path = |raw: &str| -> bool {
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

        let mut findings: Vec<TestTamperFinding> =
            detect_tool_test_tampering_with(&call.name, &call.arguments, read_existing, &is_test_path)
                .map_err(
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
                "default_option": {"type": "string"}
            }),
        );
        s.insert("required".to_owned(), json!(["question"]));
        ToolSpec::new(
            "ask_user",
            "Requests interactive clarification or confirmation from the human operator via HitlApprover. Write 'question' and every entry in 'options' in the user's preferred language (matching the user's messages and UI locale).",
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
