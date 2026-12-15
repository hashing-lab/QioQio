//! Frontier governance primitives for `M14`:
//! - Isomorphic subtree damping (`0.1x` weight penalty after `>= 5` identical response
//!   skeletons under the same URI namespace prefix with zero new evidence)
//! - Active asset lease lifecycle & stale invalidation on auth/transport failures
//!   (`401 Unauthorized`, `ECONNREFUSED`, or explicit superseding evidence)

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::m04_state_blackboard::ledger::slugify;
use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::dimensions::{ExplorationDimension, bump_ledger_version};
use super::lease_host::AssetLeaseKind;
use super::ledger::{EvidenceKind, load_active_evidence};
use super::policy::{ClosureOrigin, ClosureProofKind, PriorityTier};
use super::reachability::{derive_and_upsert_edge_from_lease, mark_edges_stale_for_lease};
use super::scheduler::unlock_waiting_cells_on_lease;

pub const PREFIX_DAMPING_KEY_PREFIX: &str = "frontier/prefix_stats/";
pub const ASSET_LEASE_KEY_PREFIX: &str = "frontier/asset/";
pub const ISOMORPHIC_DAMPING_THRESHOLD: usize = 5;
pub const ISOMORPHIC_DAMPING_FACTOR: f64 = 0.1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrefixDampingRecord {
    pub path_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_skeleton_hash: Option<String>,
    pub consecutive_identical_count: usize,
    pub damped: bool,
    pub weight_multiplier: f64,
    pub updated_at: DateTime<Utc>,
}

impl PrefixDampingRecord {
    pub fn new(path_prefix: impl Into<String>) -> Self {
        Self {
            path_prefix: path_prefix.into(),
            last_skeleton_hash: None,
            consecutive_identical_count: 0,
            damped: false,
            weight_multiplier: 1.0,
            updated_at: Utc::now(),
        }
    }
}

pub fn prefix_damping_storage_key(path_prefix: &str) -> String {
    let norm = path_prefix.trim();
    let digest = fnv1a_hex(norm.as_bytes());
    format!(
        "{PREFIX_DAMPING_KEY_PREFIX}{}-{}",
        slugify(norm),
        &digest[..8]
    )
}

pub async fn load_prefix_damping_map(
    store: &dyn BlackboardStore,
) -> CoreResult<BTreeMap<String, PrefixDampingRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(PREFIX_DAMPING_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut map = BTreeMap::new();
    for entry in entries {
        if let Ok(rec) = serde_json::from_value::<PrefixDampingRecord>(entry.value) {
            map.insert(rec.path_prefix.clone(), rec);
        }
    }
    Ok(map)
}

/// Observes a response skeleton hash under `path_prefix`. After `>= threshold` (default 5)
/// consecutive identical skeletons with zero new topology/evidence, applies `0.1x` damping.
pub async fn observe_prefix_response(
    store: &dyn BlackboardStore,
    path_prefix: &str,
    skeleton_hash: &str,
    produced_new_topology_or_fact: bool,
    threshold: usize,
    author: &AgentId,
) -> CoreResult<PrefixDampingRecord> {
    let threshold = threshold.max(1);
    let key = prefix_damping_storage_key(path_prefix);
    let mut rec = match store.read(&key).await? {
        Some(entry) => serde_json::from_value::<PrefixDampingRecord>(entry.value)
            .unwrap_or_else(|_| PrefixDampingRecord::new(path_prefix)),
        None => PrefixDampingRecord::new(path_prefix),
    };

    if produced_new_topology_or_fact {
        rec.consecutive_identical_count = 0;
        rec.last_skeleton_hash = Some(skeleton_hash.to_owned());
        rec.damped = false;
        rec.weight_multiplier = 1.0;
    } else if rec.last_skeleton_hash.as_deref() == Some(skeleton_hash) {
        rec.consecutive_identical_count = rec.consecutive_identical_count.saturating_add(1);
    } else {
        rec.last_skeleton_hash = Some(skeleton_hash.to_owned());
        rec.consecutive_identical_count = 1;
    }

    if rec.consecutive_identical_count >= threshold {
        rec.damped = true;
        rec.weight_multiplier = ISOMORPHIC_DAMPING_FACTOR;
    }
    rec.updated_at = Utc::now();

    let entry = BlackboardEntry::new(
        key,
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        serde_json::to_value(&rec)?,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(rec)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetStatus {
    Active,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetLeaseRecord {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_kind: Option<AssetLeaseKind>,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub status: AssetStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_listen_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_artifact_id: Option<String>,
    /// Optional deterministic one-line liveness/reuse check command for downstream workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    /// Timestamp when this reusable handle was last confirmed live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_at: Option<DateTime<Utc>>,
    /// Concise domain-agnostic usage note (clipped <= 200 chars) explaining how to reuse the handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub ledger_version: u64,
    pub updated_at: DateTime<Utc>,
}

impl AssetLeaseRecord {
    /// Returns `true` when this lease carries an `expires_at` timestamp at or before `now`.
    pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| now >= exp)
    }

    /// Formats a clear worker/synthesizer expiration label when this lease is expired at `now`.
    pub fn expiration_status_label_at(&self, now: DateTime<Utc>) -> Option<String> {
        if !self.is_expired_at(now) {
            return None;
        }
        match self
            .refresh_artifact_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(art_id) => Some(format!("[EXPIRED — rerun {art_id} to refresh]")),
            None => Some("[EXPIRED — refresh before reuse]".to_owned()),
        }
    }
}

pub fn asset_lease_storage_key(id: &str) -> String {
    if id.starts_with(ASSET_LEASE_KEY_PREFIX) {
        id.to_owned()
    } else {
        format!("{ASSET_LEASE_KEY_PREFIX}{id}")
    }
}

pub async fn register_asset_lease(
    store: &dyn BlackboardStore,
    record: AssetLeaseRecord,
    author: &AgentId,
) -> CoreResult<AssetLeaseRecord> {
    register_asset_lease_with_origin(store, record, None, author).await
}

pub async fn register_asset_lease_with_origin(
    store: &dyn BlackboardStore,
    mut record: AssetLeaseRecord,
    from_entity: Option<&str>,
    author: &AgentId,
) -> CoreResult<AssetLeaseRecord> {
    if record.lease_kind.is_none() {
        record.lease_kind = Some(AssetLeaseKind::from_kind_str(&record.kind));
    }
    let now = Utc::now();
    if record.status == AssetStatus::Active {
        record.ledger_version = bump_ledger_version(store, author).await?;
        if record.last_verified_at.is_none() {
            record.last_verified_at = Some(now);
        }
    }
    record.updated_at = now;
    let key = asset_lease_storage_key(&record.id);
    let layer = if record.status == AssetStatus::Active {
        BlackboardLayer::Core
    } else {
        BlackboardLayer::Archive
    };
    let entry = BlackboardEntry::new(
        key,
        layer,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&record)?,
        author.clone(),
    );
    store.write(entry).await?;
    if record.status == AssetStatus::Active {
        let _ = derive_and_upsert_edge_from_lease(store, &record, from_entity, author).await;
        let _ = unlock_waiting_cells_on_lease(store, &record, author).await;
    }
    Ok(record)
}

pub async fn load_active_assets(store: &dyn BlackboardStore) -> CoreResult<Vec<AssetLeaseRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: None,
            prefix: Some(ASSET_LEASE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if let Ok(rec) = serde_json::from_value::<AssetLeaseRecord>(entry.value)
            && rec.status == AssetStatus::Active
        {
            out.push(rec);
        }
    }
    Ok(out)
}

pub async fn mark_asset_stale(
    store: &dyn BlackboardStore,
    id_or_key: &str,
    reason: &str,
    superseded_by: Option<&str>,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<bool> {
    let key = asset_lease_storage_key(id_or_key);
    let Some(existing) = store.read(&key).await? else {
        return Ok(false);
    };
    if let Ok(mut asset) = serde_json::from_value::<AssetLeaseRecord>(existing.value.clone()) {
        if asset.status == AssetStatus::Stale {
            return Ok(false);
        }
        asset.status = AssetStatus::Stale;
        asset.invalidated_reason = Some(reason.to_owned());
        if let Some(sup) = superseded_by {
            asset.superseded_by = Some(sup.to_owned());
        }
        if let Some(ev) = evidence_event_id {
            asset.evidence_event_id = Some(ev.to_owned());
        }
        asset.updated_at = Utc::now();
        let entry = BlackboardEntry::new(
            key,
            BlackboardLayer::Archive,
            BlackboardEntryKind::Fact,
            serde_json::to_value(&asset)?,
            author.clone(),
        );
        store.write(entry).await?;
        let _ = mark_edges_stale_for_lease(store, &asset.id, author).await;
        return Ok(true);
    }

    let stale_val = match existing.value {
        Value::Object(mut map) => {
            map.insert("status".to_owned(), json!("stale"));
            map.insert("invalidated_reason".to_owned(), json!(reason));
            if let Some(sup) = superseded_by {
                map.insert("superseded_by".to_owned(), json!(sup));
            }
            if let Some(ev) = evidence_event_id {
                map.insert("invalidation_evidence_event_id".to_owned(), json!(ev));
            }
            Value::Object(map)
        }
        other => json!({
            "previous_value": other,
            "status": "stale",
            "invalidated_reason": reason,
            "superseded_by": superseded_by,
            "invalidation_evidence_event_id": evidence_event_id,
        }),
    };
    let entry = BlackboardEntry::new(
        existing.key,
        BlackboardLayer::Archive,
        existing.kind,
        stale_val,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(true)
}

pub async fn supersede_entries(
    store: &dyn BlackboardStore,
    supersedes: &[String],
    replacement_key: &str,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<Vec<String>> {
    let mut invalidated = Vec::new();
    for raw_id in supersedes {
        let trimmed = raw_id.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reason = format!("superseded by '{replacement_key}'");
        let hit = if store.read(trimmed).await?.is_some() {
            mark_asset_stale(
                store,
                trimmed,
                &reason,
                Some(replacement_key),
                evidence_event_id,
                author,
            )
            .await?
        } else {
            mark_asset_stale(
                store,
                &asset_lease_storage_key(trimmed),
                &reason,
                Some(replacement_key),
                evidence_event_id,
                author,
            )
            .await?
        };
        if hit {
            invalidated.push(trimmed.to_owned());
        }
    }
    Ok(invalidated)
}

/// Scans tool output for auth (`401`) or transport (`ECONNREFUSED`) invalidation signals,
/// archiving stale active asset leases.
pub async fn invalidate_assets_from_tool_output(
    store: &dyn BlackboardStore,
    command_hint: &str,
    output_text: &str,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<Vec<String>> {
    let lower_out = output_text.to_ascii_lowercase();
    let lower_cmd = command_hint.to_ascii_lowercase();
    let is_401 = lower_out.contains("401 unauthorized")
        || lower_out.contains("http/1.1 401")
        || lower_out.contains("http/2 401")
        || lower_out.contains("http/1.0 401")
        || lower_out.contains("status: 401");
    let is_conn_refused =
        lower_out.contains("econnrefused") || lower_out.contains("connection refused");

    if !is_401 && !is_conn_refused {
        return Ok(Vec::new());
    }

    let active = load_active_assets(store).await?;
    let mut invalidated = Vec::new();
    for asset in active {
        let kind_l = asset.kind.to_ascii_lowercase();
        let handle_l = asset.handle.to_ascii_lowercase();
        let id_l = asset.id.to_ascii_lowercase();
        let target_match = asset
            .target
            .as_deref()
            .map(str::to_ascii_lowercase)
            .is_some_and(|t| !t.is_empty() && (lower_cmd.contains(&t) || lower_out.contains(&t)));
        let handle_match = (!handle_l.is_empty()
            && (lower_cmd.contains(&handle_l) || lower_out.contains(&handle_l)))
            || lower_cmd.contains(&id_l)
            || lower_out.contains(&id_l);

        let kind_matches_401 = is_401
            && matches!(
                kind_l.as_str(),
                "cookie" | "token" | "jwt" | "session" | "credential" | "bearer" | "auth"
            );
        let kind_matches_refused = is_conn_refused
            && matches!(kind_l.as_str(), "tunnel" | "pivot" | "socks" | "proxy" | "ssh");

        let should_invalidate =
            (kind_matches_401 && (handle_match || target_match || lower_cmd.is_empty()))
                || (kind_matches_refused && (handle_match || target_match || lower_cmd.is_empty()));

        if should_invalidate {
            let reason = if is_401 {
                "HTTP 401 Unauthorized observed in tool output"
            } else {
                "ECONNREFUSED observed in tool output"
            };
            if mark_asset_stale(store, &asset.id, reason, None, evidence_event_id, author).await? {
                invalidated.push(asset.id);
            }
        }
    }

    Ok(invalidated)
}

pub fn is_entry_stale(entry: &BlackboardEntry) -> bool {
    entry.layer == BlackboardLayer::Archive
        || entry
            .value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| {
                s.eq_ignore_ascii_case("stale") || s.eq_ignore_ascii_case("superseded")
            })
}

pub fn format_synthesis_footer(verified_fact_delta: usize) -> String {
    format!(
        "[FrontierLedger +{verified_fact_delta} verified evidence records: synthesize cross-branch interactions]"
    )
}

fn parse_scoped_cell_selector<'a>(
    raw: &'a str,
    explicit_dim: Option<&'a str>,
) -> (&'a str, Option<&'a str>) {
    let trimmed = raw.trim();
    if let Some(dim) = explicit_dim.map(str::trim).filter(|d| !d.is_empty()) {
        return (trimmed, Some(dim));
    }
    if let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
        && let Some((surface_part, dim_part)) = inner.rsplit_once(',')
    {
        let s = surface_part.trim();
        let d = dim_part.trim();
        if !s.is_empty()
            && !d.is_empty()
            && !d.chars().any(char::is_whitespace)
            && !d.contains('/')
        {
            return (s, Some(d));
        }
    }
    (trimmed, None)
}

/// Outcome returned by [`retire_frontier_cells_versioned`] distinguishing cells retired from
/// stale retirement requests rejected by the optimistic `snapshot_version` guard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetireCellsReport {
    pub retired: usize,
    pub skipped_stale_version: usize,
    #[serde(default)]
    pub soft_demoted: usize,
    #[serde(default)]
    pub skipped_protected: usize,
}

/// Retires (marks `HardClosed`) non-verified frontier cells matching an exact surface or
/// structural surface prefix (minimum 4 chars, never bare `"/"`), optionally narrowed to a single
/// `dimension`, guarding against concurrent stale retirements when `max_cell_version` is provided
/// (cells mutated after `snapshot_version`, i.e. `cell.ledger_version > snapshot_version`, are
/// preserved untouched).
pub async fn retire_frontier_cells_versioned(
    store: &dyn BlackboardStore,
    selector: &str,
    dimension: Option<&str>,
    max_cell_version: Option<u64>,
    evidence_event_id: &str,
    author: &AgentId,
) -> CoreResult<RetireCellsReport> {
    retire_frontier_cells_versioned_with_guard(
        store,
        selector,
        dimension,
        max_cell_version,
        evidence_event_id,
        ClosureProofKind::StructuralAbsence,
        false,
        author,
    )
    .await
}

/// Guarded version of [`retire_frontier_cells_versioned`] that enforces the domain-agnostic
/// anti-false-disproof discipline when `enforce_anti_false_disproof` is `true`:
/// - Protects `InProgress`, `ReopenCandidate`, sealed deliverable cells, and cells linked to
///   active `InterestingPrimitive`/`Deliverable` evidence (`skipped_protected`).
/// - Automatically soft-demotes (`PriorityTier::Deferred`, clearing active boosts) instead of
///   hard-closing whenever `closure_proof == BoundedSample` OR a prefix match hits an unprobed
///   `Uncovered` cell (`soft_demoted`).
#[allow(clippy::too_many_arguments)]
pub async fn retire_frontier_cells_versioned_with_guard(
    store: &dyn BlackboardStore,
    selector: &str,
    dimension: Option<&str>,
    max_cell_version: Option<u64>,
    evidence_event_id: &str,
    closure_proof: ClosureProofKind,
    enforce_anti_false_disproof: bool,
    author: &AgentId,
) -> CoreResult<RetireCellsReport> {
    let (raw_sel, target_dim) = parse_scoped_cell_selector(selector, dimension);
    let ev_id = evidence_event_id.trim();
    if raw_sel.is_empty() || ev_id.is_empty() {
        return Ok(RetireCellsReport::default());
    }
    let canon_sel = super::policy::canonicalize_surface_key(raw_sel);
    let norm_sel = super::policy::normalize_surface_identity(raw_sel);
    let allow_prefix = raw_sel.len() >= 4 && norm_sel != "/";
    let aliases = super::carrier::ArtifactAliasIndex::load(store).await?;

    let protected_evidence_ids: BTreeSet<String> = if enforce_anti_false_disproof {
        load_active_evidence(store)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|ev| {
                matches!(
                    ev.kind,
                    EvidenceKind::InterestingPrimitive | EvidenceKind::Deliverable
                )
            })
            .flat_map(|ev| [ev.id, ev.key])
            .collect()
    } else {
        BTreeSet::new()
    };

    let cells = super::matrix::FrontierMatrix::load_all(store).await?;
    let mut report = RetireCellsReport::default();
    let now = Utc::now();
    for mut cell in cells {
        if matches!(
            cell.state,
            super::matrix::FrontierCellState::Verified { .. }
                | super::matrix::FrontierCellState::HardClosed { .. }
        ) {
            continue;
        }
        if let Some(dim) = target_dim {
            let exact_dim = cell.dimension.eq_ignore_ascii_case(dim);
            let canon_match = cell.canonical_dimension.is_some_and(|cd| {
                cd == ExplorationDimension::from_raw(dim).0
                    && cell.dimension.eq_ignore_ascii_case(cd.as_str())
            });
            if !exact_dim && !canon_match {
                continue;
            }
        }
        let cell_norm = super::policy::normalize_surface_identity(&cell.surface_key);
        let exact = cell.surface_key == raw_sel
            || cell.surface_key == canon_sel
            || cell_norm == norm_sel
            || super::carrier::same_carrier_surface(&cell.surface_key, raw_sel, &aliases);
        let prefix = allow_prefix
            && (cell.surface_key.starts_with(raw_sel)
                || cell.surface_key.starts_with(&canon_sel)
                || cell_norm.starts_with(&norm_sel));
        if !exact && !prefix {
            continue;
        }
        if let Some(snapshot_ver) = max_cell_version
            && cell.ledger_version > snapshot_ver
        {
            report.skipped_stale_version += 1;
            continue;
        }
        if enforce_anti_false_disproof {
            let linked_protected = !protected_evidence_ids.is_empty()
                && cell
                    .linked_evidence_ids
                    .iter()
                    .any(|id| protected_evidence_ids.contains(id));
            let is_structural = closure_proof == ClosureProofKind::StructuralAbsence;
            let live_protected = !is_structural
                && matches!(
                    cell.state,
                    super::matrix::FrontierCellState::InProgress { .. }
                        | super::matrix::FrontierCellState::ReopenCandidate { .. }
                );
            if cell.is_sealed_deliverable() || (!is_structural && linked_protected) || live_protected
            {
                report.skipped_protected += 1;
                continue;
            }
            let unprobed_prefix_hit =
                !exact && matches!(cell.state, super::matrix::FrontierCellState::Uncovered);
            if !closure_proof.allows_hard_close() || unprobed_prefix_hit {
                cell.priority_tier = Some(PriorityTier::Deferred);
                cell.active_boosts.clear();
                cell.ledger_version = bump_ledger_version(store, author).await?;
                cell.updated_at = now;
                super::matrix::FrontierMatrix::write_cell(store, &cell, author).await?;
                report.soft_demoted += 1;
                continue;
            }
        }
        cell.state = super::matrix::FrontierCellState::HardClosed {
            evidence_event_id: ev_id.to_owned(),
        };
        cell.closure_proof = closure_proof;
        cell.closure_origin = ClosureOrigin::Synthesizer;
        cell.evidence_event_id = Some(ev_id.to_owned());
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.closed_at_version = cell.ledger_version;
        cell.updated_at = now;
        super::matrix::FrontierMatrix::write_cell(store, &cell, author).await?;
        report.retired += 1;
    }
    Ok(report)
}

/// Retires (marks `HardClosed`) non-verified frontier cells matching an exact surface or
/// structural surface prefix (minimum 4 chars, never bare `"/"`), optionally narrowed to a single
/// `dimension`, bound to an objective `evidence_event_id`.
pub async fn retire_frontier_cells_scoped(
    store: &dyn BlackboardStore,
    selector: &str,
    dimension: Option<&str>,
    evidence_event_id: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    Ok(retire_frontier_cells_versioned(
        store,
        selector,
        dimension,
        None,
        evidence_event_id,
        author,
    )
    .await?
    .retired)
}

/// Retires (marks `HardClosed`) non-verified frontier cells matching an exact surface or
/// structural surface prefix (minimum 4 chars, never bare `"/"`), bound to an objective
/// `evidence_event_id`. Enables symmetric pruning alongside expansion without domain heuristics.
pub async fn retire_frontier_cells(
    store: &dyn BlackboardStore,
    selector: &str,
    evidence_event_id: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    retire_frontier_cells_scoped(store, selector, None, evidence_event_id, author).await
}

/// Recovers frontier cells orphaned in `InProgress` by a previously terminated/killed driver
/// process when a single authoritative `FrontierDriver` starts or resumes a session.
pub async fn recover_orphaned_in_progress_cells(
    store: &dyn BlackboardStore,
    author: &AgentId,
) -> CoreResult<usize> {
    let cells = super::matrix::FrontierMatrix::load_all(store).await?;
    let mut recovered = 0usize;
    let now = Utc::now();
    for mut cell in cells {
        if !matches!(cell.state, super::matrix::FrontierCellState::InProgress { .. }) {
            continue;
        }
        cell.state = if cell.tried_scopes.is_empty() {
            super::matrix::FrontierCellState::Uncovered
        } else if let Some(reason) = cell.reopen_reason.clone() {
            super::matrix::FrontierCellState::ReopenCandidate {
                reason,
                prior_scopes: cell
                    .tried_scopes
                    .iter()
                    .map(|r| r.scope_key.clone())
                    .collect(),
            }
        } else {
            let scopes = cell
                .tried_scopes
                .iter()
                .map(|r| r.scope_key.clone())
                .collect();
            let last_event_id = cell
                .tried_scopes
                .last()
                .map(|r| r.evidence_event_id.clone())
                .unwrap_or_default();
            super::matrix::FrontierCellState::ScopedTried {
                scopes,
                tried_scopes: cell.tried_scopes.clone(),
                expandable: true,
                attempts: cell.tried_scopes.len() as u32,
                last_event_id,
            }
        };
        cell.updated_at = now;
        super::matrix::FrontierMatrix::write_cell(store, &cell, author).await?;
        recovered += 1;
    }
    Ok(recovered)
}

#[cfg(test)]
mod tests {
    use qioqio_core::{AgentId, InMemoryBlackboardStore};

    use super::*;
    use crate::m14_frontier_ledger::ledger::{
        load_protocol_invariants, register_protocol_invariant, retire_protocol_invariant,
    };
    use crate::m14_frontier_ledger::matrix::{
        FrontierCellState, FrontierMatrix, FrontierTrust, FrontierUpdateKind,
    };

    #[tokio::test]
    async fn query_values_collapse_while_distinct_hosts_stay_separate() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("test");

        let (c1, created1) = FrontierMatrix::upsert_cell_with_trust(
            &store,
            "GET /app.php?lang=a&c=cmd1",
            "input",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-1"),
            None,
            &author,
        )
        .await
        .unwrap();
        let (c2, created2) = FrontierMatrix::upsert_cell_with_trust(
            &store,
            "GET /app.php?c=cmd2&lang=b",
            "input",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-2"),
            None,
            &author,
        )
        .await
        .unwrap();
        assert!(created1);
        assert!(!created2, "different query values on same param keys must collapse");
        assert_eq!(c1.surface_key, "GET /app.php?c&lang");
        assert_eq!(c1.cell_key, c2.cell_key);

        let (_, h1) = FrontierMatrix::upsert_cell_with_trust(
            &store,
            "GET http://203.0.113.4:80/service",
            "access",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-3"),
            None,
            &author,
        )
        .await
        .unwrap();
        let (_, h2) = FrontierMatrix::upsert_cell_with_trust(
            &store,
            "GET http://198.51.100.1:80/service",
            "access",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-4"),
            None,
            &author,
        )
        .await
        .unwrap();
        assert!(h1 && h2, "distinct authorities must remain distinct frontier cells");
        assert_eq!(FrontierMatrix::load_all(&store).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn retire_frontier_cells_and_invariants_prune_cleanly_without_root_wipe() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synth");

        FrontierMatrix::upsert_cell(&store, "http://198.51.100.20/a", "access", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "http://198.51.100.21/b", "access", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "http://203.0.113.4:80/service", "access", 1.0, false, &author)
            .await
            .unwrap();
        // Bare "/" must never prefix-wipe unrelated cells.
        assert_eq!(retire_frontier_cells(&store, "/", "ev-root", &author).await.unwrap(), 0);
        // Retiring unreachable prefix closes only matching cells.
        let closed = retire_frontier_cells(&store, "http://198.51.100.", "ev-dead", &author)
            .await
            .unwrap();
        assert_eq!(closed, 2);
        let kept = FrontierMatrix::get_cell(&store, "http://203.0.113.4:80/service", "access")
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(kept.state, FrontierCellState::Uncovered));

        // Retiring an invariant removes it from active list and frees its slot.
        register_protocol_invariant(&store, "old_rule", "stale assumption", Some("ev-1"), &author)
            .await
            .unwrap();
        assert_eq!(load_protocol_invariants(&store).await.unwrap().len(), 1);
        assert!(retire_protocol_invariant(&store, "old_rule", &author).await.unwrap());
        assert!(load_protocol_invariants(&store).await.unwrap().is_empty());
        let _ = FrontierUpdateKind::Verified;
    }

    #[tokio::test]
    async fn retire_frontier_cells_scoped_handles_explicit_dimension_and_tuple_selector() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synth");
        FrontierMatrix::upsert_cell(&store, "GET /svc?q", "dim_a", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "GET /svc?q", "dim_b", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "GET /svc?q", "dim_c", 1.0, false, &author)
            .await
            .unwrap();

        let n1 = retire_frontier_cells(&store, "(GET /svc?q, dim_a)", "ev-1", &author)
            .await
            .unwrap();
        assert_eq!(n1, 1);
        assert!(matches!(
            FrontierMatrix::get_cell(&store, "GET /svc?q", "dim_a")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::HardClosed { .. }
        ));
        assert_eq!(
            FrontierMatrix::get_cell(&store, "GET /svc?q", "dim_b")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::Uncovered
        );

        let n2 = retire_frontier_cells_scoped(
            &store,
            "GET /svc?q",
            Some("dim_b"),
            "ev-2",
            &author,
        )
        .await
        .unwrap();
        assert_eq!(n2, 1);
        assert!(matches!(
            FrontierMatrix::get_cell(&store, "GET /svc?q", "dim_b")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::HardClosed { .. }
        ));
        assert_eq!(
            FrontierMatrix::get_cell(&store, "GET /svc?q", "dim_c")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::Uncovered
        );
    }

    #[tokio::test]
    async fn verified_verdict_and_clean_exit_body_never_falsely_downgrade_to_env_error() {
        use qioqio_core::{
            EventEnvelope, EventLog, EventPayload, ExecutorKind, InMemoryEventLog, ToolCallId,
            ToolOutput,
        };
        use crate::m14_frontier_ledger::matrix::FrontierCellUpdate;

        let store = InMemoryBlackboardStore::new();
        let log = InMemoryEventLog::new();
        let author = AgentId::from_string("probe");

        // 1. Clean exit (is_error=false, exit_code=0) whose target response body mentions
        //    "Connection reset by peer" must NOT trigger a transport failure downgrade even on
        //    HardClosed/ScopedTried.
        let mut ok_meta = std::collections::BTreeMap::new();
        ok_meta.insert("exit_code".to_owned(), serde_json::json!(0));
        let clean_ev = EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput {
                    content: "HTTP/1.1 200 OK\nUpstream reply: Connection reset by peer".to_owned(),
                    is_error: false,
                    metadata: ok_meta,
                    offloaded_path: None,
                },
                duration_ms: 25,
            },
        );
        let clean_id = clean_ev.id.to_string();
        log.append(clean_ev).await.unwrap();

        let res_clean = FrontierMatrix::record_cell_result(
            &store,
            Some(&log),
            FrontierCellUpdate::new(
                "GET /relay?url",
                "input",
                FrontierUpdateKind::ScopedTried,
                clean_id,
                author.clone(),
            )
            .with_scope("probe_scheme_a"),
            3,
        )
        .await
        .unwrap();
        assert!(!res_clean.downgraded_to_env_error);
        assert!(matches!(
            res_clean.cell.state,
            FrontierCellState::ScopedTried { .. }
        ));

        // 2. Explicit Verified verdict must NEVER be downgraded to EnvError even if the final
        //    auxiliary tool step hit a transport error.
        let err_ev = EventEnvelope::new(
            log.head().await.unwrap(),
            author.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c2"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput {
                    content: "curl: (28) Operation timed out".to_owned(),
                    is_error: true,
                    metadata: std::collections::BTreeMap::new(),
                    offloaded_path: None,
                },
                duration_ms: 5000,
            },
        );
        let err_id = err_ev.id.to_string();
        log.append(err_ev).await.unwrap();

        let res_verified = FrontierMatrix::record_cell_result(
            &store,
            Some(&log),
            FrontierCellUpdate::new(
                "GET /relay?url",
                "access",
                FrontierUpdateKind::Verified,
                err_id,
                author.clone(),
            ),
            3,
        )
        .await
        .unwrap();
        assert!(!res_verified.downgraded_to_env_error);
        assert!(matches!(
            res_verified.cell.state,
            FrontierCellState::Verified { .. }
        ));
    }

    #[tokio::test]
    async fn recover_orphaned_in_progress_cells_restores_dispatchability_on_resume() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("driver");
        FrontierMatrix::upsert_cell(&store, "GET /alpha", "input", 1.0, false, &author)
            .await
            .unwrap();
        let (_, claimed) = FrontierMatrix::pop_top_k_with_phase(&store, 1, &author)
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(matches!(
            FrontierMatrix::get_cell(&store, "GET /alpha", "input")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::InProgress { .. }
        ));

        let n = recover_orphaned_in_progress_cells(&store, &author)
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            FrontierMatrix::get_cell(&store, "GET /alpha", "input")
                .await
                .unwrap()
                .unwrap()
                .state,
            FrontierCellState::Uncovered
        );
    }

    #[tokio::test]
    async fn pop_wave_batch_skips_lower_mutating_cell_to_saturate_read_only_concurrency() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("pump");
        FrontierMatrix::upsert_cell(&store, "GET /lead", "read", 1.25, false, &author)
            .await
            .unwrap();
        // Alphabetically ahead of /ro_c and /ro_d at prio 1.0, and tagged mutating ("write").
        FrontierMatrix::upsert_cell(&store, "GET /aa_target", "file_write", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "GET /ro_c", "input", 1.0, false, &author)
            .await
            .unwrap();
        FrontierMatrix::upsert_cell(&store, "GET /ro_d", "access", 1.0, false, &author)
            .await
            .unwrap();

        // Wave 1: lead is read-only -> skips mutating cell and fills all 3 slots concurrently.
        let (_, batch1, ser1) = FrontierMatrix::pop_wave_batch(&store, 3, &author, false)
            .await
            .unwrap();
        assert!(!ser1);
        assert_eq!(batch1.len(), 3);
        let keys1: Vec<&str> = batch1.iter().map(|c| c.surface_key.as_str()).collect();
        assert_eq!(keys1[0], "GET /lead");
        assert!(keys1.contains(&"GET /ro_c"));
        assert!(keys1.contains(&"GET /ro_d"));
        assert!(!keys1.contains(&"GET /aa_target"));

        // Wave 2: mutating cell now leads -> strictly serialized K=1.
        let (_, batch2, ser2) = FrontierMatrix::pop_wave_batch(&store, 3, &author, false)
            .await
            .unwrap();
        assert!(ser2);
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0].surface_key, "GET /aa_target");
        assert_eq!(batch2[0].dimension, "file_write");
    }
}
