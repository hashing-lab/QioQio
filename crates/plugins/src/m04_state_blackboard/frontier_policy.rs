//! Scheduling, exponential backoff, fine-grained scope deduplication, and
//! two-phase wave selection policies for `M04::FrontierMatrix`.
//!
//! Design invariants (domain-agnostic):
//! - Bounded/sampled `ScopedTried` misses are NEVER converted into permanent
//!   `HardClosed` tombstones; they remain `expandable: true` with structured
//!   `tried_scopes` (`scope_key` + `evidence_event_id`).
//! - Consecutive zero-gain attempts decay effective priority exponentially
//!   (`base_priority * 0.25^zero_gain_streak`, floored at `MIN_DECAYED_PRIORITY`)
//!   so fruitless probes yield to `1.0`-weight `Uncovered` orthogonal surfaces
//!   without being evicted from the queue.
//! - Differential signals (`differential_signal: true`) or newly discovered
//!   verified facts immediately reset `zero_gain_streak = 0` and boost priority.
//! - Two-phase wave scheduling: Phase 1 (`BreadthFirst`) clears all non-decoy
//!   `ReopenCandidate` and `Uncovered` cells; Phase 2 (`DeepeningRecall`)
//!   automatically recalls non-exhausted `ScopedTried(expandable=true)` cells
//!   once breadth is cleared.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::frontier::{
    DECOY_FLOOR, FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierTrust,
    FrontierUpdateKind, INFERRED_PRIORITY,
};
use super::governance::PrefixDampingRecord;
use qioqio_core::AgentId;
use serde_json::Value;

/// Fixed dictionary action/control leaf names exempt from sibling zero-entropy prefix damping
/// so dynamic ID labyrinths (e.g. `/items/1001..1099`) never damp real sibling control endpoints.
const FIXED_ACTION_LEAVES: &[&str] = &[
    "admin", "auth", "backup", "config", "console", "debug", "delete", "download", "edit",
    "exec", "export", "graphql", "health", "import", "index", "info", "login", "logout",
    "metrics", "portal", "register", "reset", "robots", "search", "settings", "status",
    "token", "upload", "users", "version",
];

pub(crate) fn is_fixed_action_leaf(surface_key: &str) -> bool {
    let cand = surface_key
        .trim()
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(surface_key.trim());
    let path_only = cand.split(['?', '#']).next().unwrap_or(cand);
    let stem = path_only
        .rsplit('/')
        .find(|s| !s.is_empty())
        .map(|seg| seg.split('.').next().unwrap_or(seg))
        .unwrap_or("");
    let low = stem.to_ascii_lowercase();
    FIXED_ACTION_LEAVES.contains(&low.as_str())
}

/// Extracts a normalized path/module prefix for isomorphic subtree damping.
pub fn derive_path_prefix(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    let candidate = trimmed
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(trimmed);
    let path_only = candidate.split(['?', '#']).next().unwrap_or(candidate);

    if let Some((module, _symbol)) = path_only.split_once("::") {
        return module.trim().to_owned();
    }

    if path_only.starts_with('/') {
        let segs: Vec<&str> = path_only
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        return match segs.len() {
            0 => "/".to_owned(),
            1 => format!("/{}", segs[0]),
            _ => format!("/{}", segs[..segs.len() - 1].join("/")),
        };
    }

    if let Some(after_scheme) = path_only.split("://").nth(1) {
        if let Some((_, tail)) = after_scheme.split_once('/') {
            return derive_path_prefix(&format!("/{tail}"));
        }
        return after_scheme.to_owned();
    }

    path_only.to_owned()
}

pub(crate) fn matching_prefix_multiplier(
    path_prefix: &str,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> f64 {
    if let Some(rec) = prefix_map.get(path_prefix) {
        return rec.weight_multiplier;
    }
    let mut best_len = 0usize;
    let mut best_mult = 1.0_f64;
    for (prefix, rec) in prefix_map {
        if !prefix.is_empty()
            && path_prefix.starts_with(prefix)
            && (path_prefix.len() == prefix.len()
                || path_prefix.as_bytes().get(prefix.len()) == Some(&b'/'))
            && prefix.len() > best_len
        {
            best_len = prefix.len();
            best_mult = rec.weight_multiplier;
        }
    }
    best_mult
}

/// Heuristic detector for credential / pivot / session / role facts that warrant
/// cross-surface Auto-Reopen of `ScopedTried` cells.
pub fn is_credential_or_pivot_fact(key: &str, value: &Value) -> bool {
    let key_l = key.to_ascii_lowercase();
    let val_l = value.to_string().to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "cred",
        "credential",
        "token",
        "jwt",
        "cookie",
        "session",
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "auth",
        "role",
        "admin",
        "pivot",
        "tunnel",
        "ssh",
        "socks",
        "bearer",
    ];
    KEYWORDS
        .iter()
        .any(|kw| key_l.contains(kw) || val_l.contains(kw))
}

impl FrontierCellUpdate {
    pub fn new(
        surface_key: impl Into<String>,
        dimension: impl Into<String>,
        outcome: FrontierUpdateKind,
        evidence_event_id: impl Into<String>,
        author: AgentId,
    ) -> Self {
        Self {
            surface_key: surface_key.into(),
            dimension: dimension.into(),
            outcome,
            scope: None,
            evidence_event_id: evidence_event_id.into(),
            linked_new_facts: Vec::new(),
            differential_signal: false,
            discovered_new_surfaces: false,
            expandable: None,
            pending_hypotheses: Vec::new(),
            notes: None,
            author,
        }
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn with_differential_signal(mut self, enabled: bool) -> Self {
        self.differential_signal = enabled;
        self
    }

    pub fn with_discovered_new_surfaces(mut self, enabled: bool) -> Self {
        self.discovered_new_surfaces = enabled;
        self
    }

    pub fn with_expandable(mut self, expandable: bool) -> Self {
        self.expandable = Some(expandable);
        self
    }

    pub fn with_pending_hypotheses(mut self, hypotheses: Vec<String>) -> Self {
        self.pending_hypotheses = hypotheses;
        self
    }

    pub fn with_notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = Some(notes.into());
        self
    }
}

/// Exponential priority decay factor per consecutive zero-gain `ScopedTried` attempt.
pub const EXPONENTIAL_DECAY_BASE: f64 = 0.25;
/// Positive priority floor so decayed expandable cells are deferred, never zeroed or dropped.
pub const MIN_DECAYED_PRIORITY: f64 = 0.005;
/// Priority boost applied to `ReopenCandidate` cells so newly evidence-backed targets jump to head.
pub const REOPEN_PRIORITY_BONUS: f64 = 0.15;
/// Maximum deferred follow-up hypotheses retained per `(surface_key, dimension)` cell.
pub const MAX_PENDING_HYPOTHESES_PER_CELL: usize = 8;

pub(crate) fn default_expandable_true() -> bool {
    true
}

/// Fine-grained record of one already-tested input/parameter subset on a frontier cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriedScopeRecord {
    pub scope_key: String,
    pub evidence_event_id: String,
    pub recorded_at: DateTime<Utc>,
    #[serde(default)]
    pub differential_signal: bool,
}

/// Unverified follow-up hypothesis attached to a specific `(surface_key, dimension)` cell.
///
/// Strictly inherits its owning cell's decayed `effective_priority` so prior-round
/// hypotheses never hijack Phase 1 scheduling ahead of `Uncovered` surfaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingHypothesis {
    pub hypothesis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_round: Option<u32>,
    pub recorded_at: DateTime<Utc>,
}

/// Current scheduling phase of `FrontierMatrix` / `FrontierPump`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierWavePhase {
    /// Phase 1: `ReopenCandidate`, `Uncovered`, or retryable cells remain.
    #[default]
    BreadthFirst,
    /// Phase 2: All confirmed/inferred breadth cells are cleared; recalling
    /// `ScopedTried(expandable=true)` cells for non-overlapping deepened probes.
    DeepeningRecall,
    /// No dispatchable or expandable cells remain.
    Exhausted,
}

impl FrontierWavePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BreadthFirst => "breadth_first",
            Self::DeepeningRecall => "deepening_recall",
            Self::Exhausted => "exhausted",
        }
    }
}

/// Result of checking whether a `scope_key` has already been executed on a cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDuplicateCheck {
    pub is_duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisory: Option<String>,
}

impl ScopeDuplicateCheck {
    pub fn fresh() -> Self {
        Self {
            is_duplicate: false,
            prior_evidence_event_id: None,
            advisory: None,
        }
    }
}

/// Computes `0.25^zero_gain_streak` (clamped exponent to avoid subnormal underflow).
pub fn exponential_backoff_multiplier(zero_gain_streak: u32) -> f64 {
    if zero_gain_streak == 0 {
        1.0
    } else {
        EXPONENTIAL_DECAY_BASE.powi(zero_gain_streak.min(16) as i32)
    }
}

/// Computes effective scheduling priority combining:
/// 1. `FrontierTrust` baseline (`Confirmed`, `Inferred`, `IsolatedNoise`),
/// 2. `ReopenCandidate` top-of-queue boost (`> 1.0` for non-decoy cells),
/// 3. Zero-gain exponential decay (`0.25^zero_gain_streak`, floored at `MIN_DECAYED_PRIORITY`),
/// 4. Sibling zero-entropy prefix damping (`0.1x`, exempting fixed dictionary leaves).
pub fn compute_effective_priority(
    cell: &FrontierCell,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> f64 {
    let trust = cell.effective_trust();
    let mut score = match trust {
        FrontierTrust::IsolatedNoise => cell.base_priority.min(DECOY_FLOOR),
        FrontierTrust::Inferred => cell.base_priority.clamp(0.05, INFERRED_PRIORITY),
        FrontierTrust::Confirmed => cell.base_priority.max(0.01),
    };

    let is_reopen = matches!(cell.state, FrontierCellState::ReopenCandidate { .. })
        && trust != FrontierTrust::IsolatedNoise;
    if is_reopen {
        score = (score + REOPEN_PRIORITY_BONUS).max(1.0 + REOPEN_PRIORITY_BONUS);
    }

    let prefix_mult = if is_fixed_action_leaf(&cell.surface_key) {
        1.0
    } else {
        matching_prefix_multiplier(&cell.path_prefix, prefix_map)
    };

    if !is_reopen && cell.zero_gain_streak > 0 {
        let decay = exponential_backoff_multiplier(cell.zero_gain_streak);
        (score * decay * prefix_mult).max(MIN_DECAYED_PRIORITY)
    } else {
        score * prefix_mult
    }
}

/// Returns `true` when `scope` clearly denotes a bounded/sampled subset rather than
/// an exhaustive structural proof, so bounded misses are never sealed as `HardClosed`.
pub fn is_bounded_subset_scope(scope: &str) -> bool {
    let low = scope.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    const SUBSET_MARKERS: &[&str] = &[
        "..", "subset:", "sample:", "slice:", "batch:", "range:", "dict:", "list:", "top",
    ];
    SUBSET_MARKERS.iter().any(|m| low.contains(m))
}

/// Checks whether `scope_key` has already been tested on `cell`, returning the prior
/// `evidence_event_id` and actionable switching guidance when duplicated.
pub fn check_duplicate_scope(cell: &FrontierCell, scope_key: &str) -> ScopeDuplicateCheck {
    let norm = scope_key.trim();
    if norm.is_empty() {
        return ScopeDuplicateCheck::fresh();
    }

    if let Some(rec) = cell
        .tried_scopes
        .iter()
        .rev()
        .find(|r| r.scope_key.trim() == norm)
    {
        return ScopeDuplicateCheck {
            is_duplicate: true,
            prior_evidence_event_id: Some(rec.evidence_event_id.clone()),
            advisory: Some(format!(
                "Scope '{}' was already tested on ({}, {}) (prior evidence_event_id={}). Switch to an uncovered orthogonal surface or choose a strictly distinct non-overlapping scope in Phase 2 deepening.",
                norm, cell.surface_key, cell.dimension, rec.evidence_event_id
            )),
        };
    }

    let fallback_hit = match &cell.state {
        FrontierCellState::ScopedTried {
            scopes,
            tried_scopes,
            last_event_id,
            ..
        } => {
            if let Some(rec) = tried_scopes.iter().rev().find(|r| r.scope_key.trim() == norm) {
                Some(rec.evidence_event_id.clone())
            } else if scopes.contains(norm) {
                Some(last_event_id.clone())
            } else {
                None
            }
        }
        FrontierCellState::ReopenCandidate { prior_scopes, .. } => {
            prior_scopes.contains(norm).then(|| "prior-scope".to_owned())
        }
        _ => None,
    };

    if let Some(ev_id) = fallback_hit {
        return ScopeDuplicateCheck {
            is_duplicate: true,
            prior_evidence_event_id: Some(ev_id.clone()),
            advisory: Some(format!(
                "Scope '{}' was already tested on ({}, {}) (prior evidence_event_id={}). Switch to an uncovered orthogonal surface or choose a strictly distinct non-overlapping scope in Phase 2 deepening.",
                norm, cell.surface_key, cell.dimension, ev_id
            )),
        };
    }

    ScopeDuplicateCheck::fresh()
}

/// Returns `true` if a `ScopedTried` cell observed a fresh differential oracle signal
/// (`zero_gain_streak == 0` and latest recorded scope flagged `differential_signal`).
pub fn has_active_differential_signal(cell: &FrontierCell) -> bool {
    if cell.circuit_broken
        || cell.effective_trust() == FrontierTrust::IsolatedNoise
        || cell.zero_gain_streak > 0
    {
        return false;
    }
    matches!(
        cell.state,
        FrontierCellState::ScopedTried {
            expandable: true,
            ..
        }
    ) && cell
        .tried_scopes
        .last()
        .is_some_and(|rec| rec.differential_signal)
}

/// Returns `true` if `cell` is an eligible non-exhausted `ScopedTried(expandable=true)`
/// candidate for Phase 2 deepening recall.
pub fn is_expandable_scoped_cell(cell: &FrontierCell) -> bool {
    !cell.circuit_broken
        && cell.effective_trust() != FrontierTrust::IsolatedNoise
        && matches!(
            cell.state,
            FrontierCellState::ScopedTried {
                expandable: true,
                ..
            }
        )
}

/// Collects all distinct tried `scope_key` strings persisted on `cell` (preserving order).
pub fn cell_tried_scope_keys(cell: &FrontierCell) -> Vec<String> {
    let mut keys = Vec::new();
    for rec in &cell.tried_scopes {
        let k = rec.scope_key.trim();
        if !k.is_empty() && !keys.iter().any(|existing: &String| existing == k) {
            keys.push(k.to_owned());
        }
    }
    match &cell.state {
        FrontierCellState::ScopedTried { scopes, .. } => {
            for s in scopes {
                let k = s.trim();
                if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                    keys.push(k.to_owned());
                }
            }
        }
        FrontierCellState::ReopenCandidate { prior_scopes, .. } => {
            for s in prior_scopes {
                let k = s.trim();
                if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                    keys.push(k.to_owned());
                }
            }
        }
        _ => {}
    }
    keys
}

/// Appends a deduplicated `PendingHypothesis` to `cell` without altering its priority
/// or `zero_gain_streak`.
pub fn push_pending_hypothesis(
    cell: &mut FrontierCell,
    hypothesis: &str,
    proposed_scope: Option<&str>,
    source_round: Option<u32>,
) -> bool {
    let norm = hypothesis.trim();
    if norm.is_empty() {
        return false;
    }
    let scope_norm = proposed_scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if cell
        .pending_hypotheses
        .iter()
        .any(|h| h.hypothesis.eq_ignore_ascii_case(norm) && h.proposed_scope == scope_norm)
    {
        return false;
    }
    cell.pending_hypotheses.push(PendingHypothesis {
        hypothesis: norm.to_owned(),
        proposed_scope: scope_norm,
        source_round,
        recorded_at: Utc::now(),
    });
    if cell.pending_hypotheses.len() > MAX_PENDING_HYPOTHESES_PER_CELL {
        let overflow = cell.pending_hypotheses.len() - MAX_PENDING_HYPOTHESES_PER_CELL;
        cell.pending_hypotheses.drain(0..overflow);
    }
    true
}

fn sort_ranked_cells(items: &mut [(f64, FrontierCell)]) {
    items.sort_by(|(sa, ca), (sb, cb)| {
        sb.total_cmp(sa)
            .then_with(|| ca.surface_key.cmp(&cb.surface_key))
            .then_with(|| ca.dimension.cmp(&cb.dimension))
    });
}

/// Two-phase deterministic queue ranking:
/// - **Phase 1 (`BreadthFirst`)**: Non-decoy `ReopenCandidate`, `Uncovered`, retryable
///   `EnvError`, and active-differential-signal cells. Decayed `ScopedTried` cells stay
///   deferred at the tail until Phase 1 clears.
/// - **Phase 2 (`DeepeningRecall`)**: When Phase 1 has zero non-decoy cells, recalls
///   non-exhausted `ScopedTried(expandable=true)` cells ordered by `effective_priority`.
/// - Falls back to remaining `IsolatedNoise` dispatchable cells only after both phases clear.
pub fn rank_frontier_queue(
    cells: Vec<FrontierCell>,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> (FrontierWavePhase, Vec<(f64, FrontierCell)>) {
    let mut phase1_non_decoy = Vec::new();
    let mut phase2_expandable = Vec::new();
    let mut decoy_dispatchable = Vec::new();

    for cell in cells {
        if cell.circuit_broken {
            continue;
        }
        let trust = cell.effective_trust();
        if trust == FrontierTrust::IsolatedNoise {
            if cell.state.is_dispatchable() {
                let score = compute_effective_priority(&cell, prefix_map);
                decoy_dispatchable.push((score, cell));
            }
            continue;
        }
        if cell.state.is_dispatchable() || has_active_differential_signal(&cell) {
            let score = compute_effective_priority(&cell, prefix_map);
            phase1_non_decoy.push((score, cell));
        } else if is_expandable_scoped_cell(&cell) {
            let score = compute_effective_priority(&cell, prefix_map);
            phase2_expandable.push((score, cell));
        }
    }

    if !phase1_non_decoy.is_empty() {
        sort_ranked_cells(&mut phase1_non_decoy);
        return (FrontierWavePhase::BreadthFirst, phase1_non_decoy);
    }
    if !phase2_expandable.is_empty() {
        sort_ranked_cells(&mut phase2_expandable);
        return (FrontierWavePhase::DeepeningRecall, phase2_expandable);
    }
    if !decoy_dispatchable.is_empty() {
        sort_ranked_cells(&mut decoy_dispatchable);
        return (FrontierWavePhase::BreadthFirst, decoy_dispatchable);
    }
    (FrontierWavePhase::Exhausted, Vec::new())
}
