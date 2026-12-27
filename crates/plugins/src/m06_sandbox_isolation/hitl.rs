//! Tiered HITL approval engine for the `guard` sandbox tier: the shared red-alert /
//! standard prompt, path grants, and proactive cloud-metadata escalation.
//!
//! Interactive sessions never hard-block — every denial here is a user choice, and
//! headless runs deny deterministically instead of hanging.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use qioqio_core::{CoreResult, PluginContext};
use qioqio_sandbox::grant_session_root;

use super::config::{RiskTier, SandboxRuntimeState, credential_marker, home_dir};
use super::denylist::{path_is_under, system_deny_write_roots};
use super::plugin::SandboxIsolationPlugin;
use crate::m10_safety_guard::AskUserRequest;

/// Outcome of one tiered HITL approval round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AllowDecision {
    Deny,
    AllowOnce,
    AllowSession,
}

impl SandboxIsolationPlugin {
    /// Shared tiered HITL prompt. Interactive sessions never hard-block: `Standard` hits
    /// prompt once with `Allow once` as the default focus, `HighRisk` hits render a
    /// red-alert prompt defaulting to `Deny` (Enter/Esc safely refuses) and require a
    /// second explicit confirmation before any grant lands. Without an approver
    /// (headless) the deny is deterministic, never a hang.
    pub(super) async fn prompt_allow(
        &self,
        ctx: &PluginContext,
        tool_name: &str,
        target_display: &str,
        session_label: &str,
        why: &str,
        risk: RiskTier,
    ) -> CoreResult<AllowDecision> {
        let Some(hitl) = self.hitl.as_ref() else {
            // Headless / non-interactive: deterministic deny, never hang.
            return Ok(AllowDecision::Deny);
        };
        let high_risk = matches!(risk, RiskTier::HighRisk);
        let question = format!(
            "Sandbox {} escalation: '{tool_name}' targets {} ({}). Allow?",
            if high_risk { "HIGH-RISK" } else { "guard" },
            target_display,
            why
        );
        let options = vec![
            "1) Allow once".to_owned(),
            format!("2) Allow {session_label} for this session"),
            "3) Deny".to_owned(),
        ];
        let default_choice = if high_risk { "3) Deny" } else { "1) Allow once" };
        let resp = hitl
            .ask_user(AskUserRequest {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                question: question.clone(),
                options: options.clone(),
                default_option: Some(default_choice.to_owned()),
                multi_select: false,
                high_risk,
            })
            .await?;
        if !resp.answered {
            return Ok(AllowDecision::Deny);
        }
        // UI contract: plain Enter submits the default option; be defensive if a UI
        // forwards an empty answer instead of resolving it.
        let resolved = if resp.answer.trim().is_empty() {
            default_choice.to_owned()
        } else {
            resp.answer.clone()
        };
        let answer = resolved.to_ascii_lowercase();
        let decision = if answer.starts_with('1') || answer.contains("allow once") {
            AllowDecision::AllowOnce
        } else if answer.starts_with('2') || answer.contains("for this session") {
            AllowDecision::AllowSession
        } else {
            AllowDecision::Deny
        };
        if decision == AllowDecision::Deny {
            return Ok(AllowDecision::Deny);
        }

        // High-risk second confirmation: the default stays on cancel, so a blind Enter
        // (or Esc / EOF) at this stage keeps the operation denied.
        if high_risk {
            let confirm = hitl
                .ask_user(AskUserRequest {
                    session_id: ctx.session_id.clone(),
                    agent_id: ctx.agent_id.clone(),
                    question: format!(
                        "SECOND CONFIRMATION — high-risk grant for '{}'. This allows the agent to touch {}. Proceed?",
                        target_display, why
                    ),
                    options: vec!["y) Confirm Allow".to_owned(), "n) Cancel".to_owned()],
                    default_option: Some("n) Cancel".to_owned()),
                    multi_select: false,
                    high_risk: true,
                })
                .await?;
            let c = confirm.answer.to_ascii_lowercase();
            let confirmed = confirm.answered
                && (c.starts_with('y') || c.contains("confirm allow"));
            if !confirmed {
                return Ok(AllowDecision::Deny);
            }
        }
        Ok(decision)
    }

    /// Risk rationale shown in the red-alert prompt for a filesystem target.
    pub(super) fn why_for_target(ctx: &PluginContext, target: &Path, risk: RiskTier) -> &'static str {
        match risk {
            RiskTier::HighRisk => {
                if target.starts_with(home_dir())
                    || target.is_absolute() && !target.starts_with(&ctx.workspace_root) && credential_marker(target)
                {
                    "credential/secret material"
                } else if system_deny_write_roots().iter().any(|r| path_is_under(target, r)) {
                    "system directory (host integrity)"
                } else {
                    "persistence injection point (hooks, shell rc, PATH bin)"
                }
            }
            RiskTier::Standard => "outside the workspace write fence",
        }
    }

    /// Block-to-HITL escalation for an out-of-policy write. Returns
    /// `(allowed, session_granted)`: session grants persist for the whole run, while
    /// allow-once grants are revoked by the caller right after the tool call completes.
    pub(super) async fn escalate_write(
        &self,
        ctx: &PluginContext,
        tool_name: &str,
        target: &Path,
        handle_id: &str,
        risk: RiskTier,
    ) -> CoreResult<(bool, bool)> {
        let parent = target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| target.to_path_buf());
        let why = Self::why_for_target(ctx, target, risk);
        let decision = self
            .prompt_allow(
                ctx,
                tool_name,
                &target.display().to_string(),
                &parent.display().to_string(),
                why,
                risk,
            )
            .await?;
        if decision == AllowDecision::Deny {
            return Ok((false, false));
        }

        // Without an OS handle (app-only degrade) grants live in the plugin-private
        // runtime state only; with one, the registry extends the live OS policy.
        let register_grant = |runtime: &RwLock<SandboxRuntimeState>, canon: PathBuf| {
            if let Ok(mut rt) = runtime.write() {
                rt.session_allowed_paths.insert(canon);
            }
        };
        if decision == AllowDecision::AllowOnce {
            if !handle_id.is_empty() {
                grant_session_root(handle_id, &parent);
            } else {
                register_grant(&self.runtime, parent.clone());
            }
            Ok((true, false))
        } else {
            let canon = if handle_id.is_empty() {
                std::fs::canonicalize(&parent).unwrap_or_else(|_| parent.clone())
            } else {
                grant_session_root(handle_id, &parent)
            };
            register_grant(&self.runtime, canon);
            Ok((true, true))
        }
    }

    /// Proactive cloud-metadata escalation (guard tier): any tool argument referencing
    /// a metadata IP/host triggers the red-alert two-phase approval before the call
    /// runs. "Allow for session" records a plugin-level bypass so the same target is
    /// never re-asked this session; the scoped net proxy keeps its own hard block as
    /// the final backstop for unapproved traffic.
    pub(super) async fn escalate_metadata(
        &self,
        ctx: &PluginContext,
        tool_name: &str,
        target: &str,
    ) -> CoreResult<bool> {
        let bypassed = self
            .runtime
            .read()
            .map(|rt| rt.session_metadata_bypass.contains(target))
            .unwrap_or(false);
        if bypassed {
            return Ok(true);
        }
        let decision = self
            .prompt_allow(
                ctx,
                tool_name,
                target,
                target,
                "cloud instance metadata service (credential theft vector)",
                RiskTier::HighRisk,
            )
            .await?;
        match decision {
            AllowDecision::Deny => Ok(false),
            AllowDecision::AllowOnce => Ok(true),
            AllowDecision::AllowSession => {
                if let Ok(mut rt) = self.runtime.write() {
                    rt.session_metadata_bypass.insert(target.to_owned());
                }
                Ok(true)
            }
        }
    }
}
