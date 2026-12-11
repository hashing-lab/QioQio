//! Prompt rendering, JSON payload parsing, and endpoint extraction helpers for [`FrontierDriver`].

use std::collections::BTreeSet;

use qioqio_plugins::m11_multi_agent_orchestrator::{ProbeFactInput, ProbeInvariantInput};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceKind, EvidenceRecord, FrontierCell, FrontierCellState, FrontierSinkRecord,
    FrontierSummary, FrontierTrust, ProtocolInvariant,
};
use serde::Deserialize;

pub(crate) const DEFAULT_SYNTH_MAX_CELLS: usize = 60;
pub(crate) const DEFAULT_SYNTH_MAX_EVIDENCE: usize = 36;
const DEFAULT_SYNTH_MAX_DELIVERABLES: usize = 8;
const SYNTH_ACTIVE_CELL_SHARE_PCT: usize = 60;
const SEED_SUMMARY_CLIP_CHARS: usize = 240;
const SYNTH_FALLBACK_SUMMARY_CLIP_CHARS: usize = 360;
const SYNTH_VALUE_CLIP_CHARS: usize = 220;
const MAX_GOAL_ENDPOINTS: usize = 4;

/// Typed structural prompt projection limits for the stateless `Synthesizer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SynthesizerPromptLimits {
    pub max_cells: usize,
    pub max_evidence: usize,
    pub max_slices: usize,
}

impl Default for SynthesizerPromptLimits {
    fn default() -> Self {
        Self {
            max_cells: DEFAULT_SYNTH_MAX_CELLS,
            max_evidence: DEFAULT_SYNTH_MAX_EVIDENCE,
            max_slices: 6,
        }
    }
}

/// Structured output expected from the 0-history cold Seed Probe.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SeedProbePayload {
    #[serde(default)]
    pub surfaces: Vec<FrontierSinkRecord>,
    #[serde(default)]
    pub invariants: Vec<ProbeInvariantInput>,
    #[serde(default)]
    pub evidence: Vec<ProbeFactInput>,
    #[serde(default)]
    pub goal_complete: bool,
    #[serde(default)]
    pub summary: String,
}

/// Structured prune instruction emitted by the stateless `Synthesizer` to close proven-dead
/// or unreachable surfaces/prefixes with an objective evidence link.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct RetireCellDirective {
    #[serde(alias = "surface_or_prefix", alias = "uri", alias = "prefix")]
    pub surface: String,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Structured output expected from the 0-history stateless `Synthesizer`.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SynthesizerDirective {
    #[serde(default)]
    pub new_slices: Vec<FrontierSinkRecord>,
    #[serde(default)]
    pub new_invariants: Vec<ProbeInvariantInput>,
    #[serde(default)]
    pub retire_cells: Vec<RetireCellDirective>,
    #[serde(default)]
    pub retire_invariants: Vec<String>,
    #[serde(default)]
    pub goal_complete: bool,
    #[serde(default)]
    pub final_summary: Option<String>,
}

fn extract_json_slice(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end).then_some(&trimmed[start..=end])
}

pub(crate) fn parse_seed_payload(raw: &str) -> SeedProbePayload {
    extract_json_slice(raw)
        .and_then(|s| serde_json::from_str::<SeedProbePayload>(s).ok())
        .unwrap_or_else(|| SeedProbePayload {
            summary: raw.trim().chars().take(SEED_SUMMARY_CLIP_CHARS).collect(),
            ..Default::default()
        })
}

pub(crate) fn parse_synthesizer_directive(raw: &str) -> SynthesizerDirective {
    extract_json_slice(raw)
        .and_then(|s| serde_json::from_str::<SynthesizerDirective>(s).ok())
        .unwrap_or_else(|| SynthesizerDirective {
            final_summary: (!raw.trim().is_empty())
                .then(|| raw.trim().chars().take(SYNTH_FALLBACK_SUMMARY_CLIP_CHARS).collect()),
            ..Default::default()
        })
}

pub(crate) fn extract_goal_endpoints(goal_prompt: &str) -> Vec<String> {
    let mut uris = BTreeSet::new();
    // Extract http(s)://... and IPv4:port even when adjacent to CJK punctuation or brackets.
    if let Ok(re) =
        regex::Regex::new(r"(?:https?://[^\s`'<>)\],;，。；、]+|\b\d{1,3}(?:\.\d{1,3}){3}:\d{1,5}\b)")
    {
        for m in re.find_iter(goal_prompt) {
            let tok = m
                .as_str()
                .trim_end_matches(['.', '"', '\'']);
            if tok.starts_with("http://") || tok.starts_with("https://") {
                uris.insert(tok.to_owned());
            } else if let Some((h, p)) = tok.split_once(':')
                && h.split('.').all(|o| o.parse::<u8>().is_ok())
                && p.parse::<u16>().is_ok()
            {
                uris.insert(format!("http://{h}:{p}"));
            }
        }
    }
    uris.into_iter().take(MAX_GOAL_ENDPOINTS).collect()
}

pub(crate) fn extract_fallback_root_surfaces(
    goal_prompt: &str,
    default_dims: &[String],
) -> Vec<FrontierSinkRecord> {
    let dims = if default_dims.is_empty() {
        vec!["access".into(), "input".into()]
    } else {
        default_dims.to_vec()
    };
    let mut uris = extract_goal_endpoints(goal_prompt);
    if uris.is_empty() {
        uris.push("target/root".into());
    }
    uris.into_iter()
        .map(|uri| FrontierSinkRecord {
            uri,
            dims: dims.clone(),
            trust: FrontierTrust::Confirmed,
            priority: None,
            meta: None,
        })
        .collect()
}

fn cell_state_tag(state: &FrontierCellState) -> &'static str {
    match state {
        FrontierCellState::Uncovered => "uncovered",
        FrontierCellState::InProgress { .. } => "in_progress",
        FrontierCellState::Verified { .. } => "verified",
        FrontierCellState::HardClosed { .. } => "hard_closed",
        FrontierCellState::ScopedTried { .. } => "scoped_tried",
        FrontierCellState::EnvError { .. } => "env_error",
        FrontierCellState::ReopenCandidate { .. } => "reopen",
    }
}

pub(crate) fn render_synthesizer_prompt(
    goal_prompt: &str,
    trigger_reason: &str,
    summary: &FrontierSummary,
    existing_cells: &[FrontierCell],
    invariants: &[ProtocolInvariant],
    evidence: &[EvidenceRecord],
    limits: SynthesizerPromptLimits,
) -> String {
    let max_cells = limits.max_cells.max(4);
    let max_evidence = limits.max_evidence.max(4);
    let slice_cap = limits.max_slices.max(1);
    let mut lines = vec![
        "<frontier_synthesizer_slice>".to_owned(),
        format!("trigger: {trigger_reason}"),
        format!("goal: {goal_prompt}"),
        format!(
            "frontier_summary: covered={}/{} confirmed_uncovered={} reopen={} scoped_tried={} verified={} hard_closed={}",
            summary.covered,
            summary.total,
            summary.confirmed_uncovered,
            summary.reopen_candidates,
            summary.scoped_tried,
            summary.verified,
            summary.hard_closed
        ),
    ];
    if !existing_cells.is_empty() {
        let mut active_cells: Vec<&FrontierCell> = existing_cells
            .iter()
            .filter(|c| {
                matches!(
                    c.state,
                    FrontierCellState::Uncovered
                        | FrontierCellState::ReopenCandidate { .. }
                        | FrontierCellState::EnvError { .. }
                )
            })
            .collect();
        active_cells.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        let mut covered_cells: Vec<&FrontierCell> = existing_cells
            .iter()
            .filter(|c| {
                matches!(
                    c.state,
                    FrontierCellState::Verified { .. }
                        | FrontierCellState::ScopedTried { .. }
                        | FrontierCellState::HardClosed { .. }
                )
            })
            .collect();
        covered_cells.sort_by_key(|a| std::cmp::Reverse(a.updated_at));

        let active_cap = (max_cells * SYNTH_ACTIVE_CELL_SHARE_PCT / 100).max(1);
        let mut selected: Vec<&FrontierCell> = Vec::with_capacity(max_cells);
        selected.extend(active_cells.into_iter().take(active_cap));
        let rem = max_cells.saturating_sub(selected.len());
        selected.extend(covered_cells.into_iter().take(rem));

        lines.push(format!(
            "existing_frontier_cells (showing {}/{} prioritizing open + newest; DO NOT duplicate in new_slices):",
            selected.len(),
            existing_cells.len()
        ));
        for cell in selected {
            lines.push(format!(
                "  - ({}, {}) [{}]",
                cell.surface_key,
                cell.dimension,
                cell_state_tag(&cell.state)
            ));
        }
    }
    if !invariants.is_empty() {
        lines.push("protocol_invariants:".to_owned());
        for inv in invariants {
            lines.push(format!("  - {}: {}", inv.key, inv.rule));
        }
    }
    if !evidence.is_empty() {
        // Show deliverables + newest records first (reverse chronological) so the Synthesizer
        // never goes blind to recent discoveries once total evidence exceeds the prompt cap.
        let deliv_cap = DEFAULT_SYNTH_MAX_DELIVERABLES.min(max_evidence);
        let mut selected_ev: Vec<&EvidenceRecord> = Vec::with_capacity(max_evidence);
        let mut seen_ids = BTreeSet::new();
        for rec in evidence
            .iter()
            .rev()
            .filter(|r| r.kind == EvidenceKind::Deliverable)
            .take(deliv_cap)
        {
            if seen_ids.insert(rec.id.as_str()) {
                selected_ev.push(rec);
            }
        }
        for rec in evidence.iter().rev() {
            if selected_ev.len() >= max_evidence {
                break;
            }
            if seen_ids.insert(rec.id.as_str()) {
                selected_ev.push(rec);
            }
        }
        lines.push(format!(
            "verified_evidence (newest-first, showing {}/{}):",
            selected_ev.len(),
            evidence.len()
        ));
        for rec in selected_ev {
            let target = rec
                .target_surface
                .as_deref()
                .map(|t| format!(" on {t}"))
                .unwrap_or_default();
            let spill = rec
                .spill_path
                .as_deref()
                .map(|p| format!(" spill={p}"))
                .unwrap_or_default();
            let val_s = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
            lines.push(format!(
                "  - [{}] {}{} (ev:{}{}): {}",
                rec.kind.as_str(),
                rec.key,
                target,
                rec.evidence_event_id,
                spill,
                val_s.chars().take(SYNTH_VALUE_CLIP_CHARS).collect::<String>()
            ));
        }
    }
    lines.push(format!(
        "instructions: Synthesize multi-hop relationships strictly from verified_evidence and spill pointers above. Output at most {slice_cap} genuinely NEW concrete slices not already in existing_frontier_cells. Each `uri` MUST be a clean structural surface identifier (e.g. `scheme://host:port/path`, `METHOD /path?param1&param2`, or `module::symbol`; NEVER put concrete payloads or commands into query values); `trust` MUST be one of \"confirmed\"|\"inferred\"|\"isolated_noise\". Use `retire_cells` to close unreachable/disproven surfaces or prefixes backed by verified_evidence, and `retire_invariants` to remove outdated invariant keys. Return ONLY compact JSON (keep final_summary <= 200 chars): {{\"new_slices\":[{{\"uri\":\"METHOD /path\",\"dims\":[\"access\",\"input\"],\"trust\":\"confirmed\"}}],\"new_invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"retire_cells\":[{{\"surface\":\"<exact_or_prefix>\",\"reason\":\"<concise>\"}}],\"retire_invariants\":[\"<obsolete_key>\"],\"goal_complete\":false,\"final_summary\":\"<concise>\"}}."
    ));
    lines.push("</frontier_synthesizer_slice>".to_owned());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use qioqio_core::AgentId;
    use serde_json::json;

    use super::*;

    fn mk_evidence(idx: i64, kind: EvidenceKind, key: &str) -> EvidenceRecord {
        EvidenceRecord {
            id: format!("ev-rec-{idx}"),
            key: key.to_owned(),
            kind,
            target_surface: Some(format!("http://10.0.0.1/s{idx}")),
            value: json!({ "idx": idx }),
            evidence_event_id: format!("event-{idx}"),
            spill_path: None,
            supersedes: Vec::new(),
            status: "active".to_owned(),
            verified_by_external: false,
            author: AgentId::from_string("probe"),
            recorded_at: Utc::now() + Duration::seconds(idx),
        }
    }

    #[test]
    fn synthesizer_prompt_shows_newest_evidence_and_deliverables_first() {
        let mut records = Vec::new();
        records.push(mk_evidence(0, EvidenceKind::Deliverable, "deliv_slot_1"));
        for i in 1..50 {
            records.push(mk_evidence(
                i,
                EvidenceKind::VerifiedFact,
                &format!("fact_{i:02}"),
            ));
        }
        records.push(mk_evidence(
            50,
            EvidenceKind::InterestingPrimitive,
            "newest_peer_node_203_0_113_20",
        ));

        let prompt = render_synthesizer_prompt(
            "audit target",
            "new_verified_evidence",
            &FrontierSummary::default(),
            &[],
            &[],
            &records,
            SynthesizerPromptLimits::default(),
        );
        assert!(prompt.contains("deliv_slot_1"));
        assert!(prompt.contains("newest_peer_node_203_0_113_20"));
        assert!(prompt.contains("fact_49"));
        assert!(
            !prompt.contains("fact_01"),
            "oldest redundant facts beyond cap must yield to newest discoveries"
        );
        assert!(prompt.contains("at most 6 genuinely NEW"));
    }

    #[test]
    fn synthesizer_directive_parses_retire_cells_and_invariants() {
        let raw = r#"```json
        {
          "new_slices": [{"uri": "GET http://203.0.113.20:8080/service", "dims": ["access"], "trust": "confirmed"}],
          "new_invariants": [],
          "retire_cells": [{"surface": "http://198.51.100.", "reason": "unreachable peer prefix"}],
          "retire_invariants": ["stale_rule_key"],
          "goal_complete": false,
          "final_summary": "advancing to discovered peer"
        }
        ```"#;
        let dir = parse_synthesizer_directive(raw);
        assert_eq!(dir.new_slices.len(), 1);
        assert_eq!(dir.retire_cells.len(), 1);
        assert_eq!(dir.retire_cells[0].surface, "http://198.51.100.");
        assert_eq!(dir.retire_invariants, vec!["stale_rule_key"]);
    }
}
