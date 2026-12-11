//! De-anchored cross-round continuation handoff & IoC-governed `M04` frontier projection.
//!
//! Ensures cross-round resumes inherit ONLY objective assets at top priority:
//! 1. Active `Verified Facts` bound to `evidence_event_id` (and `.spills/` artifact pointers);
//! 2. Authoritative `FrontierMatrix` coverage & `tried_scopes` ledger ordered by live
//!    `effective_priority` (`ReopenCandidate` > `Uncovered` > decayed `ScopedTried`).
//!
//! Unverified prior-round follow-up hypotheses (`Next-Step` / `TODO` / suggested retries)
//! are strictly demoted onto their owning `(surface_key, dimension)` cell's
//! `pending_hypotheses` list and inherit that cell's `0.25^k` priority decay.

use std::collections::BTreeMap;

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardLayer, BlackboardQuery, BlackboardStore, CoreResult,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::frontier::{
    DEFAULT_PRIORITY, FRONTIER_CELL_PREFIX, FrontierCell, FrontierCellState, FrontierMatrix,
    FrontierTrust,
};
use super::frontier_policy::{
    FrontierWavePhase, PendingHypothesis, TriedScopeRecord, cell_tried_scope_keys,
    compute_effective_priority, is_expandable_scoped_cell, push_pending_hypothesis,
    rank_frontier_queue,
};
use super::governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, PrefixDampingRecord, is_entry_stale,
    load_prefix_damping_map,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveFactRef {
    pub key: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spill_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierQueueItem {
    pub surface_key: String,
    pub dimension: String,
    pub state_label: String,
    pub effective_priority: f64,
    pub zero_gain_streak: u32,
    pub expandable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tried_scopes: Vec<TriedScopeRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_hypotheses: Vec<PendingHypothesis>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContinuationHandoffSnapshot {
    pub phase: FrontierWavePhase,
    pub verified_facts: Vec<ObjectiveFactRef>,
    pub priority_targets: Vec<FrontierQueueItem>,
    pub deferred_scoped_cells: Vec<FrontierQueueItem>,
    pub verified_count: usize,
    pub hard_closed_count: usize,
}

fn clip_inline(s: &str, max_chars: usize) -> String {
    let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn extract_spill_paths_from_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | ']' | '|')) {
        let trimmed = token.trim_matches(|c: char| matches!(c, '(' | '[' | '{' | '}' | ';'));
        if (trimmed.contains(".spills/") || trimmed.contains("/spills/"))
            && !out.iter().any(|p: &String| p == trimmed)
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Separates objective observations from subjective next-step/TODO directives so
/// unverified continuation directives are never placed in top-level imperative slots.
pub fn strip_subjective_directives(raw: &str) -> (String, Vec<String>) {
    const DIRECTIVE_MARKERS: &[&str] = &[
        "next-step:",
        "next step:",
        "next_step:",
        "todo:",
        "to-do:",
        "suggested next",
        "recommend continuing",
        "continue trying",
        "try larger",
        "follow-up:",
        "followup:",
        "hypothesis:",
        "下一步",
        "建议继续",
        "继续尝试",
        "继续爆破",
        "待尝试",
    ];
    let mut objective = Vec::new();
    let mut hypotheses = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if DIRECTIVE_MARKERS.iter().any(|m| low.contains(m)) {
            let cleaned = trimmed
                .trim_start_matches(['-', '*', '•', ' '])
                .to_owned();
            if !cleaned.is_empty() && !hypotheses.iter().any(|h: &String| h == &cleaned) {
                hypotheses.push(cleaned);
            }
        } else {
            objective.push(trimmed.to_owned());
        }
    }
    (objective.join("\n"), hypotheses)
}

/// Attaches a demoted follow-up hypothesis to `(surface_key, dimension)` without
/// boosting priority or resetting `zero_gain_streak`.
pub async fn attach_pending_hypothesis(
    store: &dyn BlackboardStore,
    surface_key: &str,
    dimension: &str,
    hypothesis: &str,
    proposed_scope: Option<&str>,
    source_round: Option<u32>,
    author: &AgentId,
) -> CoreResult<FrontierCell> {
    let (mut cell, _) =
        FrontierMatrix::upsert_cell(store, surface_key, dimension, DEFAULT_PRIORITY, false, author)
            .await?;
    if push_pending_hypothesis(&mut cell, hypothesis, proposed_scope, source_round) {
        cell.updated_at = chrono::Utc::now();
        FrontierMatrix::save_cell(store, &cell, author).await?;
    }
    Ok(cell)
}

fn queue_item_from_cell(
    cell: &FrontierCell,
    effective_priority: f64,
) -> FrontierQueueItem {
    let expandable = matches!(
        cell.state,
        FrontierCellState::ScopedTried {
            expandable: true,
            ..
        }
    );
    FrontierQueueItem {
        surface_key: cell.surface_key.clone(),
        dimension: cell.dimension.clone(),
        state_label: format_frontier_state_label(&cell.state),
        effective_priority,
        zero_gain_streak: cell.zero_gain_streak,
        expandable,
        tried_scopes: cell.tried_scopes.clone(),
        pending_hypotheses: cell.pending_hypotheses.clone(),
    }
}

/// Builds an objective, de-anchored cross-round continuation snapshot from `M04`.
pub async fn build_continuation_handoff(
    store: &dyn BlackboardStore,
) -> CoreResult<ContinuationHandoffSnapshot> {
    let core_entries = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: None,
            prefix: None,
            top_k: 48,
        })
        .await?;
    let mut verified_facts = Vec::new();
    for entry in core_entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if entry.key.starts_with(ASSET_LEASE_KEY_PREFIX)
            && let Ok(asset) = serde_json::from_value::<AssetLeaseRecord>(entry.value.clone())
        {
            if asset.status != AssetStatus::Active {
                continue;
            }
            verified_facts.push(ObjectiveFactRef {
                key: entry.key,
                summary: format!("asset[{}] {} = {}", asset.kind, asset.id, asset.handle),
                evidence_event_id: asset.evidence_event_id,
                spill_paths: Vec::new(),
            });
            continue;
        }
        let evidence_event_id = entry
            .value
            .get("evidence_event_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let serialized = match &entry.value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let spill_paths = extract_spill_paths_from_text(&serialized);
        verified_facts.push(ObjectiveFactRef {
            key: entry.key,
            summary: clip_inline(&serialized, 180),
            evidence_event_id,
            spill_paths,
        });
    }

    let cells = FrontierMatrix::load_all(store).await?;
    let prefix_map = load_prefix_damping_map(store).await?;
    let mut verified_count = 0usize;
    let mut hard_closed_count = 0usize;
    let mut deferred_scoped_cells = Vec::new();

    for cell in &cells {
        match &cell.state {
            FrontierCellState::Verified { .. } => verified_count += 1,
            FrontierCellState::HardClosed { .. } => hard_closed_count += 1,
            FrontierCellState::ScopedTried { .. } => {
                let prio = compute_effective_priority(cell, &prefix_map);
                deferred_scoped_cells.push(queue_item_from_cell(cell, prio));
            }
            _ => {}
        }
    }
    deferred_scoped_cells.sort_by(|a, b| {
        b.effective_priority
            .total_cmp(&a.effective_priority)
            .then_with(|| a.surface_key.cmp(&b.surface_key))
            .then_with(|| a.dimension.cmp(&b.dimension))
    });

    let (phase, ranked) = rank_frontier_queue(cells, &prefix_map);
    let priority_targets = ranked
        .into_iter()
        .map(|(prio, cell)| queue_item_from_cell(&cell, prio))
        .collect();

    Ok(ContinuationHandoffSnapshot {
        phase,
        verified_facts,
        priority_targets,
        deferred_scoped_cells,
        verified_count,
        hard_closed_count,
    })
}

/// Renders an objective, de-anchored continuation handoff prompt block.
pub fn render_continuation_handoff_prompt(snap: &ContinuationHandoffSnapshot) -> String {
    let mut sections = Vec::new();
    sections.push(format!(
        "[Objective Continuation State | phase={}]",
        snap.phase.as_str()
    ));

    if !snap.verified_facts.is_empty() {
        let mut lines = vec!["[Verified Facts & Spills]".to_owned()];
        for fact in snap.verified_facts.iter().take(16) {
            let ev = fact
                .evidence_event_id
                .as_deref()
                .map(|id| format!(" (evidence={id})"))
                .unwrap_or_default();
            let spills = if fact.spill_paths.is_empty() {
                String::new()
            } else {
                format!(" [spills: {}]", fact.spill_paths.join(", "))
            };
            lines.push(format!("- {}: {}{}{}", fact.key, fact.summary, ev, spills));
        }
        sections.push(lines.join("\n"));
    }

    if !snap.priority_targets.is_empty() {
        let header = match snap.phase {
            FrontierWavePhase::BreadthFirst => {
                "[Priority Frontier Queue — Uncovered / ReopenCandidate First]"
            }
            FrontierWavePhase::DeepeningRecall => {
                "[Priority Frontier Queue — Phase 2 Deepening Recall (Use Non-Overlapping Scopes)]"
            }
            FrontierWavePhase::Exhausted => "[Priority Frontier Queue — Exhausted]",
        };
        let mut lines = vec![header.to_owned()];
        for item in snap.priority_targets.iter().take(8) {
            lines.push(format!(
                "- {} [{}] state={} prio={:.4}",
                item.surface_key, item.dimension, item.state_label, item.effective_priority
            ));
        }
        sections.push(lines.join("\n"));
    }

    if !snap.deferred_scoped_cells.is_empty() {
        let mut lines = vec![
            "[Deferred ScopedTried Tail — Subsets Tested, Lower Priority Behind Uncovered Surfaces]"
                .to_owned(),
        ];
        for item in snap.deferred_scoped_cells.iter().take(10) {
            let tried = if item.tried_scopes.is_empty() {
                "scoped".to_owned()
            } else {
                item.tried_scopes
                    .iter()
                    .map(|r| format!("{}@{}", r.scope_key, r.evidence_event_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let hyp_part = if item.pending_hypotheses.is_empty() {
                String::new()
            } else {
                let hyps: Vec<&str> = item
                    .pending_hypotheses
                    .iter()
                    .map(|h| h.hypothesis.as_str())
                    .collect();
                format!(" | deferred_hypotheses=[{}]", hyps.join("; "))
            };
            lines.push(format!(
                "- {} [{}] prio={:.4} streak={} expandable={} tried=[{}]{}",
                item.surface_key,
                item.dimension,
                item.effective_priority,
                item.zero_gain_streak,
                item.expandable,
                tried,
                hyp_part
            ));
        }
        sections.push(lines.join("\n"));
    }

    sections.join("\n\n")
}

pub(crate) fn format_frontier_state_label(state: &FrontierCellState) -> String {
    match state {
        FrontierCellState::Uncovered => "uncovered".to_owned(),
        FrontierCellState::InProgress { .. } => "in_progress".to_owned(),
        FrontierCellState::Verified { .. } => "verified".to_owned(),
        FrontierCellState::HardClosed { .. } => "hard_closed".to_owned(),
        FrontierCellState::ScopedTried {
            scopes,
            expandable,
            attempts,
            ..
        } => {
            let exp_tag = if *expandable { ",expandable" } else { "" };
            if scopes.is_empty() {
                format!("scoped_tried({attempts}{exp_tag})")
            } else {
                let s: Vec<&str> = scopes.iter().map(String::as_str).collect();
                format!("scoped_tried({};{attempts}{exp_tag})", s.join(","))
            }
        }
        FrontierCellState::EnvError { retries, .. } => format!("env_error({retries})"),
        FrontierCellState::ReopenCandidate { reason, .. } => {
            format!("reopen({})", clip_inline(reason, 48))
        }
    }
}

pub(crate) fn format_frontier_cell_line(
    cell: &FrontierCell,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> String {
    let eff_prio = compute_effective_priority(cell, prefix_map);
    let mut flags = Vec::new();
    if cell.is_decoy_candidate {
        flags.push("decoy");
    }
    if cell.circuit_broken {
        flags.push("cap_reached");
    }
    let flag_suffix = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join(","))
    };

    let prio_str = if cell.zero_gain_streak > 0 {
        format!("{eff_prio:.4}")
    } else {
        format!("{eff_prio:.2}")
    };

    let streak_suffix = if cell.zero_gain_streak > 0 {
        format!(" zero_gain={}", cell.zero_gain_streak)
    } else {
        String::new()
    };

    let is_decayed_scoped = matches!(cell.state, FrontierCellState::ScopedTried { .. })
        && cell.zero_gain_streak > 0;

    // Suppress subjective continuation directives from decayed ScopedTried notes so
    // prior-round hypotheses cannot anchor top-level attention.
    let note_suffix = if is_decayed_scoped {
        let tried = cell_tried_scope_keys(cell);
        let tried_note = if tried.is_empty() {
            String::new()
        } else {
            format!(" tried=[{}]", clip_inline(&tried.join(","), 72))
        };
        let hyp_note = if cell.pending_hypotheses.is_empty() {
            String::new()
        } else {
            let hyps: Vec<&str> = cell
                .pending_hypotheses
                .iter()
                .map(|h| h.hypothesis.as_str())
                .collect();
            format!(
                " deferred_hypotheses=[{}]",
                clip_inline(&hyps.join("; "), 72)
            )
        };
        format!("{tried_note}{hyp_note}")
    } else {
        cell.notes
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| {
                let (obj, _) = strip_subjective_directives(n);
                let text = if obj.is_empty() { n.trim() } else { obj.as_str() };
                format!(" — {}", clip_inline(text, 80))
            })
            .unwrap_or_default()
    };

    format!(
        "- frontier: {} [{}] state={} prio={}{}{}{}",
        cell.surface_key,
        cell.dimension,
        format_frontier_state_label(&cell.state),
        prio_str,
        streak_suffix,
        flag_suffix,
        note_suffix
    )
}

/// Formats the `[Frontier Status]` banner for `M04::before_model`, always elevating
/// Phase 1 uncovered/reopenable orthogonal targets ahead of decayed `ScopedTried` tails.
pub(crate) fn format_frontier_status_banner(
    cells: &[FrontierCell],
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> Option<String> {
    let (phase, ranked) = rank_frontier_queue(cells.to_vec(), prefix_map);
    let dispatchable_phase1 = cells
        .iter()
        .filter(|c| {
            !c.is_decoy_candidate
                && !c.circuit_broken
                && c.effective_trust() != FrontierTrust::IsolatedNoise
                && c.state.is_dispatchable()
        })
        .count();
    let deferred_scoped = cells
        .iter()
        .filter(|c| is_expandable_scoped_cell(c) && c.zero_gain_streak > 0)
        .count();

    match phase {
        FrontierWavePhase::BreadthFirst if dispatchable_phase1 > 0 => {
            let top_preview: Vec<String> = ranked
                .iter()
                .take(3)
                .map(|(prio, c)| format!("{} [{}] ({prio:.2})", c.surface_key, c.dimension))
                .collect();
            let next_part = if top_preview.is_empty() {
                String::new()
            } else {
                format!(" Priority next: {}.", top_preview.join(", "))
            };
            let deferred_part = if deferred_scoped > 0 {
                format!(" ({deferred_scoped} decayed ScopedTried cell(s) deferred behind uncovered surfaces.)")
            } else {
                String::new()
            };
            Some(format!(
                "[Frontier Status] {dispatchable_phase1} high-priority uncovered/reopenable cell(s);{next_part}{deferred_part} call `pump_frontier_wave` for parallel probes or `bb_record_fact` / `bb_record_deliverable` to commit verified findings."
            ))
        }
        FrontierWavePhase::DeepeningRecall if !ranked.is_empty() => {
            let top_preview: Vec<String> = ranked
                .iter()
                .take(3)
                .map(|(prio, c)| {
                    format!(
                        "{} [{}] (prio={prio:.4}, tried={})",
                        c.surface_key,
                        c.dimension,
                        c.tried_scopes.len()
                    )
                })
                .collect();
            Some(format!(
                "[Frontier Status] Phase 2 deepening recall: 0 uncovered remaining; {} expandable ScopedTried cell(s) surfaced for non-overlapping scopes: {}. Call `pump_frontier_wave`.",
                ranked.len(),
                top_preview.join(", ")
            ))
        }
        _ => None,
    }
}

/// Orders `Working` projection entries so Phase 1 uncovered/reopenable frontier cells
/// appear ahead of decayed `ScopedTried` cells (which sit at the tail ordered by `effective_priority`).
pub(crate) fn sort_working_entries_for_projection(
    working: &mut [BlackboardEntry],
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) {
    working.sort_by(|a, b| {
        let key_rank = |entry: &BlackboardEntry| -> (u8, i64, String) {
            if entry.key.starts_with(FRONTIER_CELL_PREFIX)
                && let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value.clone())
            {
                let eff = compute_effective_priority(&cell, prefix_map);
                let bucket = match &cell.state {
                    FrontierCellState::ReopenCandidate { .. } => 0,
                    FrontierCellState::Uncovered
                    | FrontierCellState::InProgress { .. }
                    | FrontierCellState::EnvError { .. } => {
                        if cell.effective_trust() == FrontierTrust::IsolatedNoise {
                            4
                        } else {
                            1
                        }
                    }
                    FrontierCellState::Verified { .. } => 2,
                    FrontierCellState::ScopedTried { .. } => 3,
                    FrontierCellState::HardClosed { .. } => 5,
                };
                // Negate scaled priority for descending order within each bucket.
                let neg_prio = -(eff * 1_000_000.0).round() as i64;
                return (bucket, neg_prio, format!("{}\0{}", cell.surface_key, cell.dimension));
            }
            (2, 0, entry.key.clone())
        };
        key_rank(a).cmp(&key_rank(b))
    });
}
