//! Non-blocking async strategic advisor (`glm-5.3`) for `m17_radix_control`.
//!
//! Engaged strictly upon entering `Stage2AdvisorActive` or on requeue (`requeue_count >= 1`).
//! Never executes tools (`tools: Vec::new()`), never blocks `wrap_tool_call` or `before_model`,
//! and marks terminal/unavailable completion so Stage-2 yield never deadlocks.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort};
use serde::Deserialize;

use super::RadixControlConfig;
use super::observer::clip_chars;
use super::semantic_mapper::strip_json_fences;
use super::state::{AdvisorHypothesis, RadixSharedState, RadixStage};

const MAX_BRIEFING_CHARS: usize = 16_000;

struct AdvisorInFlightGuard {
    shared: Arc<RadixSharedState>,
}

impl Drop for AdvisorInFlightGuard {
    fn drop(&mut self) {
        self.shared.advisor_in_flight.store(false, Ordering::Release);
    }
}

#[derive(Debug, Deserialize)]
struct RawHypothesisItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    target_surface: Option<String>,
    #[serde(default)]
    suggested_identity: Option<String>,
    #[serde(default = "default_confidence")]
    confidence: f32,
}

fn default_confidence() -> f32 {
    0.75
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AdvisorPayload {
    Wrapped { hypotheses: Vec<RawHypothesisItem> },
    List(Vec<RawHypothesisItem>),
}

pub fn maybe_spawn_advisor(
    config: &RadixControlConfig,
    shared: &Arc<RadixSharedState>,
    advisor_llm: Option<&Arc<dyn LlmProvider>>,
    advisor_model: Option<&str>,
    force_on_requeue: bool,
) {
    if config.is_subagent {
        return;
    }

    let now_ms = shared.now_ms();
    let (can_invoke, cap_exhausted_without_absorb) = shared.read_state(|s| {
        if !force_on_requeue && s.telemetry.stage != RadixStage::Stage2AdvisorActive {
            return (false, false);
        }
        if s.telemetry.advisor_invocations >= config.max_advisor_calls_per_stage {
            let needs_terminal = s.telemetry.advisor_absorbed_ms.is_none()
                && !shared.advisor_in_flight.load(Ordering::Acquire)
                && !s.pending_advice.iter().any(|h| !h.delivered);
            return (false, needs_terminal);
        }
        if !force_on_requeue
            && let Some(last_ms) = s.telemetry.last_advisor_call_ms
            && (now_ms.saturating_sub(last_ms) / 1000) < config.advisor_cooldown_secs
        {
            return (false, false);
        }
        (true, false)
    });
    if !can_invoke {
        if cap_exhausted_without_absorb {
            mark_advisor_terminal_unavailable(shared, now_ms);
        }
        return;
    }

    let Some(llm) = advisor_llm else {
        mark_advisor_terminal_unavailable(shared, now_ms);
        return;
    };
    let Some(model) = advisor_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
    else {
        mark_advisor_terminal_unavailable(shared, now_ms);
        return;
    };

    if shared
        .advisor_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    shared
        .advisor_terminal_no_items
        .store(false, Ordering::Release);

    shared.write_state(|s| {
        s.telemetry.advisor_invocations = s.telemetry.advisor_invocations.saturating_add(1);
        s.telemetry.last_advisor_call_ms = Some(now_ms);
    });
    shared.persist();

    let briefing = build_advisor_briefing(shared);
    let shared_cloned = Arc::clone(shared);
    let llm_cloned = Arc::clone(llm);

    let handle = tokio::spawn(async move {
        let _guard = AdvisorInFlightGuard {
            shared: Arc::clone(&shared_cloned),
        };
        let req = LlmRequest {
            model,
            static_system_prefix: ADVISOR_SYSTEM_PROMPT.to_owned(),
            messages: vec![ChatMessage::user(briefing)],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: Some(ReasoningEffort::Medium),
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: Some(45_000),
        };

        let result = tokio::time::timeout(Duration::from_secs(50), llm_cloned.complete(req)).await;
        if shared_cloned.is_cancelled() {
            return;
        }
        let done_ms = shared_cloned.now_ms();
        match result {
            Ok(Ok(resp)) => {
                let items = parse_advisor_hypotheses(&resp.content);
                if items.is_empty() {
                    mark_advisor_terminal_unavailable(&shared_cloned, done_ms);
                } else {
                    let pushed = shared_cloned.write_state(|s| {
                        let mut count = 0usize;
                        for item in items {
                            while s.pending_advice.len() >= 12 {
                                if let Some(pos) = s.pending_advice.iter().position(|h| h.delivered)
                                {
                                    s.pending_advice.remove(pos);
                                } else {
                                    break;
                                }
                            }
                            if s.pending_advice.len() < 12 {
                                s.pending_advice.push(item);
                                count += 1;
                            }
                        }
                        count
                    });
                    if pushed == 0 {
                        mark_advisor_terminal_unavailable(&shared_cloned, done_ms);
                    } else {
                        shared_cloned
                            .advisor_terminal_no_items
                            .store(false, Ordering::Release);
                        shared_cloned.persist();
                    }
                }
            }
            Ok(Err(_)) | Err(_) => {
                mark_advisor_terminal_unavailable(&shared_cloned, done_ms);
            }
        }
    });
    shared.track_bg_task(handle);
}

fn mark_advisor_terminal_unavailable(shared: &RadixSharedState, now_ms: u64) {
    shared
        .advisor_terminal_no_items
        .store(true, Ordering::Release);
    shared.write_state(|s| {
        if s.telemetry.advisor_absorbed_ms.is_none() {
            s.telemetry.advisor_absorbed_ms = Some(now_ms);
        }
    });
    shared.persist();
}

const ADVISOR_SYSTEM_PROMPT: &str = "\
You are a read-only strategic advisor reviewing structured conditional state and raw evidence \
slices for a stalled investigation. Propose 1 to 3 concrete, high-signal hypotheses focusing on \
untested (surface, identity, condition) combinations, newly reopened access-denied paths, or \
alternative mechanisms. NEVER write unconditional negative impossibility claims (never claim a \
surface is impossible or completely immune). Output JSON ONLY:\n\
{\"hypotheses\":[{\"id\":\"h1\",\"summary\":\"...\",\"target_surface\":\"...\",\
\"suggested_identity\":\"...\",\"confidence\":0.8}]}";

fn build_advisor_briefing(shared: &RadixSharedState) -> String {
    let mut out = String::new();
    let slices = shared.recent_slices();
    shared.read_state(|s| {
        let _ = writeln!(
            out,
            "State: stage={}, epoch={}, steps={}, verified_goals={}/{}, requeue={}, goal_rejections={}, transient_errors={}",
            s.telemetry.stage.as_str(),
            s.telemetry.progress_epoch,
            s.telemetry.total_steps,
            s.telemetry.verified_goals,
            s.telemetry.target_goals,
            s.telemetry.requeue_count,
            s.telemetry.consecutive_goal_rejections,
            s.telemetry.consecutive_transient_errors,
        );
        if !s.primary_hosts.is_empty() {
            let aliases: Vec<String> = s
                .primary_hosts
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
            let _ = writeln!(out, "Primary host aliases: {}", aliases.join(", "));
        }

        let _ = writeln!(out, "\nDiscovered identities ({}):", s.identities.len());
        for id in &s.identities {
            let stale_tag = if id.stale { ", STALE - re-authenticate" } else { "" };
            let _ = writeln!(
                out,
                "- {} (kind={}, label={}{stale_tag})",
                id.id, id.kind, id.label
            );
        }

        let _ = writeln!(out, "\nConditional observations (latest 24):");
        for obs in s.observations.iter().rev().take(24) {
            let code_disp = obs
                .outcome_code
                .map_or_else(|| "-".to_owned(), |c| c.to_string());
            let _ = writeln!(
                out,
                "- ({}, identity={}, cond={}) -> {} ({code_disp}) [{}]",
                obs.surface,
                obs.identity,
                obs.condition,
                obs.outcome_class.as_str(),
                obs.raw_evidence_ref
            );
        }

        let _ = writeln!(out, "\nOpen / Reopened frontier (top 15):");
        for f in s.prioritized_open_frontier(15) {
            let _ = writeln!(
                out,
                "- {} [{}] prio={} status={:?} attempts={}",
                f.surface, f.condition, f.priority, f.status, f.attempts
            );
        }

        if !s.verified_assets.is_empty() {
            let _ = writeln!(out, "\nVerified assets (latest 15):");
            for asset in s.verified_assets.iter().rev().take(15) {
                let _ = writeln!(out, "- {asset}");
            }
        }
    });

    if let Some(hint) = shared.latest_platform_hint() {
        let _ = writeln!(out, "\nPlatform Hint:\n{hint}");
    }

    if !slices.is_empty() {
        out.push_str("\nRecent raw evidence slices:\n");
        for slice in slices {
            let _ = writeln!(out, "{slice}");
        }
    }
    clip_chars(&out, MAX_BRIEFING_CHARS)
}

pub fn parse_advisor_hypotheses(raw: &str) -> Vec<AdvisorHypothesis> {
    let cleaned = strip_json_fences(raw);
    if cleaned.is_empty() {
        return Vec::new();
    }

    if let Ok(payload) = serde_json::from_str::<AdvisorPayload>(cleaned) {
        let raw_items = match payload {
            AdvisorPayload::Wrapped { hypotheses } => hypotheses,
            AdvisorPayload::List(list) => list,
        };
        let parsed: Vec<AdvisorHypothesis> = raw_items
            .into_iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let summary = item.summary.trim();
                if summary.is_empty() {
                    return None;
                }
                let id = if item.id.trim().is_empty() {
                    format!("h{}", idx + 1)
                } else {
                    item.id.trim().to_owned()
                };
                Some(AdvisorHypothesis {
                    id,
                    summary: clip_chars(summary, 360),
                    target_surface: item.target_surface.filter(|s| !s.trim().is_empty()),
                    suggested_identity: item.suggested_identity.filter(|s| !s.trim().is_empty()),
                    confidence: item.confidence.clamp(0.0, 1.0),
                    delivered: false,
                })
            })
            .take(3)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }

    // Fallback: compact 3-line extract when provider returned plain non-empty text.
    cleaned
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('{') && !l.starts_with('}'))
        .take(3)
        .enumerate()
        .map(|(idx, line)| AdvisorHypothesis {
            id: format!("h{}", idx + 1),
            summary: clip_chars(line, 360),
            target_surface: None,
            suggested_identity: None,
            confidence: 0.5,
            delivered: false,
        })
        .collect()
}
