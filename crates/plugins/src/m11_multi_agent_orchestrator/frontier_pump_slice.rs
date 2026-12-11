//! Stateless `<frontier_probe_slice>` prompt rendering, verdict parsing, and
//! evidence resolution helpers for `M11::FrontierPump`.

use std::sync::Arc;

use qioqio_core::{EventLog, EventPayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::frontier::{FrontierCell, FrontierCellState, FrontierUpdateKind};
use crate::m04_state_blackboard::frontier_policy::{
    FrontierWavePhase, cell_tried_scope_keys, check_duplicate_scope,
};
use crate::m04_state_blackboard::governance::AssetLeaseRecord;

pub const MAX_PROBE_SLICE_CHARS: usize = 3_600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFactInput {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub value: Value,
    #[serde(default)]
    pub is_credential_or_pivot: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeVerdict {
    pub outcome: FrontierUpdateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub new_facts: Vec<ProbeFactInput>,
    #[serde(default)]
    pub differential_signal: bool,
    #[serde(default)]
    pub discovered_new_surfaces: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expandable: Option<bool>,
    #[serde(default)]
    pub pending_hypotheses: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

/// Renders the stateless ~1k-token `<frontier_probe_slice>` dynamic work order for a single
/// `(surface_key, dimension)` probe without leaking global blackboard history or parent turns.
pub fn render_probe_slice_prompt(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_facts(cell, active_assets, &[], iron_rules, max_steps)
}

/// Same as [`render_probe_slice_prompt`], additionally injecting compact verified `Core` facts
/// so stateless probes can compose with previously verified findings without parent chat history.
pub fn render_probe_slice_prompt_with_facts(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_budget(
        cell,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        MAX_PROBE_SLICE_CHARS,
    )
}

pub fn render_probe_slice_prompt_with_budget(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_for_phase(
        cell,
        FrontierWavePhase::BreadthFirst,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_for_phase(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    let mut lines = Vec::new();
    lines.push("<frontier_probe_slice>".to_owned());
    lines.push(format!("surface_key: {}", cell.surface_key));
    lines.push(format!("dimension: {}", cell.dimension));
    lines.push(format!("wave_phase: {}", phase.as_str()));
    lines.push(format!("max_steps: {max_steps}"));

    let reopen_reason = match &cell.state {
        FrontierCellState::ReopenCandidate { reason, .. } => Some(reason.as_str()),
        _ => cell.reopen_reason.as_deref(),
    };
    if let Some(reason) = reopen_reason {
        lines.push(format!("reopen_reason: {reason}"));
    }

    if !cell.tried_scopes.is_empty() {
        lines.push("already_tried_scopes (NEVER repeat any listed scope_key):".to_owned());
        for rec in cell.tried_scopes.iter().take(8) {
            lines.push(format!(
                "  - {} (evidence_event_id={})",
                rec.scope_key, rec.evidence_event_id
            ));
        }
    } else {
        let fallback_scopes = cell_tried_scope_keys(cell);
        if !fallback_scopes.is_empty() {
            lines.push(format!(
                "prior_scopes_tested: {}",
                fallback_scopes.join(", ")
            ));
        }
    }

    if (phase == FrontierWavePhase::DeepeningRecall || reopen_reason.is_some())
        && !cell.pending_hypotheses.is_empty()
    {
        let fresh_hyps: Vec<String> = cell
            .pending_hypotheses
            .iter()
            .filter(|h| {
                h.proposed_scope
                    .as_deref()
                    .is_none_or(|s| !check_duplicate_scope(cell, s).is_duplicate)
            })
            .take(4)
            .map(|h| match &h.proposed_scope {
                Some(sc) => format!("{} (proposed_scope={sc})", h.hypothesis),
                None => h.hypothesis.clone(),
            })
            .collect();
        if !fresh_hyps.is_empty() {
            lines.push("pending_hypotheses:".to_owned());
            for hyp in fresh_hyps {
                lines.push(format!("  - {hyp}"));
            }
        }
    }

    if !active_assets.is_empty() {
        lines.push("active_assets:".to_owned());
        for asset in active_assets.iter().take(8) {
            lines.push(format!(
                "  - [{}] {} ({})",
                asset.kind, asset.id, asset.handle
            ));
        }
    } else {
        lines.push("active_assets: none".to_owned());
    }
    if !core_facts.is_empty() {
        lines.push("verified_facts:".to_owned());
        for fact in core_facts.iter().take(6) {
            lines.push(format!("  - {fact}"));
        }
    }
    if !iron_rules.is_empty() {
        lines.push("iron_rules:".to_owned());
        for rule in iron_rules.iter().take(6) {
            lines.push(format!("  - {rule}"));
        }
    }

    let scope_rule = if phase == FrontierWavePhase::DeepeningRecall {
        "Phase 2 deepening: select a strictly distinct non-overlapping scope from already_tried_scopes. "
    } else {
        ""
    };
    lines.push(format!(
        "instructions: {scope_rule}Combine any relative surface_key with the target_origin in active_assets. Test ONLY this single (surface_key, dimension) hypothesis within max_steps. NEVER return hard_closed when only a bounded subset was sampled; return scoped_tried with a concrete scope key (and differential_signal=true if response variance was observed). Return ONLY a JSON object: {{\"outcome\":\"verified|hard_closed|scoped_tried|env_error\",\"scope\":\"<concrete_scope_key>\",\"differential_signal\":false,\"evidence_event_id\":\"<optional>\",\"new_facts\":[{{\"key\":\"...\",\"value\":...}}],\"pending_hypotheses\":[],\"summary\":\"<concise>\"}}."
    ));
    lines.push("</frontier_probe_slice>".to_owned());

    let joined = lines.join("\n");
    let slice_cap = max_slice_chars.max(256);
    if joined.len() <= slice_cap {
        joined
    } else {
        let mut end = slice_cap;
        while end > 0 && !joined.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n</frontier_probe_slice>", &joined[..end])
    }
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let after = &trimmed[start + 7..];
        if let Some(end) = after.find("```") {
            let inner = after[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end).then_some(&trimmed[start..=end])
}

/// Parses a structured `ProbeVerdict` from a stateless probe's final text output.
pub fn parse_probe_verdict(raw: &str) -> ProbeVerdict {
    if let Some(slice) = extract_json_object(raw)
        && let Ok(parsed) = serde_json::from_str::<ProbeVerdict>(slice)
    {
        return parsed;
    }
    let lower = raw.to_ascii_lowercase();
    let outcome = if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnrefused")
        || lower.contains("connection reset")
    {
        FrontierUpdateKind::EnvError
    } else if lower.contains("verified") || lower.contains("vulnerable") || lower.contains("flag{") {
        FrontierUpdateKind::Verified
    } else if lower.contains("hard_closed") || lower.contains("mathematically ruled out") {
        FrontierUpdateKind::HardClosed
    } else {
        FrontierUpdateKind::ScopedTried
    };
    ProbeVerdict {
        outcome,
        scope: None,
        evidence_event_id: None,
        new_facts: Vec::new(),
        differential_signal: false,
        discovered_new_surfaces: false,
        expandable: None,
        pending_hypotheses: Vec::new(),
        summary: raw.trim().chars().take(240).collect(),
    }
}

pub(super) async fn resolve_probe_evidence_id(
    probe_log: &Arc<dyn EventLog>,
    preferred: Option<&str>,
    head_fallback: Option<&str>,
) -> String {
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && probe_log
            .get(&qioqio_core::EventId::from_string(id))
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return id.to_owned();
    }
    if let Ok(events) = probe_log.all_events().await {
        for ev in events.iter().rev() {
            if matches!(
                ev.payload,
                EventPayload::ToolResult { .. } | EventPayload::VerificationResult { .. }
            ) {
                return ev.id.to_string();
            }
        }
    }
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return id.to_owned();
    }
    head_fallback.unwrap_or("probe-no-event").to_owned()
}
