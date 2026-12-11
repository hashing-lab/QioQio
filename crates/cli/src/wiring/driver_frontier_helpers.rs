//! Prompt rendering, JSON payload parsing, and endpoint extraction helpers for [`FrontierDriver`].

use std::collections::BTreeSet;

use qioqio_plugins::m11_multi_agent_orchestrator::{ProbeFactInput, ProbeInvariantInput};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceRecord, FrontierCell, FrontierCellState, FrontierSinkRecord, FrontierSummary,
    FrontierTrust, ProtocolInvariant,
};
use serde::Deserialize;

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

/// Structured output expected from the 0-history stateless `Synthesizer`.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SynthesizerDirective {
    #[serde(default)]
    pub new_slices: Vec<FrontierSinkRecord>,
    #[serde(default)]
    pub new_invariants: Vec<ProbeInvariantInput>,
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
            summary: raw.trim().chars().take(240).collect(),
            ..Default::default()
        })
}

pub(crate) fn parse_synthesizer_directive(raw: &str) -> SynthesizerDirective {
    extract_json_slice(raw)
        .and_then(|s| serde_json::from_str::<SynthesizerDirective>(s).ok())
        .unwrap_or_else(|| SynthesizerDirective {
            final_summary: (!raw.trim().is_empty()).then(|| raw.trim().chars().take(360).collect()),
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
                .trim_end_matches(|c: char| matches!(c, '.' | '"' | '\''));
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
    uris.into_iter().take(4).collect()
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
) -> String {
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
        lines.push("existing_frontier_cells (DO NOT duplicate these in new_slices):".to_owned());
        for cell in existing_cells.iter().take(40) {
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
        lines.push("verified_evidence:".to_owned());
        for rec in evidence.iter().take(32) {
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
                val_s.chars().take(220).collect::<String>()
            ));
        }
    }
    lines.push(
        "instructions: Synthesize multi-hop relationships strictly from verified_evidence and spill pointers above. Output ONLY genuinely NEW concrete slices not already in existing_frontier_cells. Each `uri` MUST be a clean endpoint/identifier (NO prose notes or parentheses); `trust` MUST be one of \"confirmed\"|\"inferred\"|\"isolated_noise\". Return ONLY compact JSON (keep final_summary <= 200 chars): {\"new_slices\":[{\"uri\":\"METHOD /path\",\"dims\":[\"access\",\"input\"],\"trust\":\"confirmed\"}],\"new_invariants\":[{\"key\":\"...\",\"rule\":\"<=120 chars\"}],\"goal_complete\":false,\"final_summary\":\"<concise>\"}."
            .to_owned(),
    );
    lines.push("</frontier_synthesizer_slice>".to_owned());
    lines.join("\n")
}
