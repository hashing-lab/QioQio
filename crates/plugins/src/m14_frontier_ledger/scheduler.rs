//! Continuous pool cell claiming, per-host mutating lock awareness, host fairness,
//! and prerequisite `WaitCondition` unlocking / upstream privilege boosting for `M14`.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::Utc;
use qioqio_core::{AgentId, BlackboardStore, CoreResult};

use super::coalesce::split_carrier_and_sub_anchor;
use super::dimensions::{
    AnalysisAspect, UPSTREAM_AUTH_BOOST_MIN_PRIORITY, WaitCondition, bump_ledger_version,
    extract_target_host, hosts_match, is_compatible_surface_dimension, normalize_host_key,
    select_host_fair_top_k,
};
use super::governance::{AssetLeaseRecord, AssetStatus, load_prefix_damping_map};
use super::lease_host::AssetLeaseKind;
use super::ledger::{EvidenceKind, EvidenceRecord, ReopenScope};
use super::matrix::{
    DEFAULT_MAX_ENV_ERROR_RETRIES, FrontierCell, FrontierCellState, FrontierMatrix,
    FrontierSummary, FrontierTrust,
};
use super::policy::{
    FrontierWavePhase, is_expandable_scoped_cell, is_mutating_frontier_cell,
    normalize_surface_identity, phase1_dispatch_tier, rank_frontier_queue_with_options,
};

/// Result of claiming the next eligible cell for a continuous `JoinSet` worker slot.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaimedPoolCell {
    pub phase: FrontierWavePhase,
    pub cell: FrontierCell,
    pub host_key: String,
    pub is_mutating: bool,
}

/// Returns the normalized host lock key for a frontier cell (`"__local__"` when hostless).
pub fn cell_host_lock_key(cell: &FrontierCell) -> String {
    extract_target_host(&cell.surface_key).unwrap_or_else(|| "__local__".to_owned())
}

/// Claims up to `k` cells applying host fairness and read-only concurrency vs serial mutating
/// fallback (used by legacy `FrontierMatrix::pop_wave_batch`).
pub async fn pop_fair_wave_batch(
    store: &dyn BlackboardStore,
    k: usize,
    owner: &AgentId,
    freeze_inferred: bool,
) -> CoreResult<(FrontierWavePhase, Vec<FrontierCell>, bool)> {
    if k == 0 {
        return Ok((FrontierWavePhase::Exhausted, Vec::new(), false));
    }
    let (phase, ranked) =
        FrontierMatrix::peek_ranked_queue_with_options(store, freeze_inferred).await?;
    let Some((_, first)) = ranked.first() else {
        return Ok((FrontierWavePhase::Exhausted, Vec::new(), false));
    };
    let empty_load = HashMap::new();
    let (selected, serialized_mutating) = if is_mutating_frontier_cell(first) {
        (vec![ranked.into_iter().next().unwrap().1], true)
    } else {
        (select_host_fair_top_k(ranked, k, true, &empty_load), false)
    };
    let popped = claim_cells(store, selected, owner).await?;
    Ok((phase, popped, serialized_mutating))
}

/// Claims a single eligible cell for a continuous `JoinSet` worker pool enforcing:
/// - **Per-host write locking**: skips mutating cells whose `host_key` is currently held in
///   `locked_mutating_hosts`, while allowing read-only cells AND mutating cells on other hosts
///   to run concurrently!
/// - **Host fairness**: prefers hosts with the fewest currently active workers.
/// - **Phase 1 barrier**: when `block_phase2` is `true` (Phase 1 workers still in-flight),
///   defers `DeepeningRecall` until Phase 1 workers complete.
#[allow(clippy::too_many_arguments)]
pub async fn claim_next_pool_cell(
    store: &dyn BlackboardStore,
    owner: &AgentId,
    freeze_inferred: bool,
    locked_mutating_hosts: &HashSet<String>,
    in_flight_host_counts: &HashMap<String, usize>,
    in_flight_surfaces: &HashSet<String>,
    block_phase2: bool,
) -> CoreResult<Option<ClaimedPoolCell>> {
    let cells = FrontierMatrix::load_all(store).await?;
    let prefix_map = load_prefix_damping_map(store).await?;
    let (phase, ranked) = rank_frontier_queue_with_options(cells, &prefix_map, freeze_inferred);
    if ranked.is_empty() {
        return Ok(None);
    }
    if block_phase2 && phase == FrontierWavePhase::DeepeningRecall {
        return Ok(None);
    }

    let eligible: Vec<(f64, FrontierCell)> = ranked
        .into_iter()
        .filter(|(_, cell)| {
            let is_mut = is_mutating_frontier_cell(cell);
            let host_key = cell_host_lock_key(cell);
            !(is_mut && locked_mutating_hosts.contains(&host_key))
        })
        .collect();

    if eligible.is_empty() {
        return Ok(None);
    }

    // Prefer cells whose normalized surface is not already in-flight, then lowest host load,
    // then highest effective priority.
    let pick = eligible
        .into_iter()
        .min_by(|(sa, ca), (sb, cb)| {
            let surf_busy_a =
                usize::from(in_flight_surfaces.contains(&normalize_surface_identity(&ca.surface_key)));
            let surf_busy_b =
                usize::from(in_flight_surfaces.contains(&normalize_surface_identity(&cb.surface_key)));
            let load_a = in_flight_host_counts
                .get(&cell_host_lock_key(ca))
                .copied()
                .unwrap_or(0);
            let load_b = in_flight_host_counts
                .get(&cell_host_lock_key(cb))
                .copied()
                .unwrap_or(0);
            phase1_dispatch_tier(ca)
                .cmp(&phase1_dispatch_tier(cb))
                .then_with(|| surf_busy_a.cmp(&surf_busy_b))
                .then_with(|| load_a.cmp(&load_b))
                .then_with(|| sb.total_cmp(sa))
                .then_with(|| ca.surface_key.cmp(&cb.surface_key))
                .then_with(|| ca.dimension.cmp(&cb.dimension))
        })
        .map(|(_, cell)| cell);

    let Some(cell) = pick else {
        return Ok(None);
    };
    let host_key = cell_host_lock_key(&cell);
    let is_mutating = is_mutating_frontier_cell(&cell);
    let mut claimed = claim_cells(store, vec![cell], owner).await?;
    let Some(cell) = claimed.pop() else {
        return Ok(None);
    };
    Ok(Some(ClaimedPoolCell {
        phase,
        cell,
        host_key,
        is_mutating,
    }))
}

pub(super) async fn claim_cells(
    store: &dyn BlackboardStore,
    selected: Vec<FrontierCell>,
    owner: &AgentId,
) -> CoreResult<Vec<FrontierCell>> {
    let now = Utc::now();
    let mut popped = Vec::with_capacity(selected.len());
    for mut cell in selected {
        let ver = bump_ledger_version(store, owner).await?;
        if let FrontierCellState::ReopenCandidate { reason, .. } = &cell.state {
            cell.reopen_reason = Some(reason.clone());
        }
        cell.state = FrontierCellState::InProgress {
            claimed_by: Some(owner.as_str().to_owned()),
            claimed_at: now,
        };
        cell.ledger_version = ver;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, owner).await?;
        popped.push(cell);
    }
    Ok(popped)
}

/// Boosts upstream `AuthSession` / `InputExecution` / `LateralTrust` cells on `target_host`
/// (or globally when hostless) so privilege-acquisition paths jump ahead after a reachable surface
/// transitions into `WaitCondition::AwaitingHigherPrivilege`.
pub async fn boost_upstream_privilege_cells(
    store: &dyn BlackboardStore,
    target_host: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let norm_host = normalize_host_key(target_host);
    let cells = FrontierMatrix::load_all(store).await?;
    let now = Utc::now();
    let mut boosted = 0usize;
    for mut cell in cells {
        if cell.circuit_broken
            || cell.wait_condition.is_waiting()
            || cell.effective_trust() == FrontierTrust::IsolatedNoise
            || !cell.state.is_dispatchable()
        {
            continue;
        }
        let dim = cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
        if !dim.is_privilege_upstream() {
            continue;
        }
        let cell_host = extract_target_host(&cell.surface_key);
        let host_ok = norm_host.is_empty()
            || cell_host.is_none()
            || cell_host.as_deref().is_some_and(|h| hosts_match(h, &norm_host));
        if !host_ok {
            continue;
        }
        if cell.base_priority < UPSTREAM_AUTH_BOOST_MIN_PRIORITY {
            cell.base_priority = UPSTREAM_AUTH_BOOST_MIN_PRIORITY;
            cell.ledger_version = bump_ledger_version(store, author).await?;
            cell.updated_at = now;
            FrontierMatrix::write_cell(store, &cell, author).await?;
            boosted += 1;
        }
    }
    Ok(boosted)
}

/// Unlocks waiting cells whose prerequisite (`AwaitingHigherPrivilege` or `AwaitingReachability`)
/// is satisfied by a newly recorded [`EvidenceRecord`].
pub async fn unlock_waiting_cells_on_evidence(
    store: &dyn BlackboardStore,
    record: &EvidenceRecord,
    reopen_scope: ReopenScope,
    author: &AgentId,
) -> CoreResult<Vec<String>> {
    let is_cross = reopen_scope == ReopenScope::CrossSurface;
    if !is_cross
        && reopen_scope == ReopenScope::None
        && record.kind == EvidenceKind::VerifiedFact
    {
        return Ok(Vec::new());
    }
    let rec_host = record
        .target_host
        .as_deref()
        .or(record.target_surface.as_deref())
        .map(normalize_host_key)
        .filter(|s| !s.is_empty());

    let cells = FrontierMatrix::load_all(store).await?;
    let mut unlocked = Vec::new();
    let now = Utc::now();
    for mut cell in cells {
        let should_unlock = match &cell.wait_condition {
            WaitCondition::None => false,
            WaitCondition::AwaitingHigherPrivilege { target_host } => {
                is_cross
                    || target_host.trim().is_empty()
                    || rec_host
                        .as_deref()
                        .is_some_and(|h| hosts_match(h, target_host) || target_host.starts_with('/'))
            }
            WaitCondition::AwaitingReachability { target_host } => {
                is_cross
                    && (target_host.trim().is_empty()
                        || rec_host
                            .as_deref()
                            .is_some_and(|h| hosts_match(h, target_host))
                        || rec_host.is_none())
            }
            WaitCondition::AwaitingRebind { target_host } => {
                rec_host
                    .as_deref()
                    .is_some_and(|h| !target_host.trim().is_empty() && hosts_match(h, target_host))
            }
        };
        if !should_unlock {
            continue;
        }
        unlock_single_cell(store, &mut cell, &format!("unlocked_by:{}", record.key), now, author)
            .await?;
        unlocked.push(cell.cell_key);
    }
    Ok(unlocked)
}

/// Unlocks waiting cells when a live [`AssetLeaseRecord`] (tunnel/proxy or session credential)
/// is registered in `M14`.
pub async fn unlock_waiting_cells_on_lease(
    store: &dyn BlackboardStore,
    lease: &AssetLeaseRecord,
    author: &AgentId,
) -> CoreResult<Vec<String>> {
    if lease.status != AssetStatus::Active {
        return Ok(Vec::new());
    }
    let kind = lease
        .lease_kind
        .unwrap_or_else(|| AssetLeaseKind::from_kind_str(&lease.kind));
    if !kind.is_reachability_provider() && !kind.is_privilege_provider() {
        return Ok(Vec::new());
    }
    let lease_host = lease
        .target
        .as_deref()
        .map(normalize_host_key)
        .filter(|s| !s.is_empty());

    let cells = FrontierMatrix::load_all(store).await?;
    let mut unlocked = Vec::new();
    let now = Utc::now();
    for mut cell in cells {
        let matches = match &cell.wait_condition {
            WaitCondition::None => false,
            WaitCondition::AwaitingReachability { target_host } => {
                kind.is_reachability_provider()
                    && (lease_host.is_none()
                        || target_host.trim().is_empty()
                        || lease_host
                            .as_deref()
                            .is_some_and(|h| hosts_match(h, target_host)))
            }
            WaitCondition::AwaitingHigherPrivilege { target_host } => {
                kind.is_privilege_provider()
                    && (lease_host.is_none()
                        || target_host.trim().is_empty()
                        || target_host.starts_with('/')
                        || lease_host
                            .as_deref()
                            .is_some_and(|h| hosts_match(h, target_host)))
            }
            // Volatile rebind fences are lifted strictly by live endpoint verification/rebinding,
            // never by unrelated asset leases.
            WaitCondition::AwaitingRebind { .. } => false,
        };
        if !matches {
            continue;
        }
        unlock_single_cell(
            store,
            &mut cell,
            &format!("unlocked_by_lease:{}", lease.id),
            now,
            author,
        )
        .await?;
        unlocked.push(cell.cell_key);
    }
    Ok(unlocked)
}

async fn unlock_single_cell(
    store: &dyn BlackboardStore,
    cell: &mut FrontierCell,
    reason: &str,
    now: chrono::DateTime<Utc>,
    author: &AgentId,
) -> CoreResult<()> {
    let mut prior_scopes: BTreeSet<String> = cell
        .tried_scopes
        .iter()
        .map(|r| r.scope_key.clone())
        .collect();
    if let FrontierCellState::ScopedTried { scopes, .. } = &cell.state {
        prior_scopes.extend(scopes.iter().cloned());
    }
    cell.wait_condition = WaitCondition::None;
    if !matches!(
        cell.state,
        FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. }
    ) {
        cell.state = if prior_scopes.is_empty() {
            FrontierCellState::Uncovered
        } else {
            FrontierCellState::ReopenCandidate {
                reason: reason.to_owned(),
                prior_scopes,
            }
        };
    }
    cell.reopen_reason = Some(reason.to_owned());
    cell.zero_gain_streak = 0;
    cell.consecutive_scoped_strikes = 0;
    cell.circuit_broken = false;
    cell.circuit_break_reason = None;
    cell.ledger_version = bump_ledger_version(store, author).await?;
    cell.updated_at = now;
    FrontierMatrix::write_cell(store, cell, author).await
}

/// Attaches an `evidence_id` to any existing [`FrontierCell`] matching `target_surface` so
/// Tier-1 relevance recall can directly retrieve explicitly linked cell evidence.
pub async fn link_evidence_to_matching_cells(
    store: &dyn BlackboardStore,
    target_surface: &str,
    evidence_id: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let target_norm = normalize_surface_identity(target_surface);
    if target_norm.is_empty() || evidence_id.trim().is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let mut updated = 0usize;
    for mut cell in cells {
        if normalize_surface_identity(&cell.surface_key) == target_norm
            && cell.linked_evidence_ids.insert(evidence_id.to_owned())
        {
            cell.ledger_version = bump_ledger_version(store, author).await?;
            cell.updated_at = Utc::now();
            FrontierMatrix::write_cell(store, &cell, author).await?;
            updated += 1;
        }
    }
    Ok(updated)
}

impl FrontierMatrix {
    /// Upserts a cell using canonical 6-aspect convergence + intra-carrier sub-anchor coalescing,
    /// preserving lossless [`ShortToken`] `intent_tags` and `sub_anchors`, merging
    /// `linked_evidence_ids`, and rejecting structurally incompatible `(surface, aspect)` pairs.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_canonical_cell(
        store: &dyn BlackboardStore,
        surface_key: &str,
        raw_dimension: &str,
        base_priority: f64,
        trust: FrontierTrust,
        evidence_event_id: Option<&str>,
        meta: Option<serde_json::Value>,
        linked_evidence_ids: &[String],
        wait_condition: WaitCondition,
        author: &AgentId,
    ) -> CoreResult<Option<(FrontierCell, bool)>> {
        let (carrier_surface, sub_anchor) = split_carrier_and_sub_anchor(surface_key);
        let (canon_dim, intent_tag) = AnalysisAspect::from_raw(raw_dimension);
        if !is_compatible_surface_dimension(&carrier_surface, canon_dim) {
            return Ok(None);
        }
        let (mut cell, created) = Self::upsert_cell_with_trust(
            store,
            &carrier_surface,
            canon_dim.as_str(),
            base_priority,
            trust,
            evidence_event_id,
            meta,
            author,
        )
        .await?;
        let mut dirty = false;
        if let Some(tag) = intent_tag
            && cell.intent_tags.insert(tag)
        {
            dirty = true;
        }
        if let Some(anchor) = sub_anchor
            && cell.sub_anchors.insert(anchor)
        {
            dirty = true;
        }
        for ev_id in linked_evidence_ids {
            let trimmed = ev_id.trim();
            if !trimmed.is_empty() && cell.linked_evidence_ids.insert(trimmed.to_owned()) {
                dirty = true;
            }
        }
        if created && wait_condition.is_waiting() {
            cell.wait_condition = wait_condition;
            dirty = true;
        }
        if dirty {
            cell.ledger_version = bump_ledger_version(store, author).await?;
            cell.updated_at = Utc::now();
            Self::write_cell(store, &cell, author).await?;
        }
        Ok(Some((cell, created)))
    }

    /// Updates the lightweight prerequisite [`WaitCondition`] on an existing frontier cell.
    pub async fn set_cell_wait_condition(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        wait_condition: WaitCondition,
        author: &AgentId,
    ) -> CoreResult<Option<FrontierCell>> {
        let Some(mut cell) = Self::get_cell(store, surface_key, dimension).await? else {
            return Ok(None);
        };
        cell.wait_condition = wait_condition;
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = Utc::now();
        Self::write_cell(store, &cell, author).await?;
        Ok(Some(cell))
    }

    pub async fn reopen_on_verified_fact(
        store: &dyn BlackboardStore,
        fact_key: &str,
        target_hint: Option<&str>,
        is_cross_surface: bool,
        author: &AgentId,
    ) -> CoreResult<Vec<String>> {
        let cells = Self::load_all(store).await?;
        let target_norm = target_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        // Guard against global reopen storms: without an explicit target hint, `CrossSurface`
        // only unlocks waiting prerequisites (via `unlock_waiting_cells_on_evidence`) and
        // delegates selective cross-host dispatch to the Synthesizer instead of blindly flipping
        // every decayed `ScopedTried` cell across unrelated hosts back to `ReopenCandidate`.
        let Some(ref target_t) = target_norm else {
            return Ok(Vec::new());
        };
        let target_host = extract_target_host(target_t);
        let mut reopened = Vec::new();
        let now = Utc::now();

        for mut cell in cells {
            let FrontierCellState::ScopedTried {
                scopes, expandable, ..
            } = &cell.state
            else {
                continue;
            };
            if cell.circuit_broken && !*expandable {
                continue;
            }
            let s_low = cell.surface_key.to_ascii_lowercase();
            let p_low = cell.path_prefix.to_ascii_lowercase();
            let d_low = cell.dimension.to_ascii_lowercase();
            let matches_target = s_low.contains(target_t.as_str())
                || target_t.contains(&s_low)
                || (p_low != "/" && (p_low.contains(target_t.as_str()) || target_t.contains(&p_low)))
                || d_low == *target_t;
            let matches_same_host = is_cross_surface
                && target_host.as_deref().is_some_and(|th| {
                    extract_target_host(&cell.surface_key)
                        .as_deref()
                        .is_some_and(|ch| hosts_match(ch, th))
                });
            if !matches_target && !matches_same_host {
                continue;
            }
            let mut prior_scopes = scopes.clone();
            for rec in &cell.tried_scopes {
                prior_scopes.insert(rec.scope_key.clone());
            }
            let reason = format!("evidence:{fact_key}");
            cell.state = FrontierCellState::ReopenCandidate {
                reason: reason.clone(),
                prior_scopes,
            };
            cell.reopen_reason = Some(reason);
            cell.zero_gain_streak = 0;
            cell.consecutive_scoped_strikes = 0;
            cell.circuit_broken = false;
            cell.circuit_break_reason = None;
            cell.ledger_version = bump_ledger_version(store, author).await?;
            cell.updated_at = now;
            Self::write_cell(store, &cell, author).await?;
            reopened.push(cell.cell_key);
        }

        Ok(reopened)
    }
}

pub(super) async fn summarize_frontier_matrix(
    store: &dyn BlackboardStore,
) -> CoreResult<FrontierSummary> {
    let cells = FrontierMatrix::load_all(store).await?;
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
        if cell.wait_condition.is_waiting() {
            out.waiting_prerequisite += 1;
        }
        if is_expandable_scoped_cell(cell) && !cell.wait_condition.is_waiting() {
            out.expandable_scoped_tried += 1;
        }
        match &cell.state {
            FrontierCellState::Uncovered => {
                out.uncovered += 1;
                if cell.effective_trust() == FrontierTrust::Confirmed && !cell.circuit_broken {
                    out.confirmed_uncovered += 1;
                }
            }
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
