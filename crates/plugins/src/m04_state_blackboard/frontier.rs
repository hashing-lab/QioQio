//! Deterministic 2-D orthogonal attack/audit coverage matrix (`FrontierMatrix`)
//! persisted on `BlackboardStore`.
//!
//! Each cell represents `(surface_key, dimension)`:
//! - Web: `("POST /api/export", "auth:role_a" | "auth:role_b" | "auth:unauth" | "injection")`
//! - Code audit: `("Vault.sol::withdraw", "access_control" | "reentrancy")`
//!
//! Guarantees:
//! - Anti-summary distortion: `ScopedTried(scope)` updates only that cell/scope while
//!   sibling dimensions remain `Uncovered`; transport timeouts/drops force `EnvError`.
//! - Auto-Reopen: new credential/pivot `Verified Fact`s flip affected `ScopedTried`
//!   cells to `ReopenCandidate`.
//! - 3-Strike Circuit Breaker: `N` consecutive `ScopedTried` failures on the same cell
//!   with zero new linked facts physically lock the branch from further dispatch.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventLog, EventPayload, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::governance::{PrefixDampingRecord, load_prefix_damping_map};
use super::ledger::{slugify, verify_evidence_event};
use super::types::LEDGER_QUERY_TOP_K;

pub const FRONTIER_CELL_PREFIX: &str = "frontier/cell/";
pub const DEFAULT_PRIORITY: f64 = 1.0;
pub const INFERRED_PRIORITY: f64 = 0.70;
pub const DECOY_FLOOR: f64 = 0.05;
pub const DEFAULT_CIRCUIT_BREAKER_STRIKES: u32 = 3;
pub const DEFAULT_MAX_ENV_ERROR_RETRIES: u32 = 3;
const REOPEN_PRIORITY_BONUS: f64 = 0.15;

/// Domain-agnostic confidence / trust level for a `FrontierMatrix` cell.
///
/// - `Confirmed`: actively observed or authoritatively indexed surface; the ONLY trust level
///   that blocks `M07::on_stop` while uncovered/reopenable.
/// - `Inferred`: statically inferred candidate (e.g. string literal, bundle scan); still
///   scheduled by `FrontierPump` (auto-promoted to `Confirmed` when verified) without blocking stop.
/// - `IsolatedNoise`: unreferenced comment/dead-branch/decoy candidate pinned to `DECOY_FLOOR`
///   (`0.05`) and excluded from stop gating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierTrust {
    #[default]
    #[serde(alias = "high", alias = "verified")]
    Confirmed,
    #[serde(alias = "candidate", alias = "static", alias = "medium")]
    Inferred,
    #[serde(alias = "decoy", alias = "low_confidence", alias = "noise")]
    IsolatedNoise,
}

fn default_frontier_trust() -> FrontierTrust {
    FrontierTrust::Confirmed
}

/// Fixed dictionary action/control leaf names exempt from sibling zero-entropy prefix damping
/// so dynamic ID labyrinths (e.g. `/items/1001..1099`) never damp real sibling control endpoints.
const FIXED_ACTION_LEAVES: &[&str] = &[
    "admin", "auth", "backup", "config", "console", "debug", "delete", "download", "edit",
    "exec", "export", "graphql", "health", "import", "index", "info", "login", "logout",
    "metrics", "portal", "register", "reset", "robots", "search", "settings", "status",
    "token", "upload", "users", "version",
];

fn is_fixed_action_leaf(surface_key: &str) -> bool {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FrontierCellState {
    Uncovered,
    InProgress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_by: Option<String>,
        claimed_at: DateTime<Utc>,
    },
    Verified {
        evidence_event_id: String,
    },
    HardClosed {
        evidence_event_id: String,
    },
    ScopedTried {
        #[serde(default)]
        scopes: BTreeSet<String>,
        attempts: u32,
        last_event_id: String,
    },
    EnvError {
        retries: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_event_id: Option<String>,
    },
    ReopenCandidate {
        reason: String,
        #[serde(default)]
        prior_scopes: BTreeSet<String>,
    },
}

impl FrontierCellState {
    pub fn is_dispatchable(&self) -> bool {
        match self {
            Self::Uncovered | Self::ReopenCandidate { .. } => true,
            Self::EnvError { retries, .. } => *retries < DEFAULT_MAX_ENV_ERROR_RETRIES,
            _ => false,
        }
    }

    pub fn is_env_error_exhausted(&self) -> bool {
        matches!(
            self,
            Self::EnvError { retries, .. } if *retries >= DEFAULT_MAX_ENV_ERROR_RETRIES
        )
    }

    pub fn is_covered(&self) -> bool {
        matches!(
            self,
            Self::Verified { .. } | Self::HardClosed { .. } | Self::ScopedTried { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierCell {
    pub cell_key: String,
    pub surface_key: String,
    pub dimension: String,
    pub path_prefix: String,
    pub state: FrontierCellState,
    pub base_priority: f64,
    #[serde(default)]
    pub is_decoy_candidate: bool,
    #[serde(default = "default_frontier_trust")]
    pub trust: FrontierTrust,
    #[serde(default)]
    pub consecutive_scoped_strikes: u32,
    #[serde(default)]
    pub circuit_broken: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_break_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fact_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl FrontierCell {
    pub fn effective_trust(&self) -> FrontierTrust {
        if self.is_decoy_candidate || self.trust == FrontierTrust::IsolatedNoise {
            FrontierTrust::IsolatedNoise
        } else {
            self.trust
        }
    }

    /// Computes effective scheduling priority after zero-entropy sibling subtree damping
    /// (exempting fixed dictionary action leaves).
    pub fn effective_priority(&self, prefix_map: &BTreeMap<String, PrefixDampingRecord>) -> f64 {
        let trust = self.effective_trust();
        let mut score = match trust {
            FrontierTrust::IsolatedNoise => self.base_priority.min(DECOY_FLOOR),
            FrontierTrust::Inferred => self.base_priority.min(INFERRED_PRIORITY).max(0.05),
            FrontierTrust::Confirmed => self.base_priority.max(0.01),
        };
        if matches!(self.state, FrontierCellState::ReopenCandidate { .. })
            && trust != FrontierTrust::IsolatedNoise
        {
            score += REOPEN_PRIORITY_BONUS;
        }
        let mult = if is_fixed_action_leaf(&self.surface_key) {
            1.0
        } else {
            matching_prefix_multiplier(&self.path_prefix, prefix_map)
        };
        score * mult
    }

    /// High-priority remaining means `Confirmed` trust, non-decoy, non-circuit-broken, and still
    /// uncovered/reopenable (excluding `Inferred`, `IsolatedNoise`, and retry-exhausted `EnvError`).
    pub fn is_high_priority_remaining(&self) -> bool {
        if self.effective_trust() != FrontierTrust::Confirmed
            || self.circuit_broken
            || self.base_priority <= DECOY_FLOOR
        {
            return false;
        }
        match self.state {
            FrontierCellState::Uncovered
            | FrontierCellState::InProgress { .. }
            | FrontierCellState::ReopenCandidate { .. } => true,
            FrontierCellState::EnvError { retries, .. } => retries < DEFAULT_MAX_ENV_ERROR_RETRIES,
            FrontierCellState::Verified { .. }
            | FrontierCellState::HardClosed { .. }
            | FrontierCellState::ScopedTried { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierSummary {
    pub total: usize,
    pub covered: usize,
    pub verified: usize,
    pub hard_closed: usize,
    pub scoped_tried: usize,
    pub uncovered: usize,
    pub in_progress: usize,
    pub reopen_candidates: usize,
    pub env_error: usize,
    #[serde(default)]
    pub env_error_exhausted: usize,
    pub circuit_broken: usize,
    pub decoy_candidates: usize,
    pub high_priority_remaining: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierUpdateKind {
    Verified,
    HardClosed,
    ScopedTried,
    EnvError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierCellUpdate {
    pub surface_key: String,
    pub dimension: String,
    pub outcome: FrontierUpdateKind,
    #[serde(default)]
    pub scope: Option<String>,
    pub evidence_event_id: String,
    #[serde(default)]
    pub linked_new_facts: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    pub author: AgentId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierUpdateResult {
    pub cell: FrontierCell,
    pub rejected_circuit_broken: bool,
    pub downgraded_to_env_error: bool,
    pub tripped_circuit_breaker: bool,
}

/// Derives the stable blackboard key for `(surface_key, dimension)`.
pub fn frontier_cell_key(surface_key: &str, dimension: &str) -> String {
    let norm_surface = surface_key.trim();
    let norm_dim = dimension.trim();
    let hash = fnv1a_hex(format!("{norm_surface}\0{norm_dim}").as_bytes());
    format!(
        "{FRONTIER_CELL_PREFIX}{}-{}-{}",
        slugify(norm_surface),
        slugify(norm_dim),
        &hash[..10]
    )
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

fn matching_prefix_multiplier(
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

async fn is_transport_failure_event(event_log: &dyn EventLog, evidence_event_id: &str) -> bool {
    let trimmed = evidence_event_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(snap) = verify_evidence_event(event_log, trimmed).await
        && snap.timed_out
    {
        return true;
    }
    let Ok(Some(ev)) = event_log
        .get(&qioqio_core::EventId::from_string(trimmed))
        .await
    else {
        return false;
    };
    if let EventPayload::ToolResult { output, .. } = &ev.payload {
        if output
            .metadata
            .get("timed_out")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return true;
        }
        let lower = output.content.to_ascii_lowercase();
        let transport_signals = [
            "timed out",
            "timeout",
            "connection reset",
            "econnreset",
            "econnrefused",
            "connection refused",
            "broken pipe",
            "unexpected eof",
            "502 bad gateway",
            "503 service unavailable",
            "504 gateway timeout",
        ];
        if transport_signals.iter().any(|sig| lower.contains(sig)) {
            return true;
        }
    }
    false
}

/// Deterministic 2-D frontier controller operating directly over any `BlackboardStore`.
pub struct FrontierMatrix;

impl FrontierMatrix {
    pub async fn load_all(store: &dyn BlackboardStore) -> CoreResult<Vec<FrontierCell>> {
        let entries = store
            .list(BlackboardQuery {
                layer: None,
                kind: None,
                prefix: Some(FRONTIER_CELL_PREFIX.to_owned()),
                top_k: LEDGER_QUERY_TOP_K,
            })
            .await?;
        let mut cells = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value) {
                cells.push(cell);
            }
        }
        Ok(cells)
    }

    pub async fn get_cell(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
    ) -> CoreResult<Option<FrontierCell>> {
        let key = frontier_cell_key(surface_key, dimension);
        let Some(entry) = store.read(&key).await? else {
            return Ok(None);
        };
        let cell = serde_json::from_value::<FrontierCell>(entry.value)?;
        Ok(Some(cell))
    }

    async fn write_cell(
        store: &dyn BlackboardStore,
        cell: &FrontierCell,
        author: &AgentId,
    ) -> CoreResult<()> {
        let entry = BlackboardEntry::new(
            cell.cell_key.clone(),
            BlackboardLayer::Working,
            BlackboardEntryKind::Hint,
            serde_json::to_value(cell)?,
            author.clone(),
        );
        store.write(entry).await?;
        Ok(())
    }

    /// Upserts an initial `Uncovered` cell (or promotes a previously lower-trust cell when
    /// a higher-trust reference is later observed). Never overwrites existing progress.
    pub async fn upsert_cell(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        base_priority: f64,
        is_decoy_candidate: bool,
        author: &AgentId,
    ) -> CoreResult<(FrontierCell, bool)> {
        let trust = if is_decoy_candidate {
            FrontierTrust::IsolatedNoise
        } else {
            FrontierTrust::Confirmed
        };
        Self::upsert_cell_with_trust(
            store,
            surface_key,
            dimension,
            base_priority,
            trust,
            None,
            None,
            author,
        )
        .await
    }

    /// Domain-agnostic upsert with explicit `FrontierTrust`, provenance `evidence_event_id`,
    /// and optional opaque metadata (`meta`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_cell_with_trust(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        base_priority: f64,
        trust: FrontierTrust,
        evidence_event_id: Option<&str>,
        meta: Option<Value>,
        author: &AgentId,
    ) -> CoreResult<(FrontierCell, bool)> {
        let surface_key = surface_key.trim();
        let dimension = dimension.trim();
        if surface_key.is_empty() || dimension.is_empty() {
            return Err(CoreError::Blackboard(
                "frontier surface_key and dimension must not be empty".to_owned(),
            ));
        }

        let is_decoy_candidate = trust == FrontierTrust::IsolatedNoise;
        let cell_key = frontier_cell_key(surface_key, dimension);
        let effective_base = match trust {
            FrontierTrust::IsolatedNoise => base_priority.min(DECOY_FLOOR),
            FrontierTrust::Inferred => base_priority.min(INFERRED_PRIORITY).max(0.05),
            FrontierTrust::Confirmed => base_priority.max(0.05),
        };

        let trust_rank = |t: FrontierTrust| -> u8 {
            match t {
                FrontierTrust::IsolatedNoise => 0,
                FrontierTrust::Inferred => 1,
                FrontierTrust::Confirmed => 2,
            }
        };

        if let Some(mut existing) = Self::get_cell(store, surface_key, dimension).await? {
            let mut changed = false;
            let old_trust = existing.effective_trust();
            if trust_rank(trust) > trust_rank(old_trust) {
                existing.trust = trust;
                existing.is_decoy_candidate = is_decoy_candidate;
                existing.base_priority = effective_base.max(existing.base_priority);
                changed = true;
            } else if !is_decoy_candidate && effective_base > existing.base_priority {
                existing.base_priority = effective_base;
                changed = true;
            }
            if existing.evidence_event_id.is_none()
                && let Some(ev) = evidence_event_id.filter(|s| !s.trim().is_empty())
            {
                existing.evidence_event_id = Some(ev.trim().to_owned());
                changed = true;
            }
            if existing.meta.is_none() && meta.is_some() {
                existing.meta = meta;
                changed = true;
            }
            if changed {
                existing.updated_at = Utc::now();
                Self::write_cell(store, &existing, author).await?;
            }
            return Ok((existing, false));
        }

        let cell = FrontierCell {
            cell_key,
            surface_key: surface_key.to_owned(),
            dimension: dimension.to_owned(),
            path_prefix: derive_path_prefix(surface_key),
            state: FrontierCellState::Uncovered,
            base_priority: effective_base,
            is_decoy_candidate,
            trust,
            consecutive_scoped_strikes: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: None,
            evidence_event_id: evidence_event_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            meta,
            notes: None,
            updated_at: Utc::now(),
        };
        Self::write_cell(store, &cell, author).await?;
        Ok((cell, true))
    }

    /// Registers one `surface_key` across multiple orthogonal dimensions.
    pub async fn register_surface(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimensions: &[&str],
        base_priority: f64,
        is_decoy_candidate: bool,
        author: &AgentId,
    ) -> CoreResult<Vec<FrontierCell>> {
        let mut out = Vec::with_capacity(dimensions.len());
        for dim in dimensions {
            let (cell, _) = Self::upsert_cell(
                store,
                surface_key,
                dim,
                base_priority,
                is_decoy_candidate,
                author,
            )
            .await?;
            out.push(cell);
        }
        Ok(out)
    }

    /// Records the structured verdict of probing `(surface_key, dimension)`.
    ///
    /// - Transport timeouts / connection drops force `EnvError` (never closing or striking).
    /// - `ScopedTried` adds only the tested scope to this cell; sibling dimensions stay untouched.
    /// - Reaching `max_strikes` consecutive `ScopedTried` attempts with 0 new linked facts
    ///   physically trips the circuit breaker and locks the branch.
    pub async fn record_cell_result(
        store: &dyn BlackboardStore,
        event_log: Option<&dyn EventLog>,
        update: FrontierCellUpdate,
        max_strikes: u32,
    ) -> CoreResult<FrontierUpdateResult> {
        let max_strikes = max_strikes.max(1);
        let (mut cell, _) = Self::upsert_cell(
            store,
            &update.surface_key,
            &update.dimension,
            DEFAULT_PRIORITY,
            false,
            &update.author,
        )
        .await?;

        if cell.circuit_broken {
            return Ok(FrontierUpdateResult {
                cell,
                rejected_circuit_broken: true,
                downgraded_to_env_error: false,
                tripped_circuit_breaker: false,
            });
        }

        let transport_drop = if let Some(log) = event_log {
            is_transport_failure_event(log, &update.evidence_event_id).await
        } else {
            false
        };

        let (effective_outcome, downgraded_to_env_error) = if transport_drop
            && update.outcome != FrontierUpdateKind::EnvError
        {
            (FrontierUpdateKind::EnvError, true)
        } else {
            (update.outcome, false)
        };

        let mut tripped_circuit_breaker = false;
        let has_new_facts = !update.linked_new_facts.is_empty();

        match effective_outcome {
            FrontierUpdateKind::Verified => {
                cell.state = FrontierCellState::Verified {
                    evidence_event_id: update.evidence_event_id.clone(),
                };
                cell.trust = FrontierTrust::Confirmed;
                cell.is_decoy_candidate = false;
                cell.consecutive_scoped_strikes = 0;
            }
            FrontierUpdateKind::HardClosed => {
                cell.state = FrontierCellState::HardClosed {
                    evidence_event_id: update.evidence_event_id.clone(),
                };
                cell.consecutive_scoped_strikes = 0;
            }
            FrontierUpdateKind::EnvError => {
                let prev_retries = match &cell.state {
                    FrontierCellState::EnvError { retries, .. } => *retries,
                    _ => 0,
                };
                cell.state = FrontierCellState::EnvError {
                    retries: prev_retries.saturating_add(1),
                    last_event_id: (!update.evidence_event_id.trim().is_empty())
                        .then_some(update.evidence_event_id.clone()),
                };
            }
            FrontierUpdateKind::ScopedTried => {
                let mut scopes = match &cell.state {
                    FrontierCellState::ScopedTried { scopes, .. } => scopes.clone(),
                    FrontierCellState::ReopenCandidate { prior_scopes, .. } => prior_scopes.clone(),
                    _ => BTreeSet::new(),
                };
                let prev_attempts = match &cell.state {
                    FrontierCellState::ScopedTried { attempts, .. } => *attempts,
                    _ => 0,
                };
                if let Some(scope) = update
                    .scope
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    scopes.insert(scope.to_owned());
                }
                cell.state = FrontierCellState::ScopedTried {
                    scopes,
                    attempts: prev_attempts.saturating_add(1),
                    last_event_id: update.evidence_event_id.clone(),
                };
                if has_new_facts {
                    cell.consecutive_scoped_strikes = 0;
                } else {
                    cell.consecutive_scoped_strikes =
                        cell.consecutive_scoped_strikes.saturating_add(1);
                    if cell.consecutive_scoped_strikes >= max_strikes {
                        cell.circuit_broken = true;
                        cell.circuit_break_reason = Some(format!(
                            "3-strike circuit breaker tripped after {} consecutive ScopedTried attempts with 0 new facts on ({}, {})",
                            cell.consecutive_scoped_strikes, cell.surface_key, cell.dimension
                        ));
                        tripped_circuit_breaker = true;
                    }
                }
            }
        }

        if let Some(notes) = update.notes {
            cell.notes = Some(notes);
        }
        cell.updated_at = Utc::now();
        Self::write_cell(store, &cell, &update.author).await?;

        Ok(FrontierUpdateResult {
            cell,
            rejected_circuit_broken: false,
            downgraded_to_env_error,
            tripped_circuit_breaker,
        })
    }

    /// Auto-Reopen: flips affected non-circuit-broken `ScopedTried` cells to `ReopenCandidate`
    /// when a new `Verified Fact` arrives (credential/pivot facts reopen across all matching
    /// or auth-relevant `ScopedTried` cells; targeted facts reopen cells matching `target_hint`).
    pub async fn reopen_on_verified_fact(
        store: &dyn BlackboardStore,
        fact_key: &str,
        target_hint: Option<&str>,
        is_credential_or_pivot: bool,
        author: &AgentId,
    ) -> CoreResult<Vec<String>> {
        let cells = Self::load_all(store).await?;
        let target_norm = target_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let mut reopened = Vec::new();
        let now = Utc::now();

        for mut cell in cells {
            if cell.circuit_broken {
                continue;
            }
            let FrontierCellState::ScopedTried { scopes, .. } = &cell.state else {
                continue;
            };
            let matches_target = target_norm.as_deref().is_some_and(|t| {
                let s_low = cell.surface_key.to_ascii_lowercase();
                let p_low = cell.path_prefix.to_ascii_lowercase();
                s_low.contains(t) || t.contains(&s_low) || p_low.contains(t)
            });
            if !is_credential_or_pivot && !matches_target {
                continue;
            }
            let prior_scopes = scopes.clone();
            cell.state = FrontierCellState::ReopenCandidate {
                reason: format!("new verified fact '{fact_key}'"),
                prior_scopes,
            };
            cell.consecutive_scoped_strikes = 0;
            cell.updated_at = now;
            Self::write_cell(store, &cell, author).await?;
            reopened.push(cell.cell_key);
        }

        Ok(reopened)
    }

    /// Pops Top-`k` eligible (`Uncovered | ReopenCandidate | EnvError`, non-circuit-broken)
    /// cells ranked by damped effective priority and atomically transitions them to `InProgress`.
    pub async fn pop_top_k(
        store: &dyn BlackboardStore,
        k: usize,
        owner: &AgentId,
    ) -> CoreResult<Vec<FrontierCell>> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let cells = Self::load_all(store).await?;
        let prefix_map = load_prefix_damping_map(store).await?;

        let mut ranked: Vec<(f64, FrontierCell)> = cells
            .into_iter()
            .filter(|c| !c.circuit_broken && c.state.is_dispatchable())
            .map(|c| {
                let score = c.effective_priority(&prefix_map);
                (score, c)
            })
            .collect();

        ranked.sort_by(|(sa, ca), (sb, cb)| {
            sb.total_cmp(sa)
                .then_with(|| ca.surface_key.cmp(&cb.surface_key))
                .then_with(|| ca.dimension.cmp(&cb.dimension))
        });

        let now = Utc::now();
        let mut popped = Vec::with_capacity(k.min(ranked.len()));
        for (_, mut cell) in ranked.into_iter().take(k) {
            cell.state = FrontierCellState::InProgress {
                claimed_by: Some(owner.as_str().to_owned()),
                claimed_at: now,
            };
            cell.updated_at = now;
            Self::write_cell(store, &cell, owner).await?;
            popped.push(cell);
        }
        Ok(popped)
    }

    /// Lists remaining high-priority cells (non-decoy, non-circuit-broken, uncovered/reopenable)
    /// sorted by effective priority descending.
    pub async fn high_priority_remaining(
        store: &dyn BlackboardStore,
    ) -> CoreResult<Vec<FrontierCell>> {
        let cells = Self::load_all(store).await?;
        let prefix_map = load_prefix_damping_map(store).await?;
        let mut remaining: Vec<(f64, FrontierCell)> = cells
            .into_iter()
            .filter(FrontierCell::is_high_priority_remaining)
            .map(|c| (c.effective_priority(&prefix_map), c))
            .collect();
        remaining.sort_by(|(sa, ca), (sb, cb)| {
            sb.total_cmp(sa)
                .then_with(|| ca.surface_key.cmp(&cb.surface_key))
                .then_with(|| ca.dimension.cmp(&cb.dimension))
        });
        Ok(remaining.into_iter().map(|(_, c)| c).collect())
    }

    /// Computes live coverage telemetry summary for HUD, `M07` stop gate, and `M11` pump waves.
    pub async fn summary(store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
        let cells = Self::load_all(store).await?;
        let mut out = FrontierSummary {
            total: cells.len(),
            ..FrontierSummary::default()
        };
        for cell in &cells {
            if cell.is_decoy_candidate {
                out.decoy_candidates += 1;
            }
            if cell.circuit_broken {
                out.circuit_broken += 1;
            }
            if cell.is_high_priority_remaining() {
                out.high_priority_remaining += 1;
            }
            match &cell.state {
                FrontierCellState::Uncovered => out.uncovered += 1,
                FrontierCellState::InProgress { .. } => out.in_progress += 1,
                FrontierCellState::Verified { .. } => {
                    out.verified += 1;
                    out.covered += 1;
                }
                FrontierCellState::HardClosed { .. } => {
                    out.hard_closed += 1;
                    out.covered += 1;
                }
                FrontierCellState::ScopedTried { .. } => {
                    out.scoped_tried += 1;
                    out.covered += 1;
                }
                FrontierCellState::EnvError { retries, .. } => {
                    out.env_error += 1;
                    if *retries >= DEFAULT_MAX_ENV_ERROR_RETRIES {
                        out.env_error_exhausted += 1;
                    }
                }
                FrontierCellState::ReopenCandidate { .. } => out.reopen_candidates += 1,
            }
        }
        Ok(out)
    }
}

/// Convenience helper for telemetry collectors (`crates/cli`) to query frontier progress.
pub async fn load_frontier_summary(store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
    FrontierMatrix::summary(store).await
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
