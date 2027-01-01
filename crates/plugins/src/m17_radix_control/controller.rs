//! Cybernetic `before_model` (PauseGate, compaction fatigue yield, KV-cache-preserving tail
//! injection + stage clock) and `on_stop` (`Reachability` / `Coverage` Active SLAM stop gate)
//! controller for `m17_radix_control`.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use qioqio_core::{
    ChatMessage, CoreResult, HookDecision, LlmProvider, ModelHookContext, PluginContext,
    StopContext, fnv1a_hex,
};
use serde_json::json;
use tokio::sync::watch;

use crate::m10_safety_guard::canonicalize_with_nonexistent_tail;
use crate::state_bridge::{
    AssetSyncProvider, BridgeAssetInput, CompactionFatigueCounter, FactRecallProvider, PauseState,
};

use super::advisor::maybe_spawn_advisor;
use super::observer::clip_chars;
use super::state::{
    FrontierStatus, ObjectiveMode, OutcomeClass, RadixSharedState, RadixStage, WorkPhase,
    YieldReason, compensate_paused_duration,
};
use super::trace::trace_event_from_state;
use super::{PLUGIN_ID, RadixControlConfig};

/// Typed classification of steering directives produced by `M17` so external (ACP)
/// supervisors can distinguish zero-cost advisory notes from hard-cancel-worthy signals
/// without string-prefix heuristics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalSteeringKind {
    CleanEpochYield,
    PlatformHint,
    AdvisorHypotheses,
    GoalRejectionStreak,
    TransientBackpressure,
    RepeatedErrorStreak,
    Stage2Transition,
    RereadChurn,
    ValidationPivot,
    StagnationNudge {
        stagnation_steps: usize,
        repeat_count: usize,
    },
    PassiveFactRecall,
    StopBlock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalSteeringDirective {
    pub kind: ExternalSteeringKind,
    pub message: String,
}

fn is_nested_inside(candidate: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let norm_root = canonicalize_with_nonexistent_tail(root).unwrap_or_else(|_| root.to_path_buf());
    let Ok(norm_cand) = canonicalize_with_nonexistent_tail(candidate) else {
        return true;
    };
    norm_cand == norm_root || norm_cand.starts_with(&norm_root)
}

pub(crate) fn collect_sync_assets(shared: &RadixSharedState) -> Vec<BridgeAssetInput> {
    shared.read_state(|state| {
        let mut items = Vec::new();
        for entry in &state.frontier {
            let status = match entry.status {
                FrontierStatus::Explored => "verified",
                FrontierStatus::Deferred => "deferred",
                FrontierStatus::Blocked => "failed",
                FrontierStatus::Unexplored | FrontierStatus::Reopened => "discovered",
            };
            let high_signal = entry.priority >= 75
                || matches!(
                    entry.status,
                    FrontierStatus::Explored | FrontierStatus::Deferred | FrontierStatus::Reopened
                );
            if !high_signal {
                continue;
            }
            items.push(BridgeAssetInput {
                title: entry.surface.clone(),
                kind: "surface".to_owned(),
                status: status.to_owned(),
                vantage: entry.vantage.clone(),
                scope_dims: vec![entry.condition.clone()],
                summary: entry.last_outcome_class.map(|o| {
                    format!(
                        "outcome={}; prio={}; attempts={}",
                        o.as_str(),
                        entry.priority,
                        entry.attempts
                    )
                }),
                location: None,
                evidence_event_id: entry.last_evidence_ref.clone(),
                source_unit_id: None,
            });
        }
        for asset in &state.verified_assets {
            items.push(BridgeAssetInput {
                title: asset.clone(),
                kind: "finding".to_owned(),
                status: "verified".to_owned(),
                vantage: String::new(),
                scope_dims: Vec::new(),
                summary: None,
                location: None,
                evidence_event_id: None,
                source_unit_id: None,
            });
        }
        // Also bridge non-secret, non-ephemeral identities/entities (e.g. discovered contract
        // addresses, named services, or roles) so they survive compaction in M16 Asset Space.
        let mut synced_identities = 0usize;
        for ident in &state.identities {
            if synced_identities >= 12 {
                break;
            }
            let id_l = ident.id.trim().to_ascii_lowercase();
            let kind_l = ident.kind.trim().to_ascii_lowercase();
            if ident.stale
                || ident.ephemeral
                || id_l.is_empty()
                || id_l == "anonymous"
                || id_l.starts_with("cred:")
                || kind_l.contains("secret")
                || kind_l.contains("cred")
                || kind_l.contains("token")
                || kind_l.contains("password")
                || kind_l.contains("key")
            {
                continue;
            }
            let summary = (!ident.label.trim().is_empty() && ident.label != ident.id)
                .then(|| format!("kind={}; label={}", ident.kind, ident.label));
            items.push(BridgeAssetInput {
                title: ident.id.clone(),
                kind: "entity".to_owned(),
                status: "discovered".to_owned(),
                vantage: String::new(),
                scope_dims: vec![ident.kind.clone()],
                summary,
                location: None,
                evidence_event_id: None,
                source_unit_id: None,
            });
            synced_identities += 1;
        }
        items
    })
}

fn resolve_handoff_target(
    config: &RadixControlConfig,
    shared: &RadixSharedState,
    ctx: &PluginContext,
) -> String {
    if let Some(sdir) = config.session_dir.as_deref()
        && (!config.untrusted_repo
            || (!is_nested_inside(sdir, &ctx.workspace_root)
                && !is_nested_inside(sdir, &ctx.work_dir)))
    {
        return sdir.join("HANDOFF.md").display().to_string();
    }
    if let Some(parent) = shared.state_path().and_then(|p| p.parent().map(Path::to_path_buf))
        && (!config.untrusted_repo
            || (!is_nested_inside(&parent, &ctx.workspace_root)
                && !is_nested_inside(&parent, &ctx.work_dir)))
    {
        return parent.join("HANDOFF.md").display().to_string();
    }
    if !config.untrusted_repo {
        return ctx.work_dir.join("HANDOFF.md").display().to_string();
    }
    "session HANDOFF.md (in session artifacts; do NOT write inside untrusted workspace)".to_owned()
}

async fn run_pause_gate(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    pause_rx: Option<&watch::Receiver<PauseState>>,
    asset_sync: Option<&Arc<dyn AssetSyncProvider>>,
    ctx: &PluginContext,
) -> CoreResult<Option<HookDecision>> {
    let Some(rx_ref) = pause_rx else {
        return Ok(None);
    };
    let mut rx = rx_ref.clone();
    let mut ps = rx.borrow_and_update().clone();
    if !ps.paused {
        return Ok(None);
    }

    let pause_started_ms = shared.now_ms();
    loop {
        if ps.cancelled || shared.is_cancelled() {
            shared.emit_state_trace("pause", "", json!({ "action": "cancelled" }));
            return Ok(Some(HookDecision::Block {
                reason: "pause_gate:cancelled".to_owned(),
            }));
        }

        if ps.release_lock {
            if !config.is_subagent {
                let paused_at = shared.now_ms();
                shared.write_state(|state| {
                    state.telemetry.suspend_requested = true;
                    state.telemetry.paused_at_ms = Some(paused_at);
                });
                shared.persist();
                if let Some(provider) = asset_sync {
                    let items = collect_sync_assets(shared);
                    if !items.is_empty() {
                        let _ = provider.sync_frontier_assets(ctx, &items).await;
                    }
                }
                shared.emit_state_trace(
                    "suspend_release_lock",
                    "",
                    json!({
                        "reason": ps.reason,
                        "paused_at_ms": paused_at,
                    }),
                );
            }
            return Ok(Some(HookDecision::Block {
                reason: "pause_gate:suspend_release_lock".to_owned(),
            }));
        }

        shared.emit_state_trace(
            "pause",
            "",
            json!({
                "mode": "hot_suspend",
                "reason": ps.reason,
            }),
        );

        // Wait cleanly without holding any state mutex across `.await`.
        // Register `notified` before checking `is_cancelled()` so a concurrent
        // `notify_waiters()` cannot be missed between the check and `select!`.
        loop {
            let notified = shared.cancel_notify.notified();
            tokio::pin!(notified);
            if shared.is_cancelled() {
                return Ok(Some(HookDecision::Block {
                    reason: "pause_gate:cancelled".to_owned(),
                }));
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Ok(None);
                    }
                    ps = rx.borrow().clone();
                    if ps.cancelled || ps.release_lock || !ps.paused {
                        break;
                    }
                }
                _ = &mut notified => {
                    if shared.is_cancelled() {
                        return Ok(Some(HookDecision::Block {
                            reason: "pause_gate:cancelled".to_owned(),
                        }));
                    }
                }
            }
        }

        if !ps.paused {
            if !config.is_subagent {
                let delta_ms = shared.now_ms().saturating_sub(pause_started_ms);
                shared.write_state(|state| compensate_paused_duration(state, delta_ms));
                shared.persist();
                shared.emit_state_trace("resume", "", json!({ "delta_ms": delta_ms }));
            }
            return Ok(None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_before_model(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    advisor_llm: Option<&Arc<dyn LlmProvider>>,
    advisor_model: Option<&str>,
    fact_recall: Option<&Arc<dyn FactRecallProvider>>,
    pause_rx: Option<&watch::Receiver<PauseState>>,
    compaction_counter: Option<&CompactionFatigueCounter>,
    asset_sync: Option<&Arc<dyn AssetSyncProvider>>,
    ctx: &PluginContext,
    model_ctx: &mut ModelHookContext<'_>,
) -> CoreResult<HookDecision> {
    let (decision, _) = handle_before_model_classified(
        config,
        shared,
        advisor_llm,
        advisor_model,
        fact_recall,
        pause_rx,
        compaction_counter,
        asset_sync,
        ctx,
        model_ctx,
        None,
    )
    .await?;
    Ok(decision)
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_before_model_classified(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    advisor_llm: Option<&Arc<dyn LlmProvider>>,
    advisor_model: Option<&str>,
    fact_recall: Option<&Arc<dyn FactRecallProvider>>,
    pause_rx: Option<&watch::Receiver<PauseState>>,
    compaction_counter: Option<&CompactionFatigueCounter>,
    asset_sync: Option<&Arc<dyn AssetSyncProvider>>,
    ctx: &PluginContext,
    model_ctx: &mut ModelHookContext<'_>,
    min_stagnation_nudge_override: Option<usize>,
) -> CoreResult<(HookDecision, Option<ExternalSteeringKind>)> {
    if let Some(decision) = run_pause_gate(config, shared, pause_rx, asset_sync, ctx).await? {
        return Ok((decision, Some(ExternalSteeringKind::StopBlock)));
    }
    if config.is_subagent {
        return Ok((HookDecision::Continue, None));
    }

    let now_ms = shared.now_ms();
    let fatigue_thresh = config.max_compactions_before_yield;
    let compaction_count = compaction_counter
        .map(CompactionFatigueCounter::count)
        .unwrap_or(0);
    let fatigue_triggered = fatigue_thresh > 0 && compaction_count >= fatigue_thresh;

    let (entered_stage2, stage2_active_stalled, state_changed, fatigue_newly_triggered, traces) =
        shared.write_state(|state| {
            state.ensure_milestone_clock(now_ms);
            let stag_secs = now_ms.saturating_sub(state.telemetry.last_progress_ms) / 1000;
            state.telemetry.stagnation_secs = stag_secs;
            let milestone_stag_secs =
                now_ms.saturating_sub(state.telemetry.last_milestone_ms) / 1000;
            state.telemetry.milestone_stagnation_secs = milestone_stag_secs;

            let stage2_thresh = if state.telemetry.target_goals >= 2 {
                config.stage2_trigger_secs_multi
            } else {
                config.stage2_trigger_secs_single
            };
            let stage2_milestone_thresh = if state.telemetry.target_goals >= 2 {
                config.stage2_milestone_secs_multi
            } else {
                config.stage2_milestone_secs_single
            };
            let yield_thresh = if state.telemetry.target_goals >= 2 {
                config.yield_stagnation_secs_multi
            } else {
                config.yield_stagnation_secs_single
            };
            let yield_milestone_thresh =
                yield_thresh.max(stage2_milestone_thresh.saturating_add(300));

            let mut entered_s2 = false;
            let mut changed = false;
            let mut newly_fatigued = false;
            let mut evs = Vec::new();

            if fatigue_triggered && !state.telemetry.yield_requested {
                state.telemetry.stage = RadixStage::YieldSuggested;
                state.telemetry.yield_requested = true;
                state.telemetry.yield_reason = Some(YieldReason::CompactionFatigue {
                    count: compaction_count,
                });
                changed = true;
                newly_fatigued = true;
                evs.push(trace_event_from_state(
                    "compaction_fatigue",
                    state,
                    "",
                    json!({
                        "count": compaction_count,
                        "threshold": fatigue_thresh,
                    }),
                ));
                evs.push(trace_event_from_state(
                    "yield",
                    state,
                    "",
                    json!({
                        "reason": "compaction_fatigue",
                        "count": compaction_count,
                    }),
                ));
            }

            let goal_rej_fast = state.telemetry.consecutive_goal_rejections >= 2;
            let milestone_stalled =
                stage2_milestone_thresh > 0 && milestone_stag_secs >= stage2_milestone_thresh;
            if state.telemetry.stage == RadixStage::Stage1Fast
                && (stag_secs >= stage2_thresh || milestone_stalled || goal_rej_fast)
            {
                state.telemetry.stage = RadixStage::Stage2AdvisorActive;
                state.telemetry.stage2_entered_ms = Some(now_ms);
                state.telemetry.advisor_absorbed_ms = None;
                if !goal_rej_fast {
                    shared.stage2_notice_pending.store(true, Ordering::Release);
                }
                entered_s2 = true;
                changed = true;
                evs.push(trace_event_from_state(
                    "stage_transition",
                    state,
                    "",
                    json!({
                        "from": "stage1_fast",
                        "to": "stage2_advisor_active",
                        "trigger": if goal_rej_fast {
                            "goal_rejections"
                        } else if stag_secs >= stage2_thresh {
                            "activity_stagnation"
                        } else {
                            "milestone_stagnation"
                        },
                        "stagnation_secs": stag_secs,
                        "milestone_stagnation_secs": milestone_stag_secs,
                    }),
                ));
            }

            if state.telemetry.stage == RadixStage::Stage2AdvisorActive
                && state.telemetry.advisor_absorbed_ms.is_none()
                && shared.advisor_terminal_no_items.load(Ordering::Acquire)
                && !shared.advisor_in_flight.load(Ordering::Acquire)
                && !state.pending_advice.iter().any(|h| !h.delivered)
            {
                state.telemetry.advisor_absorbed_ms = Some(now_ms);
                changed = true;
            }

            if state.telemetry.stage == RadixStage::Stage2AdvisorActive
                && state.telemetry.advisor_absorbed_ms.is_some()
                && !shared.advisor_in_flight.load(Ordering::Acquire)
                && !state.pending_advice.iter().any(|h| !h.delivered)
                && (stag_secs >= yield_thresh || milestone_stag_secs >= yield_milestone_thresh)
                && !state.telemetry.yield_requested
            {
                let effective_yield_secs = stag_secs.max(milestone_stag_secs);
                state.telemetry.stage = RadixStage::YieldSuggested;
                state.telemetry.yield_requested = true;
                state.telemetry.yield_reason = Some(YieldReason::Stagnation {
                    secs: effective_yield_secs,
                });
                changed = true;
                evs.push(trace_event_from_state(
                    "yield",
                    state,
                    "",
                    json!({
                        "reason": "stagnation",
                        "secs": effective_yield_secs,
                        "activity_secs": stag_secs,
                        "milestone_secs": milestone_stag_secs,
                    }),
                ));
            }

            let s2_stalled = state.telemetry.stage == RadixStage::Stage2AdvisorActive
                && (stag_secs >= stage2_thresh || milestone_stalled);
            (entered_s2, s2_stalled, changed, newly_fatigued, evs)
        });

    if state_changed {
        shared.persist();
    }
    for ev in &traces {
        shared.emit_trace(ev);
    }

    if fatigue_newly_triggered || (fatigue_triggered && !shared.fatigue_directive_emitted.load(Ordering::Acquire)) {
        if let Some(provider) = asset_sync {
            let items = collect_sync_assets(shared);
            if !items.is_empty() {
                let _ = provider.sync_frontier_assets(ctx, &items).await;
            }
        }
        if !shared.fatigue_directive_emitted.swap(true, Ordering::AcqRel) {
            let target_path = resolve_handoff_target(config, shared, ctx);
            let directive = format!(
                "[Radix Clean-Epoch Yield] Compaction fatigue reached ({compaction_count} >= {fatigue_thresh}). Persist any remaining verified findings/assets to M16 (`asset_write`), write a concise epoch summary to `{target_path}`, and conclude cleanly so the next fresh epoch resumes with clean context."
            );
            let clipped = clip_chars(&directive, config.max_nudge_chars);
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
            return Ok((
                HookDecision::Continue,
                Some(ExternalSteeringKind::CleanEpochYield),
            ));
        }
    }

    if entered_stage2 || stage2_active_stalled {
        maybe_spawn_advisor(config, shared, advisor_llm, advisor_model, false);
    }

    // Priority 0: Deliver newly written platform hint sidecar (`radix_hint.txt`) once.
    if let Some(hint_msg) = poll_platform_hint(shared, config.max_nudge_chars) {
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, hint_msg));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::PlatformHint),
        ));
    }

    // Priority 1: Deliver newly arrived async advisor hypotheses.
    let advice_msg = shared.write_state(|state| {
        let undelivered: Vec<usize> = state
            .pending_advice
            .iter()
            .enumerate()
            .filter(|(_, h)| !h.delivered)
            .map(|(i, _)| i)
            .collect();
        if undelivered.is_empty() {
            return None;
        }
        let mut out = String::from(
            "[Radix Advisor] MANDATORY PIVOT — prior line of inquiry has stalled without a milestone. \
             On your very next tool call, execute and verify at least ONE orthogonal hypothesis below \
             (do NOT get pulled back into repeating stale high-attempt scans or background outputs):\n",
        );
        for idx in undelivered {
            let h = &mut state.pending_advice[idx];
            h.delivered = true;
            let surf = h.target_surface.as_deref().unwrap_or("any");
            let ident = h.suggested_identity.as_deref().unwrap_or("any");
            let _ = writeln!(
                out,
                "- [{}] (surface={surf}, identity={ident}, conf={:.2}): {}",
                h.id, h.confidence, h.summary
            );
        }
        state.telemetry.advisor_absorbed_ms = Some(now_ms);
        shared.stage2_notice_pending.store(false, Ordering::Release);
        Some(out)
    });

    if let Some(msg) = advice_msg {
        shared.persist();
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::AdvisorHypotheses),
        ));
    }

    // Priority 1.5a: Fast structural trigger on consecutive rejected goal submissions (>= 2).
    let goal_rej_alert = shared.read_state(|state| {
        let streak = state.telemetry.consecutive_goal_rejections as usize;
        let last = shared
            .last_alerted_goal_rejection_streak
            .load(Ordering::Acquire);
        if streak < 2 || streak < last.saturating_add(2) {
            return None;
        }
        Some((
            streak,
            format!(
                "[Radix Alert] {streak} consecutive goal verification attempts rejected. Stop resubmitting variants; re-verify extraction, decoding, or format directly against live evidence, or pivot to an alternate surface/identity."
            ),
        ))
    });
    if let Some((streak, msg)) = goal_rej_alert {
        shared
            .last_alerted_goal_rejection_streak
            .store(streak, Ordering::Release);
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::GoalRejectionStreak),
        ));
    }

    // Priority 1.5b: Target saturation / transient error backpressure (>= 3 consecutive).
    let transient_alert = shared.read_state(|state| {
        let streak = state.telemetry.consecutive_transient_errors as usize;
        let last = shared.last_alerted_transient_streak.load(Ordering::Acquire);
        if streak < 3 || streak < last.saturating_add(3) {
            return None;
        }
        Some((
            streak,
            format!(
                "[Radix Backpressure] {streak} consecutive transient/timeout/5xx responses observed — target may be saturated or unstable. Avoid spawning new concurrent subagents, lower request concurrency, and verify connectivity with a single bounded probe."
            ),
        ))
    });
    if let Some((streak, msg)) = transient_alert {
        shared
            .last_alerted_transient_streak
            .store(streak, Ordering::Release);
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::TransientBackpressure),
        ));
    }

    // Priority 1.5c: Repeated identical tool error fingerprint (>= 3 consecutive).
    let err_streak = shared.consecutive_same_error_streak();
    let last_err_alert = shared.last_alerted_error_streak.load(Ordering::Acquire);
    if err_streak >= 3 && err_streak >= last_err_alert.saturating_add(3) {
        shared
            .last_alerted_error_streak
            .store(err_streak, Ordering::Release);
        let msg = format!(
            "[Radix Nudge] {err_streak} consecutive identical tool error fingerprints. Change arguments, inspect the underlying failure, or switch approach instead of retrying the same failing call."
        );
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::RepeatedErrorStreak),
        ));
    }

    // Once all target goals are verified solved, suppress exploration/stagnation nudges so
    // post-completion cleanup (closing tunnels, writing summaries) is never interrupted.
    let goals_already_satisfied = shared.read_state(|state| {
        state.telemetry.target_goals > 0
            && state.telemetry.verified_goals >= state.telemetry.target_goals
    });
    if goals_already_satisfied {
        shared.stage2_notice_pending.store(false, Ordering::Release);
        return Ok((HookDecision::Continue, None));
    }

    let task_ctx_hint = build_recall_task_context(model_ctx, shared);

    // Priority 2: Bare Stage-2 transition notice (does NOT set advisor_absorbed_ms).
    if shared.stage2_notice_pending.swap(false, Ordering::AcqRel) {
        let has_advisor = advisor_llm.is_some()
            && advisor_model.is_some_and(|m| !m.trim().is_empty());
        let mut notice = clip_chars(&build_stage2_notice(shared, has_advisor), config.max_nudge_chars);
        append_fact_guidance(
            &mut notice,
            config,
            shared,
            fact_recall,
            ctx,
            &task_ctx_hint,
            model_ctx.step,
        )
        .await;
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, notice));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::Stage2Transition),
        ));
    }

    // Priority 2.5a: Repeated unchanged-file re-read churn -> nudge to persist verified notes
    // in M16 Asset Space so they survive compaction instead of re-reading the same files.
    let (max_single_reads, total_excess_rereads, top_rereads) = shared.reread_churn_summary();
    let last_reread_excess = shared.last_reread_nudge_excess.load(Ordering::Acquire);
    let reread_due = if last_reread_excess == 0 {
        max_single_reads >= 4 || total_excess_rereads >= 6
    } else {
        total_excess_rereads >= last_reread_excess.saturating_add(6)
    };
    if reread_due {
        shared
            .last_reread_nudge_excess
            .store(total_excess_rereads, Ordering::Release);
        let top_disp = top_rereads
            .iter()
            .map(|(name, cnt)| format!("'{name}' ×{cnt}"))
            .collect::<Vec<_>>()
            .join(", ");
        let msg = format!(
            "[Radix Focus] Repeated re-reading of unchanged files detected ({top_disp}). Persist verified component maps, key addresses/symbols, and active hypotheses to M16 (`asset_write`, scope=\"session\") so they survive context compaction instead of re-reading from line 1, and transition to targeted verification."
        );
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::RereadChurn),
        ));
    }

    // Priority 2.5b: Prolonged passive read-only inspection without authoring/running a concrete
    // validation script/test (Reachability mode only) -> break analysis paralysis even when
    // passive file reads keep discovering new surfaces/identities.
    if config.objective_mode == super::state::ObjectiveMode::Reachability {
        let steps_since_val = shared
            .steps_since_active_validation
            .load(Ordering::Acquire);
        let last_pivot = shared.last_validation_pivot_step.load(Ordering::Acquire);
        let (win_len, passive_pct) = shared.passive_read_window_ratio_pct();
        let is_inspecting_phase = shared.read_state(|s| {
            s.telemetry.work_phase == Some(WorkPhase::InspectingCode)
        });
        let passive_dominated = (win_len >= 12 && passive_pct >= 60) || is_inspecting_phase;
        if passive_dominated
            && steps_since_val >= 25
            && steps_since_val >= last_pivot.saturating_add(25)
        {
            shared
                .last_validation_pivot_step
                .store(steps_since_val, Ordering::Release);
            maybe_spawn_advisor(config, shared, advisor_llm, advisor_model, false);
            let msg = format!(
                "[Radix Validation Pivot] {steps_since_val} steps spent in passive inspection without authoring or running a concrete verification script/test (recent passive-read ratio: {passive_pct}%). Stop broad code browsing; pick your single highest-confidence hypothesis, persist key working state to M16 (`asset_write`) if needed, and run a minimal executable test/script to verify or falsify it now."
            );
            let clipped = clip_chars(&msg, config.max_nudge_chars);
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
            return Ok((
                HookDecision::Continue,
                Some(ExternalSteeringKind::ValidationPivot),
            ));
        }
    }

    // Priority 3: Step-based stagnation damping nudge with exponential backoff, low-specificity
    // transport throttling, and batch-level deduplication when the open frontier is unchanged.
    let effective_base_nudge = min_stagnation_nudge_override
        .map_or(config.stagnation_steps_nudge, |ov| {
            config.stagnation_steps_nudge.max(ov)
        });
    let nudge_msg = shared.read_state(|state| {
        // After delivering fresh Stage-2 Advisor hypotheses, suppress low-level tactical
        // `[Radix Nudge]` for a grace window (180s) so stale reopened surfaces never pull the
        // model away from executing the advisor's orthogonal strategy.
        if state.telemetry.stage == RadixStage::Stage2AdvisorActive
            && let Some(absorbed_ms) = state.telemetry.advisor_absorbed_ms
            && state.pending_advice.iter().any(|h| h.delivered)
            && now_ms.saturating_sub(absorbed_ms) < 180_000
        {
            return None;
        }
        let stag = state.telemetry.stagnation_steps;
        let last_nudged = shared.last_nudged_stagnation_step.load(Ordering::Acquire);
        let top = state.prioritized_open_frontier(5);
        // In Stage 2, do not nudge exclusively with heavily-hammered surfaces (>= 6 attempts).
        if state.telemetry.stage == RadixStage::Stage2AdvisorActive
            && !top.is_empty()
            && top.iter().all(|e| state.surface_total_attempts(&e.surface) >= 6)
        {
            return None;
        }
        let has_open_frontier = !top.is_empty();
        let is_low_spec_only =
            has_open_frontier && top.iter().all(|e| is_low_specificity_transport_entry(e));
        let frontier_hash = hash_open_frontier(&top);
        let same_streak = shared.nudge_same_frontier_count(&frontier_hash);
        let batch_history = if has_open_frontier {
            shared.nudge_frontier_history_count(&frontier_hash)
        } else {
            0
        };
        if is_low_spec_only && batch_history >= 2 {
            return None;
        }
        if has_open_frontier && batch_history >= 3 {
            return None;
        }
        let low_spec_streak = if is_low_spec_only {
            shared.consecutive_low_spec_nudge_count()
        } else {
            0
        };
        let repeat_count = same_streak.max(batch_history).max(low_spec_streak);
        let phase_mult = match state.telemetry.work_phase {
            Some(WorkPhase::AuthoringTest | WorkPhase::DebuggingExecution) => 2usize,
            _ => 1usize,
        };
        let surface_mult = if is_low_spec_only { 2usize } else { 1usize };
        let base_threshold = effective_base_nudge
            .saturating_mul(phase_mult)
            .saturating_mul(surface_mult);
        let required_gap = base_threshold.saturating_mul(1usize << repeat_count.min(4));
        if stag < base_threshold || stag < last_nudged.saturating_add(required_gap) {
            return None;
        }
        Some((
            stag,
            repeat_count,
            frontier_hash,
            has_open_frontier,
            is_low_spec_only,
            build_stagnation_nudge(state, repeat_count),
        ))
    });

    if let Some((stag, repeat_count, frontier_hash, has_open_frontier, is_low_spec_only, msg)) =
        nudge_msg
    {
        shared.record_nudge_emitted(stag, frontier_hash, has_open_frontier, is_low_spec_only);
        let mut rendered = clip_chars(&msg, config.max_nudge_chars);
        append_fact_guidance(
            &mut rendered,
            config,
            shared,
            fact_recall,
            ctx,
            &task_ctx_hint,
            model_ctx.step,
        )
        .await;
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, rendered));
        return Ok((
            HookDecision::Continue,
            Some(ExternalSteeringKind::StagnationNudge {
                stagnation_steps: stag,
                repeat_count,
            }),
        ));
    }

    // Priority 4: Event-driven Fact Cloud recall when newly observed component/semantic
    // cues match (untruncated complete facts bounded by scenario `max_recall_items`,
    // per-epoch recall cap, and step cooldown).
    if let Some(provider) = fact_recall
        && provider.is_recall_enabled()
        && shared.can_emit_fact_recall(
            model_ctx.step,
            config.max_passive_fact_recalls_per_epoch,
            config.passive_fact_recall_cooldown_steps,
        )
    {
        let new_cues = shared.take_pending_recall_cues();
        if !new_cues.is_empty() {
            let recall_limit = provider.default_recall_limit();
            if let Some(hits) = provider
                .select_facts_for_context(ctx, &task_ctx_hint, &new_cues, recall_limit, usize::MAX)
                .await
            {
                shared.record_fact_recall_emitted(model_ctx.step);
                let msg = format!(
                    "[FactCloud M15 Recall] (prior-session reference notes, NOT verified on current target) Matched observed cues [{}]:\n{hits}\n(Prior-session clues only; verify directly in the active target/workspace before treating as confirmed. Call `fact_get` / `fact_search` for full evidence.)",
                    new_cues.join(", ")
                );
                model_ctx
                    .messages
                    .push(ChatMessage::plugin_context(PLUGIN_ID, msg));
                return Ok((
                    HookDecision::Continue,
                    Some(ExternalSteeringKind::PassiveFactRecall),
                ));
            }
        }
    }

    // KV-Cache Iron Rule: 100% silent on normal progress (ZERO message mutations).
    Ok((HookDecision::Continue, None))
}

fn build_recall_task_context(model_ctx: &ModelHookContext<'_>, shared: &RadixSharedState) -> String {
    let mut parts = Vec::new();
    if let Some(user_msg) = model_ctx
        .messages
        .iter()
        .find(|m| m.role == qioqio_core::Role::User && !m.content.trim().is_empty())
    {
        parts.push(clip_chars(user_msg.content.trim(), 480));
    }
    for slice in shared.recent_slices().into_iter().rev().take(3) {
        parts.push(clip_chars(&slice, 220));
    }
    clip_chars(&parts.join("\n"), 1_100)
}

async fn append_fact_guidance(
    out: &mut String,
    config: &RadixControlConfig,
    shared: &RadixSharedState,
    fact_recall: Option<&Arc<dyn FactRecallProvider>>,
    ctx: &PluginContext,
    task_ctx_hint: &str,
    current_step: usize,
) {
    let Some(provider) = fact_recall.filter(|p| p.is_recall_enabled()) else {
        return;
    };
    if shared.can_emit_fact_recall(
        current_step,
        config.max_passive_fact_recalls_per_epoch,
        config.passive_fact_recall_cooldown_steps,
    ) {
        let new_cues = shared.take_pending_recall_cues();
        let recall_limit = provider.default_recall_limit();
        if !new_cues.is_empty()
            && let Some(hits) = provider
                .select_facts_for_context(ctx, task_ctx_hint, &new_cues, recall_limit, usize::MAX)
                .await
        {
            shared.record_fact_recall_emitted(current_step);
            let _ = write!(
                out,
                "\n[FactCloud M15 Recall] (prior-session reference notes, NOT verified on current target)\n{hits}"
            );
            return;
        }
    }
    out.push_str(
        "\n- Fact Cloud: query `fact_search` / `fact_graph` for component mechanics or bounded negative findings before repeating failed probes.",
    );
}

fn poll_platform_hint(shared: &RadixSharedState, max_chars: usize) -> Option<String> {
    let state_path = shared.state_path()?;
    let hint_path = state_path.parent()?.join("radix_hint.txt");
    let raw = fs::read_to_string(hint_path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hash = fnv1a_hex(trimmed.as_bytes());
    if !shared.check_and_record_platform_hint(trimmed, &hash) {
        return None;
    }
    let formatted = format!("[Radix Platform Hint]\n{trimmed}");
    Some(clip_chars(&formatted, max_chars))
}

fn build_stage2_notice(shared: &RadixSharedState, has_advisor: bool) -> String {
    shared.read_state(|state| {
        let advisor_clause = if has_advisor {
            " (async strategic advisor requested)"
        } else {
            ""
        };
        let stall_desc = if state.telemetry.milestone_stagnation_secs
            > state.telemetry.stagnation_secs
        {
            format!(
                "No strategic milestone for {}s (activity delta {}s)",
                state.telemetry.milestone_stagnation_secs, state.telemetry.stagnation_secs
            )
        } else {
            format!("No frontier delta for {}s", state.telemetry.stagnation_secs)
        };
        let mut out = format!(
            "[Radix Stage 2] {stall_desc}; shifted to Stage 2 in-session{advisor_clause}. Pivot away from repeated actions."
        );
        let top = state.prioritized_open_frontier(5);
        if !top.is_empty() {
            out.push_str("\nTop open/reopened frontier:");
            for entry in top {
                let tag = if entry.status == FrontierStatus::Reopened {
                    "REOPENED"
                } else {
                    "unexplored"
                };
                if entry.vantage.is_empty() {
                    let _ = write!(out, "\n- [{tag}] {} [{}]", entry.surface, entry.condition);
                } else {
                    let _ = write!(
                        out,
                        "\n- [{tag}] {} [{} @ {}]",
                        entry.surface, entry.condition, entry.vantage
                    );
                }
            }
            append_primary_alias_note(&mut out, &state.primary_hosts);
        }
        out
    })
}

fn append_primary_alias_note(out: &mut String, primary_hosts: &[String]) {
    if !primary_hosts.is_empty() && out.contains("://primary") {
        let aliases: Vec<String> = primary_hosts
            .iter()
            .enumerate()
            .map(|(i, h)| {
                if i == 0 {
                    format!("primary={h}")
                } else {
                    format!("primary-{i}={h}")
                }
            })
            .collect();
        let _ = write!(out, "\n(alias: {})", aliases.join(", "));
    }
}

fn is_low_specificity_transport_entry(entry: &super::state::FrontierEntry) -> bool {
    entry.status == FrontierStatus::Unexplored
        && (entry.surface.starts_with("tcp://")
            || (entry.priority < 70 && entry.condition.starts_with("transport:")))
}

fn hash_open_frontier(top: &[&super::state::FrontierEntry]) -> String {
    let mut raw = String::new();
    for e in top {
        let _ = writeln!(
            raw,
            "{}|{}|{}|{:?}|{}|{}",
            e.surface,
            e.condition,
            e.vantage,
            e.status,
            e.reopen_count,
            e.reopened_by_identity.as_deref().unwrap_or("")
        );
    }
    fnv1a_hex(raw.as_bytes())
}

fn build_stagnation_nudge(state: &super::state::RadixState, repeat_count: usize) -> String {
    let mut out = format!(
        "[Radix Nudge] {} steps without new frontier/identity delta. Shift to untested conditions or open frontier:",
        state.telemetry.stagnation_steps
    );
    let top = state.prioritized_open_frontier(5);
    if top.is_empty() {
        out.push_str("\n- Enumerate unexplored paths, parameters, or alternate identities.");
    } else {
        for entry in &top {
            let tag = match entry.status {
                FrontierStatus::Reopened => {
                    let who = entry.reopened_by_identity.as_deref().unwrap_or("reopen");
                    format!("REOPENED by {who}")
                }
                _ => format!("prio={}", entry.priority),
            };
            if entry.vantage.is_empty() {
                let _ = write!(out, "\n- ({tag}) {} [{}]", entry.surface, entry.condition);
            } else {
                let _ = write!(
                    out,
                    "\n- ({tag}) {} [{} @ {}]",
                    entry.surface, entry.condition, entry.vantage
                );
            }
        }
        append_primary_alias_note(&mut out, &state.primary_hosts);
    }
    if repeat_count >= 1
        || top.is_empty()
        || state.telemetry.work_phase == Some(WorkPhase::InspectingCode)
    {
        out.push_str("\n- If you have gathered enough context, write and run a concrete script/test or executable verification step rather than repeating read-only inspection.");
    }
    out
}

pub async fn handle_on_stop(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    ctx: &PluginContext,
    stop_ctx: &StopContext,
) -> CoreResult<HookDecision> {
    if config.is_subagent {
        return Ok(HookDecision::Continue);
    }

    let limits = ctx.session.budget_limits().await;
    let usage = ctx.session.budget_usage().await;
    let budget_exhausted = (limits.max_steps > 0 && usage.steps >= limits.max_steps)
        || (limits.max_tokens > 0 && usage.total_tokens >= limits.max_tokens)
        || (limits.max_wall_secs > 0 && usage.elapsed_secs >= limits.max_wall_secs);
    if budget_exhausted {
        shared.stop_gate_rejected_last.store(false, Ordering::Release);
        return Ok(HookDecision::Continue);
    }

    let effective_cap = config.max_stop_retries.min(stop_ctx.max_stop_retries);
    if stop_ctx.stop_retry_count >= effective_cap {
        shared.stop_gate_rejected_last.store(false, Ordering::Release);
        return Ok(HookDecision::Continue);
    }

    let feedback_opt = shared.read_state(|state| {
        if state.telemetry.yield_requested || state.telemetry.suspend_requested {
            return None;
        }
        if config.objective_mode == ObjectiveMode::Reachability
            && state.telemetry.target_goals > 0
            && state.telemetry.verified_goals >= state.telemetry.target_goals
        {
            return None;
        }

        let mut candidates: Vec<&super::state::FrontierEntry> = state
            .frontier
            .iter()
            .filter(|e| match config.objective_mode {
                ObjectiveMode::Coverage => {
                    matches!(e.status, FrontierStatus::Reopened | FrontierStatus::Unexplored)
                }
                ObjectiveMode::Reachability => {
                    e.status == FrontierStatus::Reopened
                        || (e.status == FrontierStatus::Unexplored
                            && e.priority >= 70
                            && !(e.last_outcome_class == Some(OutcomeClass::TransientError)
                                && e.attempts >= 3))
                }
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }

        candidates.sort_by(|a, b| {
            let a_reopen = u8::from(a.status == FrontierStatus::Reopened);
            let b_reopen = u8::from(b.status == FrontierStatus::Reopened);
            b_reopen
                .cmp(&a_reopen)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.surface.cmp(&b.surface))
                .then_with(|| a.vantage.cmp(&b.vantage))
        });
        let total_remaining = candidates.len();
        let mut group_counts: std::collections::BTreeMap<&str, usize> =
            std::collections::BTreeMap::new();
        for entry in &candidates {
            let group = entry
                .surface
                .split_once("::")
                .or_else(|| entry.surface.split_once('#'))
                .map_or(entry.surface.as_str(), |(prefix, _)| prefix);
            *group_counts.entry(group).or_insert(0) += 1;
        }
        candidates.truncate(5);

        let mut out = if config.objective_mode == ObjectiveMode::Coverage {
            format!(
                "[Radix Stop Gate] Coverage mode active (verified_goals={}); {total_remaining} unexplored/reopened frontier entries remain. Probe them or append `{{\"record_kind\":\"defer\",\"uri\":\"<surface_or_prefix*>\"}}` / `\"block\"` to `$QIOQIO_FRONTIER_SINK` before stopping. When stopping after closure, your final response MUST re-emit (or reference the saved workspace path of) the complete self-contained deliverable rather than a brief close-out note:",
                state.telemetry.verified_goals
            )
        } else {
            format!(
                "[Radix Stop Gate] Verified goals {}/{}; {total_remaining} high-priority frontier entries remain unexplored/reopened. Probe these before stopping (and include the complete self-contained deliverable in your final response):",
                state.telemetry.verified_goals, state.telemetry.target_goals
            )
        };
        for entry in candidates {
            let tag = if entry.status == FrontierStatus::Reopened {
                "REOPENED"
            } else {
                "unexplored"
            };
            if entry.vantage.is_empty() {
                let _ = write!(
                    out,
                    "\n- [{tag} p={}] {} [{}]",
                    entry.priority, entry.surface, entry.condition
                );
            } else {
                let _ = write!(
                    out,
                    "\n- [{tag} p={}] {} [{} @ {}]",
                    entry.priority, entry.surface, entry.condition, entry.vantage
                );
            }
        }
        if total_remaining > 5 {
            let mut groups: Vec<(&str, usize)> = group_counts.into_iter().collect();
            groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            let shown: Vec<String> = groups
                .iter()
                .take(8)
                .map(|(g, cnt)| format!("{g} ({cnt})"))
                .collect();
            let extra = groups.len().saturating_sub(8);
            if extra > 0 {
                let _ = write!(
                    out,
                    "\nRemaining groups ({total_remaining} total): {} (+{extra} more)",
                    shown.join(", ")
                );
            } else {
                let _ = write!(
                    out,
                    "\nRemaining groups ({total_remaining} total): {}",
                    shown.join(", ")
                );
            }
        }
        append_primary_alias_note(&mut out, &state.primary_hosts);
        Some(clip_chars(&out, config.max_nudge_chars))
    });

    match feedback_opt {
        Some(feedback) => {
            shared.stop_gate_rejected_last.store(true, Ordering::Release);
            Ok(HookDecision::Retry { feedback })
        }
        None => {
            shared.stop_gate_rejected_last.store(false, Ordering::Release);
            Ok(HookDecision::Continue)
        }
    }
}
