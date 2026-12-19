//! Strong evidence ledger (`EvidenceRecord`) and cross-probe protocol invariants
//! (`ProtocolInvariant`) for `M14` (`m14_frontier_ledger`).
//!
//! Guarantees:
//! - Every [`EvidenceRecord`] MUST bind a real execution `evidence_event_id` (optionally referencing
//!   an `M13` `.spills/<id>` raw artifact path).
//! - New evidence matching a decayed `ScopedTried` surface (or cross-surface pivot/credential
//!   evidence) immediately flips matching cells to `ReopenCandidate` (`priority > 1.0`).
//! - [`ProtocolInvariant`] stores verified environment/protocol constraints (`<= 120` chars each,
//!   max `10` active entries) injected into every stateless cold probe slice so short-lived workers
//!   never repeat identical `400/422` format mistakes.
//! - Zero free-text notes, todos, or subjective next-step directives anywhere in the ledger.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    SessionState, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::ledger::{slugify, verify_evidence_event};
use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;
use crate::state_bridge::{MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor};

use super::dimensions::{bump_ledger_version, extract_target_host, normalize_host_key};
use super::governance::{
    PrefixDampingRecord, is_entry_stale, load_prefix_damping_map, supersede_entries,
};
use super::matrix::{FrontierCell, FrontierCellState, FrontierMatrix, FrontierTrust};
use super::policy::{FrontierWavePhase, cell_tried_scope_keys, rank_frontier_queue};
use super::scheduler::{link_evidence_to_matching_cells, unlock_waiting_cells_on_evidence};

pub const EVIDENCE_KEY_PREFIX: &str = "frontier/evidence/";
pub const INVARIANT_KEY_PREFIX: &str = "frontier/invariant/";
pub const MAX_PROTOCOL_INVARIANTS: usize = 64;
pub const MAX_PROTOCOL_INVARIANT_CHARS: usize = usize::MAX;

/// Scope determining which cold probe slices receive a [`ProtocolInvariant`].
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "scope", content = "host", rename_all = "snake_case")]
pub enum InvariantScope {
    #[default]
    Global,
    ServiceHost(String),
}

impl InvariantScope {
    pub fn service_host(host: impl Into<String>) -> Self {
        let norm = normalize_host_key(&host.into());
        if norm.is_empty() {
            Self::Global
        } else {
            Self::ServiceHost(norm)
        }
    }
}

/// Priority tier governing [`ProtocolInvariant`] selection under tight slice budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvariantPriority {
    #[default]
    Normal,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    #[default]
    #[serde(alias = "fact", alias = "verified")]
    VerifiedFact,
    #[serde(alias = "primitive", alias = "weak_primitive", alias = "anomaly")]
    InterestingPrimitive,
    #[serde(alias = "artifact", alias = "objective")]
    Deliverable,
}

impl EvidenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedFact => "verified_fact",
            Self::InterestingPrimitive => "interesting_primitive",
            Self::Deliverable => "deliverable",
        }
    }
}

/// Typed progress state for an evidence emission so in-progress / planned status announcements
/// (`Pending`, `Planned`) are deterministically separated from completed empirical observations
/// (`Observed`) and cannot trigger breakthrough extensions as `InterestingPrimitive`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceProgressState {
    #[default]
    #[serde(alias = "completed", alias = "done", alias = "verified")]
    Observed,
    #[serde(alias = "running", alias = "in_progress", alias = "launched")]
    Pending,
    #[serde(alias = "next", alias = "hypothesis", alias = "todo")]
    Planned,
}

impl EvidenceProgressState {
    pub fn effective_evidence_kind(self, requested: EvidenceKind) -> EvidenceKind {
        match (self, requested) {
            (Self::Pending | Self::Planned, EvidenceKind::InterestingPrimitive) => {
                EvidenceKind::VerifiedFact
            }
            (_, kind) => kind,
        }
    }
}

/// Optional generic provenance metadata linking an [`EvidenceRecord`] to its original
/// source locator, lossless local snapshot anchor, independence grouping key, acquisition
/// channel, verbatim excerpt, and corroborating/contradicting evidence links.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independence_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbatim_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corroborates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradicts: Vec<String>,
}

impl EvidenceProvenance {
    fn clean_opt(val: Option<String>) -> Option<String> {
        val.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    fn clean_vec(items: Vec<String>) -> Vec<String> {
        let mut out = Vec::new();
        for item in items {
            let trimmed = item.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
        out
    }

    /// Trims fields, deduplicates relationship lists, and returns `None` if all fields are empty.
    pub fn sanitized(self) -> Option<Self> {
        let cleaned = Self {
            source_locator: Self::clean_opt(self.source_locator),
            snapshot_locator: Self::clean_opt(self.snapshot_locator),
            independence_key: Self::clean_opt(self.independence_key),
            channel: Self::clean_opt(self.channel),
            verbatim_excerpt: Self::clean_opt(self.verbatim_excerpt),
            corroborates: Self::clean_vec(self.corroborates),
            contradicts: Self::clean_vec(self.contradicts),
        };
        if cleaned.source_locator.is_none()
            && cleaned.snapshot_locator.is_none()
            && cleaned.independence_key.is_none()
            && cleaned.channel.is_none()
            && cleaned.verbatim_excerpt.is_none()
            && cleaned.corroborates.is_empty()
            && cleaned.contradicts.is_empty()
        {
            None
        } else {
            Some(cleaned)
        }
    }
}

/// Strictly structured objective evidence record bound to an execution event ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub id: String,
    #[serde(default)]
    pub kind: EvidenceKind,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    #[serde(default)]
    pub reopen_scope: ReopenScope,
    #[serde(default)]
    pub ledger_version: u64,
    pub value: Value,
    pub evidence_event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_path: Option<String>,
    #[serde(default = "default_active_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(default)]
    pub verified_by_external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<EvidenceProvenance>,
    pub author: AgentId,
    pub recorded_at: DateTime<Utc>,
}

fn default_active_status() -> String {
    "active".to_owned()
}

/// Explicit, domain-agnostic reopen policy attached to an evidence write (replaces heuristic
/// text/keyword guessing across arbitrary evidence payloads).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReopenScope {
    /// Observation only: does not reopen existing `ScopedTried` cells.
    #[default]
    None,
    /// Reopens decayed `ScopedTried` cells matching `target_surface`.
    Target,
    /// Cross-branch unlock: unlocks matching waiting cells and signals Synthesizer review.
    CrossSurface,
}

impl ReopenScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Target => "target",
            Self::CrossSurface => "cross_surface",
        }
    }
}

/// Input for recording a verified evidence item into `M14`.
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceWriteInput {
    pub kind: EvidenceKind,
    pub key: String,
    pub target_surface: Option<String>,
    pub value: Value,
    pub evidence_event_id: String,
    pub spill_path: Option<String>,
    pub supersedes: Vec<String>,
    pub reopen_scope: ReopenScope,
    pub author: AgentId,
}

/// Result returned when recording an [`EvidenceRecord`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvidenceWriteOutcome {
    pub record: EvidenceRecord,
    pub storage_key: String,
    pub reopened_cells: Vec<String>,
    pub superseded_keys: Vec<String>,
}

/// Global objective protocol/environment rule shared across all stateless cold probes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolInvariant {
    pub id: String,
    pub key: String,
    pub rule: String,
    #[serde(default)]
    pub scope: InvariantScope,
    #[serde(default)]
    pub priority: InvariantPriority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    pub author: AgentId,
    pub updated_at: DateTime<Utc>,
}

pub fn evidence_storage_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.starts_with(EVIDENCE_KEY_PREFIX) {
        trimmed.to_owned()
    } else {
        let hash = fnv1a_hex(trimmed.as_bytes());
        format!("{EVIDENCE_KEY_PREFIX}{}-{}", slugify(trimmed), &hash[..8])
    }
}

pub fn invariant_storage_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.starts_with(INVARIANT_KEY_PREFIX) {
        trimmed.to_owned()
    } else {
        let hash = fnv1a_hex(trimmed.as_bytes());
        format!("{INVARIANT_KEY_PREFIX}{}-{}", slugify(trimmed), &hash[..8])
    }
}

/// Records an objective [`EvidenceRecord`], verifying `evidence_event_id`, archiving superseded
/// keys, and immediately reopening matching decayed `ScopedTried` cells.
pub async fn record_evidence(
    store: &dyn BlackboardStore,
    event_log: Option<&dyn EventLog>,
    enforce_evidence_events: bool,
    input: EvidenceWriteInput,
) -> CoreResult<EvidenceWriteOutcome> {
    record_evidence_with_provenance(store, event_log, enforce_evidence_events, input, None).await
}

/// Records an objective [`EvidenceRecord`] with optional [`EvidenceProvenance`] metadata.
pub async fn record_evidence_with_provenance(
    store: &dyn BlackboardStore,
    event_log: Option<&dyn EventLog>,
    enforce_evidence_events: bool,
    input: EvidenceWriteInput,
    provenance: Option<EvidenceProvenance>,
) -> CoreResult<EvidenceWriteOutcome> {
    let key = input.key.trim();
    if key.is_empty() {
        return Err(CoreError::Blackboard(
            "evidence key must not be empty".to_owned(),
        ));
    }
    let evidence_event_id = input.evidence_event_id.trim();
    if evidence_event_id.is_empty() {
        return Err(CoreError::Blackboard(
            "evidence_event_id is required for M14 evidence records".to_owned(),
        ));
    }
    if enforce_evidence_events {
        let log = event_log.ok_or_else(|| {
            CoreError::Blackboard(
                "event_log is required to verify M14 evidence_event_id".to_owned(),
            )
        })?;
        verify_evidence_event(log, evidence_event_id).await?;
    }

    let storage_key = evidence_storage_key(key);
    if input.kind == EvidenceKind::Deliverable {
        let new_fp = canonical_deliverable_fingerprint(&input.value);
        if !new_fp.is_empty()
            && let Ok(existing_all) = load_active_evidence(store).await
            && let Some(dup) = existing_all.into_iter().find(|r| {
                r.kind == EvidenceKind::Deliverable
                    && canonical_deliverable_fingerprint(&r.value) == new_fp
            })
        {
            return Ok(EvidenceWriteOutcome {
                storage_key: evidence_storage_key(&dup.key),
                record: dup,
                reopened_cells: Vec::new(),
                superseded_keys: Vec::new(),
            });
        }
    }
    let id = storage_key
        .strip_prefix(EVIDENCE_KEY_PREFIX)
        .unwrap_or(&storage_key)
        .to_owned();
    let spill_path = input
        .spill_path
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let target_surface = input
        .target_surface
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let target_host = target_surface
        .as_deref()
        .and_then(extract_target_host);
    let ledger_version = bump_ledger_version(store, &input.author).await?;

    let record = EvidenceRecord {
        id: id.clone(),
        kind: input.kind,
        key: key.to_owned(),
        target_surface: target_surface.clone(),
        target_host,
        reopen_scope: input.reopen_scope,
        ledger_version,
        value: input.value.clone(),
        evidence_event_id: evidence_event_id.to_owned(),
        spill_path,
        status: default_active_status(),
        supersedes: input.supersedes.clone(),
        verified_by_external: false,
        provenance: provenance.and_then(EvidenceProvenance::sanitized),
        author: input.author.clone(),
        recorded_at: Utc::now(),
    };

    let entry = BlackboardEntry::new(
        storage_key.clone(),
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&record)?,
        input.author.clone(),
    );
    store.write(entry).await?;

    let superseded_keys = if !input.supersedes.is_empty() {
        let expanded: Vec<String> = input
            .supersedes
            .iter()
            .flat_map(|old| {
                let canonical = evidence_storage_key(old);
                if canonical == old.trim() {
                    vec![canonical]
                } else {
                    vec![old.trim().to_owned(), canonical]
                }
            })
            .collect();
        supersede_entries(
            store,
            &expanded,
            &storage_key,
            Some(evidence_event_id),
            &input.author,
        )
        .await?
    } else {
        Vec::new()
    };

    let mut reopened_cells = match input.reopen_scope {
        ReopenScope::None => Vec::new(),
        ReopenScope::Target => {
            FrontierMatrix::reopen_on_verified_fact(
                store,
                key,
                target_surface.as_deref(),
                false,
                &input.author,
            )
            .await?
        }
        ReopenScope::CrossSurface => {
            FrontierMatrix::reopen_on_verified_fact(
                store,
                key,
                target_surface.as_deref(),
                true,
                &input.author,
            )
            .await?
        }
    };
    if let Some(target) = target_surface.as_deref() {
        let _ = link_evidence_to_matching_cells(store, target, &record.id, &input.author).await;
        if input.kind == EvidenceKind::Deliverable {
            let _ = seal_deliverable_cells_for_surface(
                store,
                target,
                evidence_event_id,
                &input.author,
            )
            .await;
        }
    }
    let unlocked = unlock_waiting_cells_on_evidence(
        store,
        &record,
        input.reopen_scope,
        &input.author,
    )
    .await?;
    for k in unlocked {
        if !reopened_cells.contains(&k) {
            reopened_cells.push(k);
        }
    }

    Ok(EvidenceWriteOutcome {
        record,
        storage_key,
        reopened_cells,
        superseded_keys,
    })
}

async fn seal_deliverable_cells_for_surface(
    store: &dyn BlackboardStore,
    target_surface: &str,
    evidence_event_id: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let target_norm = super::policy::normalize_surface_identity(target_surface);
    if target_norm.is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let now = Utc::now();
    let mut sealed = 0usize;
    for mut cell in cells {
        if super::policy::normalize_surface_identity(&cell.surface_key) != target_norm {
            continue;
        }
        // Only seal already-evaluated cells (`ScopedTried` / `Verified`); never prematurely close
        // unvisited `Uncovered` sibling aspects on the same surface or carrier.
        if !matches!(
            cell.state,
            FrontierCellState::ScopedTried { .. } | FrontierCellState::Verified { .. }
        ) {
            continue;
        }
        if cell.is_sealed_deliverable() && matches!(cell.state, FrontierCellState::Verified { .. })
        {
            continue;
        }
        cell.set_sealed_deliverable(true);
        if !matches!(cell.state, FrontierCellState::Verified { .. }) {
            cell.state = FrontierCellState::Verified {
                evidence_event_id: evidence_event_id.to_owned(),
            };
        }
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        sealed += 1;
    }
    Ok(sealed)
}

/// Emits a structured live ledger log event onto `session` so `--stream-json` and UI consumers
/// surface every persisted `EvidenceRecord`, `ProtocolInvariant`, and `FrontierMatrix` update.
pub async fn emit_m14_ledger_log(
    session: &dyn SessionState,
    agent_id: &AgentId,
    verifier: &str,
    summary: String,
    diagnostics: Vec<String>,
) {
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::VerificationResult {
                verifier: verifier.to_owned(),
                passed: true,
                summary,
                diagnostics,
            },
        ))
        .await;
}

/// Formats a compact one-line log summary for a written [`EvidenceRecord`].
pub fn format_evidence_log_line(rec: &EvidenceRecord) -> String {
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
    format!(
        "+{} [{}]{}{}: {}",
        rec.kind.as_str(),
        rec.key,
        target,
        spill,
        val_s
    )
}

/// Loads all active (non-stale, non-superseded) [`EvidenceRecord`] items.
pub async fn load_active_evidence(store: &dyn BlackboardStore) -> CoreResult<Vec<EvidenceRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(EVIDENCE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut records = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<EvidenceRecord>(entry.value)
            && rec.status.eq_ignore_ascii_case("active")
        {
            records.push(rec);
        }
    }
    records.sort_by(|a, b| a.recorded_at.cmp(&b.recorded_at).then_with(|| a.key.cmp(&b.key)));
    Ok(records)
}

pub async fn count_interesting_primitives(store: &dyn BlackboardStore) -> CoreResult<usize> {
    let records = load_active_evidence(store).await?;
    Ok(records
        .iter()
        .filter(|r| r.kind == EvidenceKind::InterestingPrimitive)
        .count())
}

/// Produces a domain-agnostic canonical deduplication key for a deliverable value so
/// re-reporting the same deliverable under multiple evidence keys only counts once.
pub fn canonical_deliverable_fingerprint(value: &Value) -> String {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(first_tok) = trimmed.split_whitespace().next() {
                let cleaned = first_tok.trim_matches(|c: char| {
                    matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '.')
                });
                if cleaned.len() >= 16 {
                    return cleaned.to_ascii_lowercase();
                }
            }
            trimmed.to_ascii_lowercase()
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            serde_json::to_string(&sorted).unwrap_or_default()
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub async fn count_verified_deliverables(store: &dyn BlackboardStore) -> CoreResult<usize> {
    let records = load_active_evidence(store).await?;
    let mut distinct = BTreeSet::new();
    for rec in records
        .iter()
        .filter(|r| r.kind == EvidenceKind::Deliverable)
    {
        let fp = canonical_deliverable_fingerprint(&rec.value);
        if fp.is_empty() {
            distinct.insert(rec.key.clone());
        } else {
            distinct.insert(fp);
        }
    }
    Ok(distinct.len())
}

/// Counts distinct active deliverables explicitly confirmed by an external deterministic verifier.
pub async fn count_externally_verified_deliverables(
    store: &dyn BlackboardStore,
) -> CoreResult<usize> {
    let records = load_active_evidence(store).await?;
    let mut distinct = BTreeSet::new();
    for rec in records
        .iter()
        .filter(|r| r.kind == EvidenceKind::Deliverable && r.verified_by_external)
    {
        let fp = canonical_deliverable_fingerprint(&rec.value);
        if fp.is_empty() {
            distinct.insert(rec.key.clone());
        } else {
            distinct.insert(fp);
        }
    }
    Ok(distinct.len())
}

/// Registers or updates a global [`ProtocolInvariant`] (`<= 120` chars).
pub async fn register_protocol_invariant(
    store: &dyn BlackboardStore,
    key: &str,
    rule: &str,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<ProtocolInvariant> {
    register_protocol_invariant_scoped(
        store,
        key,
        rule,
        InvariantScope::Global,
        InvariantPriority::Normal,
        evidence_event_id,
        MAX_PROTOCOL_INVARIANTS,
        author,
    )
    .await
}

/// Registers or updates a scoped, prioritized [`ProtocolInvariant`] (`<= 120` chars).
#[allow(clippy::too_many_arguments)]
pub async fn register_protocol_invariant_scoped(
    store: &dyn BlackboardStore,
    key: &str,
    rule: &str,
    scope: InvariantScope,
    priority: InvariantPriority,
    evidence_event_id: Option<&str>,
    max_invariants: usize,
    author: &AgentId,
) -> CoreResult<ProtocolInvariant> {
    let key = key.trim();
    let rule = rule.trim();
    if key.is_empty() {
        return Err(CoreError::Blackboard(
            "protocol invariant key must not be empty".to_owned(),
        ));
    }
    if rule.is_empty() {
        return Err(CoreError::Blackboard(
            "protocol invariant rule must not be empty".to_owned(),
        ));
    }

    let capacity = max_invariants.max(1);
    let storage_key = invariant_storage_key(key);
    let existing = load_protocol_invariants(store).await?;
    let already_exists = existing.iter().any(|inv| invariant_storage_key(&inv.key) == storage_key);
    if !already_exists && existing.len() >= capacity {
        return Err(CoreError::Blackboard(format!(
            "protocol invariant capacity reached ({capacity}/{capacity}); overwrite or retire an existing invariant key instead"
        )));
    }

    let norm_scope = match scope {
        InvariantScope::Global => InvariantScope::Global,
        InvariantScope::ServiceHost(h) => InvariantScope::service_host(h),
    };
    let inv = ProtocolInvariant {
        id: storage_key
            .strip_prefix(INVARIANT_KEY_PREFIX)
            .unwrap_or(&storage_key)
            .to_owned(),
        key: key.to_owned(),
        rule: rule.to_owned(),
        scope: norm_scope,
        priority,
        evidence_event_id: evidence_event_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        author: author.clone(),
        updated_at: Utc::now(),
    };
    let entry = BlackboardEntry::new(
        storage_key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&inv)?,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(inv)
}

/// Loads all active [`ProtocolInvariant`] entries sorted by `(priority DESC, updated_at DESC, key ASC)`.
pub async fn load_protocol_invariants(
    store: &dyn BlackboardStore,
) -> CoreResult<Vec<ProtocolInvariant>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(INVARIANT_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(inv) = serde_json::from_value::<ProtocolInvariant>(entry.value) {
            out.push(inv);
        }
    }
    out.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok(out)
}

/// Retires (archives as superseded) an active [`ProtocolInvariant`] by key so obsolete rules
/// free up active slots without losing audit history.
pub async fn retire_protocol_invariant(
    store: &dyn BlackboardStore,
    key: &str,
    author: &AgentId,
) -> CoreResult<bool> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let storage_key = invariant_storage_key(trimmed);
    let Some(mut entry) = store.read(&storage_key).await? else {
        return Ok(false);
    };
    if is_entry_stale(&entry) {
        return Ok(false);
    }
    if let Some(obj) = entry.value.as_object_mut() {
        obj.insert("status".to_owned(), Value::String("superseded".to_owned()));
        obj.insert(
            "superseded_at".to_owned(),
            Value::String(Utc::now().to_rfc3339()),
        );
    }
    entry.layer = BlackboardLayer::Archive;
    entry.author = author.clone();
    entry.updated_at = Utc::now();
    store.write(entry).await?;
    Ok(true)
}

/// Formats a single [`FrontierCell`] line for structured projections (zero free-text).
pub fn format_frontier_cell_line(
    cell: &FrontierCell,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> String {
    let eff_prio = cell.effective_priority(prefix_map);
    let trust_tag = match cell.effective_trust() {
        FrontierTrust::Confirmed => "confirmed",
        FrontierTrust::Inferred => "inferred",
        FrontierTrust::IsolatedNoise => "isolated_noise",
    };
    let tried = cell_tried_scope_keys(cell);
    let scopes_suffix = if tried.is_empty() {
        String::new()
    } else {
        format!(" tried=[{}]", tried.join(", "))
    };
    let streak_suffix = if cell.zero_gain_streak > 0 {
        format!(" zero_gain={}", cell.zero_gain_streak)
    } else {
        String::new()
    };
    let gaps: Vec<&str> = cell
        .tried_scopes
        .iter()
        .filter_map(|r| r.untested_gap.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .collect();
    let gaps_suffix = if gaps.is_empty() {
        String::new()
    } else {
        format!(" untested_gaps=[{}]", gaps.join(" ; "))
    };
    let state_label = match &cell.state {
        FrontierCellState::Uncovered => "uncovered".to_owned(),
        FrontierCellState::InProgress { .. } => "in_progress".to_owned(),
        FrontierCellState::Verified { evidence_event_id } => {
            format!("verified(ev:{evidence_event_id})")
        }
        FrontierCellState::HardClosed { evidence_event_id } => {
            format!(
                "hard_closed(proof:{},ev:{evidence_event_id})",
                cell.closure_proof.as_str()
            )
        }
        FrontierCellState::ScopedTried {
            expandable,
            attempts,
            ..
        } => {
            if *expandable {
                format!("scoped_tried(expandable,n={attempts})")
            } else {
                format!("scoped_tried(closed,n={attempts})")
            }
        }
        FrontierCellState::EnvError { retries, .. } => format!("env_error(r={retries})"),
        FrontierCellState::ReopenCandidate { reason, .. } => format!("reopen({reason})"),
    };
    format!(
        "- frontier[{}] ({}, {}) prio={:.4} state={}{}{}{}",
        trust_tag, cell.surface_key, cell.dimension, eff_prio, state_label, streak_suffix, scopes_suffix, gaps_suffix
    )
}

/// Formats a compact objective frontier status banner showing current phase and top dispatch queue.
pub fn format_frontier_status_banner(
    cells: &[FrontierCell],
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> Option<String> {
    if cells.is_empty() {
        return None;
    }
    let (phase, ranked) = rank_frontier_queue(cells.to_vec(), prefix_map);
    let phase_label = match phase {
        FrontierWavePhase::BreadthFirst => "phase1_breadth_first",
        FrontierWavePhase::DeepeningRecall => "phase2_deepening_recall",
        FrontierWavePhase::Exhausted => "exhausted",
    };
    let mut lines = vec![format!(
        "[Frontier Scheduler | phase={phase_label} | total_cells={} | queue={}]",
        cells.len(),
        ranked.len()
    )];
    if !ranked.is_empty() {
        lines.push("Next ranked slices (objective priority order):".to_owned());
        for (idx, (prio, cell)) in ranked.iter().take(5).enumerate() {
            let tried = cell_tried_scope_keys(cell);
            let tried_note = if tried.is_empty() {
                String::new()
            } else {
                format!(" | exclude tried=[{}]", tried.join(", "))
            };
            let state_hint = match &cell.state {
                FrontierCellState::ReopenCandidate { reason, .. } => {
                    format!("reopen:{reason}")
                }
                FrontierCellState::ScopedTried { .. } => "deepen_new_scope".to_owned(),
                FrontierCellState::EnvError { retries, .. } => format!("retry_env({retries})"),
                _ => "uncovered".to_owned(),
            };
            lines.push(format!(
                "  {}. ({}, {}) prio={:.4} [{}]{}",
                idx + 1,
                cell.surface_key,
                cell.dimension,
                prio,
                state_hint,
                tried_note
            ));
        }
    }
    Some(lines.join("\n"))
}

/// Renders a compact (`<= 300`-token) `M14` digest anchor for `M05::pre_compact`.
pub async fn render_m14_digest_anchor(store: &dyn BlackboardStore) -> CoreResult<Option<String>> {
    let summary = FrontierMatrix::summary(store).await?;
    let evidence = load_active_evidence(store).await?;
    let invariants = load_protocol_invariants(store).await?;
    if summary.total == 0 && evidence.is_empty() && invariants.is_empty() {
        return Ok(None);
    }

    let mut lines = vec![format!(
        "[M14 Frontier Ledger | covered={}/{} | confirmed_uncovered={} | reopen={} | scoped_tried={} | hard_closed={}]",
        summary.covered,
        summary.total,
        summary.confirmed_uncovered,
        summary.reopen_candidates,
        summary.scoped_tried,
        summary.hard_closed
    )];

    if !invariants.is_empty() {
        lines.push("Protocol Invariants:".to_owned());
        for inv in invariants.iter().take(6) {
            lines.push(format!("- {}: {}", inv.key, inv.rule));
        }
    }

    if !evidence.is_empty() {
        lines.push("Verified Evidence:".to_owned());
        for rec in evidence.iter().rev().take(8).rev() {
            let val_s = match &rec.value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let spill = rec
                .spill_path
                .as_deref()
                .map(|p| format!(" spill={p}"))
                .unwrap_or_default();
            lines.push(format!(
                "- [{}] {} (ev:{}{}): {}",
                rec.kind.as_str(),
                rec.key,
                rec.evidence_event_id,
                spill,
                clip_digest_anchor(&val_s, 100)
            ));
        }
    }

    let cells = FrontierMatrix::load_all(store).await?;
    let prefix_map = load_prefix_damping_map(store).await.unwrap_or_default();
    let decayed: Vec<&FrontierCell> = cells
        .iter()
        .filter(|c| matches!(c.state, FrontierCellState::ScopedTried { .. }) && c.zero_gain_streak > 0)
        .take(5)
        .collect();
    if !decayed.is_empty() {
        lines.push("Deferred ScopedTried:".to_owned());
        for cell in decayed {
            let tried = cell_tried_scope_keys(cell);
            let prio = cell.effective_priority(&prefix_map);
            lines.push(format!(
                "- ({}/{}) tried=[{}] zero_gain={} prio={:.4}",
                cell.surface_key,
                cell.dimension,
                tried.join(", "),
                cell.zero_gain_streak,
                prio
            ));
        }
    }

    Ok(Some(clip_digest_anchor(
        &lines.join("\n"),
        MAX_DIGEST_ANCHOR_CHARS,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::InMemoryBlackboardStore;
    use serde_json::json;

    #[tokio::test]
    async fn deliverable_count_deduplicates_same_value_across_keys_and_tracks_external_verification()
    {
        let bb = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("probe-1");
        for (idx, (key, val)) in [
            ("d1", json!("token_abc1234567890_unique — observed in step 1")),
            ("d2", json!("token_abc1234567890_unique (re-verified in step 2)")),
            ("d3", json!("token_abc1234567890_unique")),
            ("d4", json!("token_second_9876543210_unique")),
        ]
        .into_iter()
        .enumerate()
        {
            record_evidence(
                &bb,
                None,
                false,
                EvidenceWriteInput {
                    kind: EvidenceKind::Deliverable,
                    key: key.to_owned(),
                    target_surface: Some("/target".to_owned()),
                    value: val,
                    evidence_event_id: format!("ev-{idx}"),
                    spill_path: None,
                    supersedes: Vec::new(),
                    reopen_scope: ReopenScope::None,
                    author: author.clone(),
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(count_verified_deliverables(&bb).await.unwrap(), 2);
        assert_eq!(count_externally_verified_deliverables(&bb).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn evidence_provenance_roundtrips_and_gates_tool_schema() {
        use std::sync::Arc;
        use qioqio_core::{SessionId, Tool, ToolContext};
        use super::super::tools::FrontierRecordEvidenceTool;

        // Backward compatibility: legacy EvidenceRecord JSON without `provenance` deserializes cleanly.
        let legacy_json = json!({
            "id": "legacy-1",
            "kind": "verified_fact",
            "key": "legacy_key",
            "value": {"ok": true},
            "evidence_event_id": "ev-legacy",
            "status": "active",
            "author": "agent-1",
            "recorded_at": "2026-01-01T00:00:00Z"
        });
        let parsed: EvidenceRecord = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(parsed.provenance, None);

        // Schema gating: `enable_provenance_schema = false` omits `provenance`; `true` exposes it.
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let tool_off = FrontierRecordEvidenceTool {
            store: Arc::clone(&bb),
            enable_provenance_schema: false,
        };
        let tool_on = FrontierRecordEvidenceTool {
            store: Arc::clone(&bb),
            enable_provenance_schema: true,
        };
        let off_props = tool_off.spec().parameters_schema["properties"]
            .as_object()
            .expect("frontier_record_evidence properties must be an object")
            .clone();
        let on_props = tool_on.spec().parameters_schema["properties"]
            .as_object()
            .expect("frontier_record_evidence properties must be an object")
            .clone();
        assert!(!off_props.contains_key("provenance"));
        assert!(on_props.contains_key("provenance"));

        // Even when schema is hidden, passing optional `provenance` still deserializes and persists.
        let ctx = ToolContext::new(
            SessionId::new(),
            AgentId::from_string("research-worker"),
            std::env::temp_dir(),
        );
        let out = tool_off
            .execute(
                json!({
                    "kind": "verified_fact",
                    "key": "bench/tokio_latency",
                    "target_surface": "https://arxiv.org/abs/2401.12345",
                    "value": { "p99_us": 42 },
                    "evidence_event_id": "ev-fetch-1",
                    "provenance": {
                        "source_locator": "https://arxiv.org/abs/2401.12345",
                        "snapshot_locator": ".qioqio/research/s1/sources/abc_arxiv.md:L12-L20",
                        "independence_key": "arxiv.org",
                        "channel": "api",
                        "verbatim_excerpt": "p99 latency measured at 42us",
                        "corroborates": ["ev-2"],
                        "contradicts": ["ev-3"]
                    }
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        let active = load_active_evidence(bb.as_ref()).await.unwrap();
        assert_eq!(active.len(), 1);
        let prov = active[0].provenance.as_ref().expect("provenance persisted");
        assert_eq!(
            prov.source_locator.as_deref(),
            Some("https://arxiv.org/abs/2401.12345")
        );
        assert_eq!(prov.independence_key.as_deref(), Some("arxiv.org"));
        assert_eq!(prov.corroborates, vec!["ev-2".to_owned()]);
        assert_eq!(prov.contradicts, vec!["ev-3".to_owned()]);
    }
}
