//! Cybernetic `before_model` (KV-cache-preserving tail injection + stage clock)
//! and `on_stop` (Active SLAM stop gate) controller for `m17_radix_control`.

use std::fmt::Write as _;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use qioqio_core::{
    ChatMessage, CoreResult, HookDecision, LlmProvider, ModelHookContext, PluginContext,
    StopContext, fnv1a_hex,
};

use super::advisor::maybe_spawn_advisor;
use super::observer::clip_chars;
use super::state::{FrontierStatus, RadixSharedState, RadixStage};
use super::{PLUGIN_ID, RadixControlConfig};
use crate::state_bridge::{FactRecallProvider, MAX_FACT_RECALL_CHARS};

const MAX_PASSIVE_FACT_RECALLS: usize = 4;

#[allow(clippy::too_many_arguments)]
pub fn handle_before_model(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    advisor_llm: Option<&Arc<dyn LlmProvider>>,
    advisor_model: Option<&str>,
    fact_recall: Option<&Arc<dyn FactRecallProvider>>,
    ctx: &PluginContext,
    model_ctx: &mut ModelHookContext<'_>,
) -> CoreResult<HookDecision> {
    if config.is_subagent {
        return Ok(HookDecision::Continue);
    }

    let now_ms = shared.now_ms();
    let (entered_stage2, stage2_active_stalled, state_changed) = shared.write_state(|state| {
        let stag_secs = now_ms.saturating_sub(state.telemetry.last_progress_ms) / 1000;
        state.telemetry.stagnation_secs = stag_secs;

        let stage2_thresh = if state.telemetry.target_goals >= 2 {
            config.stage2_trigger_secs_multi
        } else {
            config.stage2_trigger_secs_single
        };
        let yield_thresh = if state.telemetry.target_goals >= 2 {
            config.yield_stagnation_secs_multi
        } else {
            config.yield_stagnation_secs_single
        };

        let mut entered_s2 = false;
        let mut changed = false;

        let goal_rej_fast = state.telemetry.consecutive_goal_rejections >= 2;
        if state.telemetry.stage == RadixStage::Stage1Fast
            && (stag_secs >= stage2_thresh || goal_rej_fast)
        {
            state.telemetry.stage = RadixStage::Stage2AdvisorActive;
            state.telemetry.stage2_entered_ms = Some(now_ms);
            state.telemetry.advisor_absorbed_ms = None;
            if !goal_rej_fast {
                shared.stage2_notice_pending.store(true, Ordering::Release);
            }
            entered_s2 = true;
            changed = true;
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
            && stag_secs >= yield_thresh
            && !state.telemetry.yield_requested
        {
            state.telemetry.stage = RadixStage::YieldSuggested;
            state.telemetry.yield_requested = true;
            changed = true;
        }

        let s2_stalled = state.telemetry.stage == RadixStage::Stage2AdvisorActive
            && stag_secs >= stage2_thresh;
        (entered_s2, s2_stalled, changed)
    });

    if state_changed {
        shared.persist();
    }

    if entered_stage2 || stage2_active_stalled {
        maybe_spawn_advisor(config, shared, advisor_llm, advisor_model, false);
    }

    // Priority 0: Deliver newly written platform hint sidecar (`radix_hint.txt`) once.
    if let Some(hint_msg) = poll_platform_hint(shared, config.max_nudge_chars) {
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, hint_msg));
        return Ok(HookDecision::Continue);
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
        let mut out = String::from("[Radix Advisor] Strategic hypotheses:\n");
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
        return Ok(HookDecision::Continue);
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
        return Ok(HookDecision::Continue);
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
        return Ok(HookDecision::Continue);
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
        return Ok(HookDecision::Continue);
    }

    // Priority 2: Bare Stage-2 transition notice (does NOT set advisor_absorbed_ms).
    if shared.stage2_notice_pending.swap(false, Ordering::AcqRel) {
        let mut notice = build_stage2_notice(shared);
        append_fact_guidance(&mut notice, shared, fact_recall, ctx, 450);
        let clipped = clip_chars(&notice, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok(HookDecision::Continue);
    }

    // Priority 3: Step-based stagnation damping nudge.
    let nudge_msg = shared.read_state(|state| {
        let stag = state.telemetry.stagnation_steps;
        let last_nudged = shared.last_nudged_stagnation_step.load(Ordering::Acquire);
        if stag < config.stagnation_steps_nudge
            || stag < last_nudged.saturating_add(config.stagnation_steps_nudge)
        {
            return None;
        }
        Some((stag, build_stagnation_nudge(state)))
    });

    if let Some((stag, mut msg)) = nudge_msg {
        shared
            .last_nudged_stagnation_step
            .store(stag, Ordering::Release);
        append_fact_guidance(&mut msg, shared, fact_recall, ctx, 450);
        let clipped = clip_chars(&msg, config.max_nudge_chars);
        model_ctx
            .messages
            .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        return Ok(HookDecision::Continue);
    }

    // Priority 4: Event-driven compact Fact Cloud recall when newly observed component cues match.
    // Strictly silent (zero message mutation) if disabled or no new cues match authorized read vaults.
    if let Some(provider) = fact_recall
        && provider.is_recall_enabled()
        && shared.fact_recalls_emitted.load(Ordering::Acquire) < MAX_PASSIVE_FACT_RECALLS
    {
        let new_cues = shared.take_pending_recall_cues();
        if !new_cues.is_empty() {
            let cap = MAX_FACT_RECALL_CHARS.min(config.max_nudge_chars);
            if let Some(hits) = provider.recall_compact(ctx, &new_cues, 3, cap) {
                shared.fact_recalls_emitted.fetch_add(1, Ordering::AcqRel);
                let msg = format!(
                    "[FactCloud M15 Recall] Matched observed cues [{}]:\n{hits}\n(Treat as scope-bounded clues; call `fact_get` / `fact_search` for full evidence.)",
                    new_cues.join(", ")
                );
                let clipped = clip_chars(&msg, config.max_nudge_chars);
                model_ctx
                    .messages
                    .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
                return Ok(HookDecision::Continue);
            }
        }
    }

    // KV-Cache Iron Rule: 100% silent on normal progress (ZERO message mutations).
    Ok(HookDecision::Continue)
}

fn append_fact_guidance(
    out: &mut String,
    shared: &RadixSharedState,
    fact_recall: Option<&Arc<dyn FactRecallProvider>>,
    ctx: &PluginContext,
    max_recall_chars: usize,
) {
    let Some(provider) = fact_recall.filter(|p| p.is_recall_enabled()) else {
        return;
    };
    if shared.fact_recalls_emitted.load(Ordering::Acquire) < MAX_PASSIVE_FACT_RECALLS {
        let new_cues = shared.take_pending_recall_cues();
        if !new_cues.is_empty()
            && let Some(hits) = provider.recall_compact(ctx, &new_cues, 2, max_recall_chars)
        {
            shared.fact_recalls_emitted.fetch_add(1, Ordering::AcqRel);
            let _ = write!(out, "\n[FactCloud M15 Recall]\n{hits}");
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

fn build_stage2_notice(shared: &RadixSharedState) -> String {
    shared.read_state(|state| {
        let mut out = format!(
            "[Radix Stage 2] No frontier delta for {}s; shifted to Stage 2 in-session (async strategic advisor requested). Pivot away from repeated actions.",
            state.telemetry.stagnation_secs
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
                let _ = write!(out, "\n- [{tag}] {} [{}]", entry.surface, entry.condition);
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

fn build_stagnation_nudge(state: &super::state::RadixState) -> String {
    let mut out = format!(
        "[Radix Nudge] {} steps without new frontier/identity delta. Shift to untested conditions or open frontier:",
        state.telemetry.stagnation_steps
    );
    let top = state.prioritized_open_frontier(5);
    if top.is_empty() {
        out.push_str("\n- Enumerate unexplored paths, parameters, or alternate identities.");
    } else {
        for entry in top {
            let tag = match entry.status {
                FrontierStatus::Reopened => {
                    let who = entry.reopened_by_identity.as_deref().unwrap_or("reopen");
                    format!("REOPENED by {who}")
                }
                _ => format!("prio={}", entry.priority),
            };
            let _ = write!(out, "\n- ({tag}) {} [{}]", entry.surface, entry.condition);
        }
        append_primary_alias_note(&mut out, &state.primary_hosts);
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
        return Ok(HookDecision::Continue);
    }

    let effective_cap = config.max_stop_retries.min(stop_ctx.max_stop_retries);
    if stop_ctx.stop_retry_count >= effective_cap {
        return Ok(HookDecision::Continue);
    }

    let feedback_opt = shared.read_state(|state| {
        if state.telemetry.yield_requested {
            return None;
        }
        if state.telemetry.target_goals > 0
            && state.telemetry.verified_goals >= state.telemetry.target_goals
        {
            return None;
        }

        let mut candidates: Vec<&super::state::FrontierEntry> = state
            .frontier
            .iter()
            .filter(|e| {
                e.status == FrontierStatus::Reopened
                    || (e.status == FrontierStatus::Unexplored
                        && e.priority >= 70
                        && !(e.last_outcome_class
                            == Some(super::state::OutcomeClass::TransientError)
                            && e.attempts >= 3))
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
        });
        candidates.truncate(5);

        let mut out = format!(
            "[Radix Stop Gate] Verified goals {}/{}; high-priority frontier remains unexplored/reopened. Probe these before stopping:",
            state.telemetry.verified_goals, state.telemetry.target_goals
        );
        for entry in candidates {
            let tag = if entry.status == FrontierStatus::Reopened {
                "REOPENED"
            } else {
                "unexplored"
            };
            let _ = write!(
                out,
                "\n- [{tag} p={}] {} [{}]",
                entry.priority, entry.surface, entry.condition
            );
        }
        append_primary_alias_note(&mut out, &state.primary_hosts);
        Some(clip_chars(&out, config.max_nudge_chars))
    });

    match feedback_opt {
        Some(feedback) => Ok(HookDecision::Retry { feedback }),
        None => Ok(HookDecision::Continue),
    }
}
