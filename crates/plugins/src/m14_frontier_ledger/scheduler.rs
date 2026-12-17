//! Continuous pool cell claiming, per-host mutating lock awareness, host fairness,
//! and prerequisite `WaitCondition` unlocking / upstream privilege boosting for `M14`.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::Utc;
use qioqio_core::{AgentId, BlackboardStore, CoreResult};

use super::alias_overlay::{is_surface_superseded_by_overlay, load_surface_alias_overlays};
use super::artifacts::load_artifacts;
use super::carrier::{
    ArtifactAliasIndex, CarrierKind, CellCarrierBinding, count_active_carriers_with_provenance,
    resolve_cell_carrier, same_carrier_surface, sole_known_remote_host_from,
    strip_local_locator_scheme,
};
pub use super::carrier::{DEFAULT_ORIGIN_HOST_KEY, is_relative_service_route};
use super::dimensions::{
    AnalysisAspect, WaitCondition, bump_ledger_version, current_ledger_version,
    extract_target_host, hosts_match, normalize_host_key, select_host_fair_top_k,
};
use super::governance::{
    AssetLeaseRecord, AssetStatus, load_active_assets, load_prefix_damping_map,
};
use super::lease_host::AssetLeaseKind;
use super::ledger::{EvidenceKind, EvidenceRecord, ReopenScope, load_active_evidence};
use super::matrix::{
    DEFAULT_MAX_ENV_ERROR_RETRIES, FrontierCell, FrontierCellState, FrontierMatrix,
    FrontierSummary, FrontierTrust,
};
use super::policy::{
    BoostReason, ClosureOrigin, ClosureProofKind, FrontierScoringContext, FrontierWavePhase,
    MAX_CELL_REOPENS, MAX_PREREQ_LEASE_BONUS, PREREQ_BOOST_TTL_VERSIONS, PriorityBoostLease,
    PriorityTier, fnv1a_64, is_expandable_scoped_cell, is_mutating_frontier_cell,
    normalize_surface_identity, phase1_dispatch_tier, rank_frontier_queue_with_context,
    upsert_boost_lease,
};
use super::reachability::{compute_reachability_bottleneck_hosts, load_access_edges};
use super::service_registry::{load_service_identities, resolve_service_entity_key};

/// Host lock key assigned to hostless local cohesive carriers (e.g., local files/artifacts).
pub const LOCAL_CARRIER_HOST_KEY: &str = "__local__";
/// Hard concurrency cap for a single local cohesive carrier so multiple aspects of the same
/// local file/artifact never spawn duplicate zero-history cold workers in parallel.
pub const MAX_CONCURRENT_SLOTS_PER_LOCAL_CARRIER: usize = 1;

/// Result of claiming the next eligible cell for a continuous `JoinSet` worker slot.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaimedPoolCell {
    pub phase: FrontierWavePhase,
    pub cell: FrontierCell,
    /// Sibling ready cells on the same local cohesive carrier atomically claimed and bundled
    /// into this single continuous `Focus` slot.
    pub bundled_cells: Vec<FrontierCell>,
    pub host_key: String,
    /// Provenance-aware carrier key used for queue competition & concurrency accounting.
    pub carrier_key: String,
    /// Canonical normalized carrier surface identity.
    pub canonical_surface: String,
    pub is_mutating: bool,
}

impl ClaimedPoolCell {
    /// Returns all canonical [`AnalysisAspect`]s covered by this claimed slot (primary + bundled).
    pub fn bundled_aspects(&self) -> BTreeSet<AnalysisAspect> {
        let mut aspects = BTreeSet::new();
        for c in std::iter::once(&self.cell).chain(self.bundled_cells.iter()) {
            let aspect = c
                .canonical_dimension
                .unwrap_or_else(|| AnalysisAspect::from_raw(&c.dimension).0);
            aspects.insert(aspect);
        }
        aspects
    }

    pub fn is_bundled(&self) -> bool {
        !self.bundled_cells.is_empty()
    }
}

/// Returns `true` when `cell` represents a hostless local cohesive file/artifact carrier
/// (e.g. `artifacts/module.bin`, `src/lib.rs`, `/path/to/file.ext`, `file://...`) rather than
/// a network host, URI endpoint, or method/root-relative service route (`GET /svc?q`, `/login`).
pub fn is_local_cohesive_carrier(cell: &FrontierCell) -> bool {
    let raw = cell.surface_key.trim();
    if raw.is_empty() {
        return false;
    }
    let (_, had_local_scheme) = strip_local_locator_scheme(raw);
    if had_local_scheme {
        return true;
    }
    extract_target_host(raw).is_none() && !is_relative_service_route(raw)
}

/// Returns the normalized host lock key for a frontier cell:
/// - explicit remote origins use their normalized host (`host[:port]`);
/// - hostless relative service routes share `DEFAULT_ORIGIN_HOST_KEY` so they never collide with
///   local file/artifact carriers;
/// - local cohesive file/artifact carriers use per-carrier `local:<norm_surface>` keys so
///   distinct local artifacts never block or starve each other.
pub fn cell_host_lock_key(cell: &FrontierCell) -> String {
    if let Some(host) = extract_target_host(&cell.surface_key) {
        return host;
    }
    if is_relative_service_route(&cell.surface_key) {
        return DEFAULT_ORIGIN_HOST_KEY.to_owned();
    }
    format!("local:{}", normalize_surface_identity(&cell.surface_key))
}

/// Returns the independent carrier identifier for queue-competition accounting:
/// remote origins group by normalized host, hostless relative routes share one default origin,
/// and hostless local cohesive artifacts group by normalized surface identity (or provenance host).
pub fn cell_carrier_key(cell: &FrontierCell) -> String {
    resolve_cell_carrier(cell, &ArtifactAliasIndex::default(), None).carrier_key
}

/// Pure cell-slice calculation of active competing carrier cardinality for `phase`.
pub fn count_active_carriers_for_phase(cells: &[FrontierCell], phase: FrontierWavePhase) -> usize {
    count_active_carriers_with_provenance(cells, &[], phase)
}

/// Counts distinct active/competing independent carriers currently present in `M14` for `phase`,
/// folding provenance-linked artifacts (via `ArtifactRecord` or cell metadata) into their origin.
pub async fn count_active_carriers(
    store: &dyn BlackboardStore,
    phase: FrontierWavePhase,
) -> CoreResult<usize> {
    let cells = FrontierMatrix::load_all(store).await?;
    let overlays = load_surface_alias_overlays(store).await.unwrap_or_default();
    let cells: Vec<FrontierCell> = if overlays.is_empty() {
        cells
    } else {
        cells
            .into_iter()
            .filter(|c| !is_surface_superseded_by_overlay(&c.surface_key, &overlays))
            .collect()
    };
    let artifacts = load_artifacts(store).await?;
    Ok(count_active_carriers_with_provenance(&cells, &artifacts, phase))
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
    let empty_carriers = HashMap::new();
    claim_next_pool_cell_with_carriers(
        store,
        owner,
        freeze_inferred,
        locked_mutating_hosts,
        in_flight_host_counts,
        &empty_carriers,
        in_flight_surfaces,
        block_phase2,
    )
    .await
}

/// Counts distinct canonical [`AnalysisAspect`]s across ready non-mutating cells (unioned with
/// `in_flight_dimensions`) for single-carrier orthogonal dual-slot eligibility.
pub async fn count_ready_distinct_non_mutating_aspects(
    store: &dyn BlackboardStore,
    freeze_inferred: bool,
    block_phase2: bool,
    in_flight_dimensions: &HashSet<String>,
) -> CoreResult<usize> {
    let cells = FrontierMatrix::load_all(store).await?;
    let overlays = load_surface_alias_overlays(store).await.unwrap_or_default();
    let cells: Vec<FrontierCell> = if overlays.is_empty() {
        cells
    } else {
        cells
            .into_iter()
            .filter(|c| !is_surface_superseded_by_overlay(&c.surface_key, &overlays))
            .collect()
    };
    let prefix_map = load_prefix_damping_map(store).await?;
    let evidence = load_active_evidence(store).await.unwrap_or_default();
    let assets = load_active_assets(store).await.unwrap_or_default();
    let cur_ver = current_ledger_version(store).await.unwrap_or(0);
    let scoring_ctx =
        FrontierScoringContext::build(&cells, &evidence, &assets, &prefix_map, cur_ver);
    let (phase, ranked) = rank_frontier_queue_with_context(cells, &scoring_ctx, freeze_inferred);
    if ranked.is_empty() || (block_phase2 && phase == FrontierWavePhase::DeepeningRecall) {
        return Ok(in_flight_dimensions.len());
    }
    let mut aspects: HashSet<String> = in_flight_dimensions.clone();
    for (_, cell) in ranked {
        if is_mutating_frontier_cell(&cell) {
            continue;
        }
        let canon = cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
        aspects.insert(canon.as_str().to_owned());
    }
    Ok(aspects.len())
}

/// Provenance- and carrier-aware variant of [`claim_next_pool_cell`] enforcing per-carrier load
/// balancing and canonical-surface local bundling across alias forms.
#[allow(clippy::too_many_arguments)]
pub async fn claim_next_pool_cell_with_carriers(
    store: &dyn BlackboardStore,
    owner: &AgentId,
    freeze_inferred: bool,
    locked_mutating_hosts: &HashSet<String>,
    in_flight_host_counts: &HashMap<String, usize>,
    in_flight_carrier_counts: &HashMap<String, usize>,
    in_flight_surfaces: &HashSet<String>,
    block_phase2: bool,
) -> CoreResult<Option<ClaimedPoolCell>> {
    let empty_dims = HashSet::new();
    claim_next_pool_cell_with_dimensions(
        store,
        owner,
        freeze_inferred,
        locked_mutating_hosts,
        in_flight_host_counts,
        in_flight_carrier_counts,
        in_flight_surfaces,
        &empty_dims,
        false,
        block_phase2,
    )
    .await
}

/// Dimension-aware variant of [`claim_next_pool_cell_with_carriers`] supporting orthogonal
/// single-carrier dual-slot scheduling where concurrent slots target strictly distinct canonical
/// [`AnalysisAspect`]s without duplicating work.
#[allow(clippy::too_many_arguments)]
pub async fn claim_next_pool_cell_with_dimensions(
    store: &dyn BlackboardStore,
    owner: &AgentId,
    freeze_inferred: bool,
    locked_mutating_hosts: &HashSet<String>,
    in_flight_host_counts: &HashMap<String, usize>,
    in_flight_carrier_counts: &HashMap<String, usize>,
    in_flight_surfaces: &HashSet<String>,
    in_flight_dimensions: &HashSet<String>,
    orthogonal_dual_slot: bool,
    block_phase2: bool,
) -> CoreResult<Option<ClaimedPoolCell>> {
    let cells = FrontierMatrix::load_all(store).await?;
    let overlays = load_surface_alias_overlays(store).await.unwrap_or_default();
    let cells: Vec<FrontierCell> = if overlays.is_empty() {
        cells
    } else {
        cells
            .into_iter()
            .filter(|c| !is_surface_superseded_by_overlay(&c.surface_key, &overlays))
            .collect()
    };
    let artifacts = load_artifacts(store).await?;
    let aliases = ArtifactAliasIndex::from_records(&artifacts);
    let sole_host = sole_known_remote_host_from(&cells, &artifacts);
    let prefix_map = load_prefix_damping_map(store).await?;
    let evidence = load_active_evidence(store).await.unwrap_or_default();
    let assets = load_active_assets(store).await.unwrap_or_default();
    let cur_ver = current_ledger_version(store).await.unwrap_or(0);
    let scoring_ctx =
        FrontierScoringContext::build(&cells, &evidence, &assets, &prefix_map, cur_ver);
    let _ = FrontierMatrix::write_queue_priority_snapshot(store, &cells, &scoring_ctx).await;

    let mut in_flight_prefix_counts: HashMap<(String, String), usize> = HashMap::new();
    for cell in &cells {
        if matches!(cell.state, FrontierCellState::InProgress { .. }) {
            let b = resolve_cell_carrier(cell, &aliases, sole_host.as_deref());
            *in_flight_prefix_counts
                .entry((b.host_lock_key, cell.path_prefix.clone()))
                .or_insert(0) += 1;
        }
    }

    let (phase, ranked) = rank_frontier_queue_with_context(cells, &scoring_ctx, freeze_inferred);
    if ranked.is_empty() {
        return Ok(None);
    }
    if block_phase2 && phase == FrontierWavePhase::DeepeningRecall {
        return Ok(None);
    }

    let eligible: Vec<(f64, FrontierCell, CellCarrierBinding)> = ranked
        .into_iter()
        .filter_map(|(score, cell)| {
            let binding = resolve_cell_carrier(&cell, &aliases, sole_host.as_deref());
            let is_mut = is_mutating_frontier_cell(&cell);
            if is_mut && locked_mutating_hosts.contains(&binding.host_lock_key) {
                return None;
            }
            if orthogonal_dual_slot {
                if is_mut && !in_flight_dimensions.is_empty() {
                    return None;
                }
                let canon_dim = cell
                    .canonical_dimension
                    .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
                if in_flight_dimensions.contains(canon_dim.as_str()) {
                    return None;
                }
            } else if binding.kind == CarrierKind::LocalArtifact
                && MAX_CONCURRENT_SLOTS_PER_LOCAL_CARRIER <= 1
                && in_flight_surfaces.contains(&binding.canonical_surface)
            {
                return None;
            }
            Some((score, cell, binding))
        })
        .collect();

    if eligible.is_empty() {
        return Ok(None);
    }

    let pick_idx = eligible
        .iter()
        .enumerate()
        .min_by(|(_, (sa, ca, ba)), (_, (sb, cb, bb))| {
            let tier_a = ca
                .last_priority_breakdown
                .as_ref()
                .map(|b| b.dispatch_tier)
                .unwrap_or_else(|| phase1_dispatch_tier(ca).as_u8());
            let tier_b = cb
                .last_priority_breakdown
                .as_ref()
                .map(|b| b.dispatch_tier)
                .unwrap_or_else(|| phase1_dispatch_tier(cb).as_u8());
            let surf_busy_a = usize::from(in_flight_surfaces.contains(&ba.canonical_surface));
            let surf_busy_b = usize::from(in_flight_surfaces.contains(&bb.canonical_surface));
            let carrier_load_a = in_flight_carrier_counts
                .get(&ba.carrier_key)
                .copied()
                .unwrap_or(0);
            let carrier_load_b = in_flight_carrier_counts
                .get(&bb.carrier_key)
                .copied()
                .unwrap_or(0);
            let load_a = in_flight_host_counts
                .get(&ba.host_lock_key)
                .copied()
                .unwrap_or(0);
            let load_b = in_flight_host_counts
                .get(&bb.host_lock_key)
                .copied()
                .unwrap_or(0);
            let pref_load_a = in_flight_prefix_counts
                .get(&(ba.host_lock_key.clone(), ca.path_prefix.clone()))
                .copied()
                .unwrap_or(0);
            let pref_load_b = in_flight_prefix_counts
                .get(&(bb.host_lock_key.clone(), cb.path_prefix.clone()))
                .copied()
                .unwrap_or(0);
            tier_a
                .cmp(&tier_b)
                .then_with(|| surf_busy_a.cmp(&surf_busy_b))
                .then_with(|| carrier_load_a.cmp(&carrier_load_b))
                .then_with(|| load_a.cmp(&load_b))
                .then_with(|| pref_load_a.cmp(&pref_load_b))
                .then_with(|| sb.total_cmp(sa))
                .then_with(|| fnv1a_64(&ca.cell_key).cmp(&fnv1a_64(&cb.cell_key)))
        })
        .map(|(idx, _)| idx);

    let Some(pick_idx) = pick_idx else {
        return Ok(None);
    };
    let mut eligible_items: Vec<(FrontierCell, CellCarrierBinding)> =
        eligible.into_iter().map(|(_, c, b)| (c, b)).collect();
    let (pick, pick_binding) = eligible_items.swap_remove(pick_idx);

    // Bundle sibling ready aspects of the same local cohesive carrier into one continuous
    // Focus slot so zero-history cold workers never duplicate full evidence ingestion.
    // Skip bundling during orthogonal dual-slot scheduling so the 2nd slot can claim a distinct aspect.
    let mut to_claim = vec![pick];
    if pick_binding.kind == CarrierKind::LocalArtifact && !orthogonal_dual_slot {
        let pick_key = to_claim[0].cell_key.clone();
        let mut siblings: Vec<FrontierCell> = eligible_items
            .into_iter()
            .filter_map(|(c, b)| {
                (c.cell_key != pick_key && b.canonical_surface == pick_binding.canonical_surface)
                    .then_some(c)
            })
            .collect();
        siblings.sort_by(|a, b| {
            a.dimension
                .cmp(&b.dimension)
                .then_with(|| a.cell_key.cmp(&b.cell_key))
        });
        to_claim.extend(siblings);
    }

    let is_mutating = to_claim.iter().any(is_mutating_frontier_cell);
    let mut claimed = claim_cells(store, to_claim, owner).await?;
    if claimed.is_empty() {
        return Ok(None);
    }
    let cell = claimed.remove(0);
    Ok(Some(ClaimedPoolCell {
        phase,
        cell,
        bundled_cells: claimed,
        host_key: pick_binding.host_lock_key,
        carrier_key: pick_binding.carrier_key,
        canonical_surface: pick_binding.canonical_surface,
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

/// Grants revocable [`PriorityBoostLease`] (`BoostReason::UnblockPrivilege`) leases with
/// differentiated aspect bonuses (`StateAndIdentity=0.25`, `DependencyAndPivot=0.15`,
/// `DataflowAndInput=0.08`) to upstream candidates on `target_host`, excluding any surface stem
/// that is itself privilege-blocked (`AwaitingHigherPrivilege`).
pub async fn boost_upstream_privilege_cells_for_waiter(
    store: &dyn BlackboardStore,
    target_host: &str,
    waiter_cell_key: Option<&str>,
    author: &AgentId,
) -> CoreResult<usize> {
    let norm_host = normalize_host_key(target_host);
    let cells = FrontierMatrix::load_all(store).await?;
    let privilege_blocked_surfaces: HashSet<String> = cells
        .iter()
        .filter(|c| matches!(c.wait_condition, WaitCondition::AwaitingHigherPrivilege { .. }))
        .map(|c| normalize_surface_identity(&c.surface_key))
        .collect();
    let now = Utc::now();
    let mut boosted = 0usize;
    for mut cell in cells {
        if cell.circuit_broken
            || cell.wait_condition.is_waiting()
            || cell.effective_trust() == FrontierTrust::IsolatedNoise
            || cell.priority_tier == Some(PriorityTier::Deferred)
            || !cell.state.is_dispatchable()
        {
            continue;
        }
        // Consumer exclusion: never grant privilege-unblock leases to sibling aspects of a
        // surface stem that is itself gated behind higher privilege.
        if privilege_blocked_surfaces.contains(&normalize_surface_identity(&cell.surface_key)) {
            continue;
        }
        let dim = cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
        let bonus = match dim {
            AnalysisAspect::StateAndIdentity => 0.25,
            AnalysisAspect::DependencyAndPivot => 0.15,
            AnalysisAspect::DataflowAndInput => 0.08,
            _ => continue,
        };
        let cell_host = extract_target_host(&cell.surface_key);
        let host_ok = norm_host.is_empty()
            || cell_host.is_none()
            || cell_host.as_deref().is_some_and(|h| hosts_match(h, &norm_host));
        if !host_ok {
            continue;
        }
        let ver = bump_ledger_version(store, author).await?;
        upsert_boost_lease(
            &mut cell.active_boosts,
            PriorityBoostLease {
                reason: BoostReason::UnblockPrivilege,
                granted_for_key: waiter_cell_key.map(str::to_owned),
                target_host: (!norm_host.is_empty()).then(|| norm_host.clone()),
                bonus,
                granted_at_version: ver,
                ttl_versions: PREREQ_BOOST_TTL_VERSIONS,
            },
        );
        cell.ledger_version = ver;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        boosted += 1;
    }
    Ok(boosted)
}

/// Backward-compatible wrapper around [`boost_upstream_privilege_cells_for_waiter`].
pub async fn boost_upstream_privilege_cells(
    store: &dyn BlackboardStore,
    target_host: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    boost_upstream_privilege_cells_for_waiter(store, target_host, None, author).await
}

/// Grants revocable [`PriorityBoostLease`] (`BoostReason::UnblockReachability`, bounded by
/// [`MAX_PREREQ_LEASE_BONUS`]) to dispatchable upstream slices on `upstream_host` when downstream
/// cells targeting `downstream_host` are blocked on reachability or constrained channels.
///
/// The lease stores `target_host = Some(downstream_host)` so [`reclaim_boost_leases_for_unlocked`]
/// automatically reclaims it once reachability to `downstream_host` is established.
pub async fn boost_upstream_reachability_cells_for_waiter(
    store: &dyn BlackboardStore,
    upstream_host: &str,
    downstream_host: &str,
    waiter_cell_key: Option<&str>,
    author: &AgentId,
) -> CoreResult<usize> {
    let norm_up = normalize_host_key(upstream_host);
    let norm_down = normalize_host_key(downstream_host);
    if norm_up.is_empty() || norm_down.is_empty() || hosts_match(&norm_up, &norm_down) {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let now = Utc::now();
    let mut boosted = 0usize;
    for mut cell in cells {
        if cell.circuit_broken
            || cell.wait_condition.is_waiting()
            || cell.effective_trust() == FrontierTrust::IsolatedNoise
            || cell.priority_tier == Some(PriorityTier::Deferred)
            || !cell.state.is_dispatchable()
        {
            continue;
        }
        // Only grant reachability-bottleneck boosts to fresh/reopenable upstream slices; never
        // fight aspect-exhaustion on already-tried cells.
        if !matches!(
            cell.state,
            FrontierCellState::Uncovered | FrontierCellState::ReopenCandidate { .. }
        ) {
            continue;
        }
        let Some(cell_host) = extract_target_host(&cell.surface_key) else {
            continue;
        };
        if !hosts_match(&cell_host, &norm_up) {
            continue;
        }
        let dim = cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
        let bonus = match dim {
            AnalysisAspect::DependencyAndPivot => MAX_PREREQ_LEASE_BONUS.min(0.25),
            AnalysisAspect::StateAndIdentity => MAX_PREREQ_LEASE_BONUS.min(0.18),
            AnalysisAspect::DataflowAndInput => MAX_PREREQ_LEASE_BONUS.min(0.10),
            _ => continue,
        };
        let already_active = cell.active_boosts.iter().any(|b| {
            b.reason == BoostReason::UnblockReachability
                && b.target_host
                    .as_deref()
                    .is_some_and(|h| hosts_match(h, &norm_down))
                && b.bonus >= bonus - f64::EPSILON
        });
        if already_active {
            continue;
        }
        let ver = bump_ledger_version(store, author).await?;
        upsert_boost_lease(
            &mut cell.active_boosts,
            PriorityBoostLease {
                reason: BoostReason::UnblockReachability,
                granted_for_key: waiter_cell_key.map(str::to_owned),
                target_host: Some(norm_down.clone()),
                bonus,
                granted_at_version: ver,
                ttl_versions: PREREQ_BOOST_TTL_VERSIONS,
            },
        );
        cell.ledger_version = ver;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        boosted += 1;
    }
    Ok(boosted)
}

/// Evaluates the current reachability graph and grants bounded [`BoostReason::UnblockReachability`]
/// leases to upstream bottleneck entities whose downstream targets are blocked or constrained.
pub async fn refresh_reachability_bottleneck_boosts(
    store: &dyn BlackboardStore,
    author: &AgentId,
) -> CoreResult<usize> {
    let edges = load_access_edges(store).await.unwrap_or_default();
    if edges.is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let live_assets = load_active_assets(store).await.unwrap_or_default();
    let services = load_service_identities(store).await.unwrap_or_default();
    let bottlenecks = compute_reachability_bottleneck_hosts(&cells, &edges, &live_assets, &services);
    let mut total = 0usize;
    for (upstream, downstream, waiter_key) in bottlenecks {
        total += boost_upstream_reachability_cells_for_waiter(
            store,
            &upstream,
            &downstream,
            waiter_key.as_deref(),
            author,
        )
        .await?;
    }
    Ok(total)
}

/// Reclaims temporary [`PriorityBoostLease`] entries whose waiting owner or prerequisite scope
/// has just been satisfied so no stale prerequisite inflation remains in the ledger.
async fn reclaim_boost_leases_for_unlocked(
    store: &dyn BlackboardStore,
    unlocked_waiters: &[(String, BoostReason, Option<String>)],
    author: &AgentId,
) -> CoreResult<usize> {
    if unlocked_waiters.is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let unlocked_keys: HashSet<&str> = unlocked_waiters
        .iter()
        .map(|(k, _, _)| k.as_str())
        .collect();
    let remaining_waiting_priv_hosts: HashSet<String> = cells
        .iter()
        .filter_map(|c| match &c.wait_condition {
            WaitCondition::AwaitingHigherPrivilege { target_host } => {
                Some(normalize_host_key(target_host))
            }
            _ => None,
        })
        .collect();
    let remaining_waiting_reach_hosts: HashSet<String> = cells
        .iter()
        .filter_map(|c| match &c.wait_condition {
            WaitCondition::AwaitingReachability { target_host } => {
                Some(normalize_host_key(target_host))
            }
            _ => None,
        })
        .collect();

    let now = Utc::now();
    let mut reclaimed = 0usize;
    for mut cell in cells {
        if cell.active_boosts.is_empty() {
            continue;
        }
        let before = cell.active_boosts.len();
        cell.active_boosts.retain(|lease| {
            if let Some(ref fk) = lease.granted_for_key
                && unlocked_keys.contains(fk.as_str())
            {
                return false;
            }
            let matching_unlocked_reason = unlocked_waiters.iter().any(|(_, reason, host)| {
                if *reason != lease.reason {
                    return false;
                }
                match (lease.target_host.as_deref(), host.as_deref()) {
                    (Some(lh), Some(uh)) if !lh.is_empty() && !uh.is_empty() => {
                        hosts_match(lh, uh)
                    }
                    _ => true,
                }
            });
            if !matching_unlocked_reason {
                return true;
            }
            match lease.reason {
                BoostReason::UnblockPrivilege => {
                    if remaining_waiting_priv_hosts.is_empty() {
                        return false;
                    }
                    if let Some(ref lh) = lease.target_host
                        && !lh.is_empty()
                    {
                        return remaining_waiting_priv_hosts
                            .iter()
                            .any(|rh| rh.is_empty() || rh.starts_with('/') || hosts_match(rh, lh));
                    }
                    true
                }
                BoostReason::UnblockReachability => {
                    if remaining_waiting_reach_hosts.is_empty() {
                        return false;
                    }
                    if let Some(ref lh) = lease.target_host
                        && !lh.is_empty()
                    {
                        return remaining_waiting_reach_hosts
                            .iter()
                            .any(|rh| rh.is_empty() || rh.starts_with('/') || hosts_match(rh, lh));
                    }
                    true
                }
                BoostReason::OrthogonalAspectPivot => lease
                    .granted_for_key
                    .as_deref()
                    .is_none_or(|k| !unlocked_keys.contains(k)),
                BoostReason::DeepReplanPivot => true,
            }
        });
        if cell.active_boosts.len() < before {
            cell.ledger_version = bump_ledger_version(store, author).await?;
            cell.updated_at = now;
            FrontierMatrix::write_cell(store, &cell, author).await?;
            reclaimed += before - cell.active_boosts.len();
        }
    }
    Ok(reclaimed)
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
    let mut unlocked_waiters: Vec<(String, BoostReason, Option<String>)> = Vec::new();
    let now = Utc::now();
    for mut cell in cells {
        if cell.is_sealed_deliverable() {
            continue;
        }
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
            WaitCondition::AwaitingOrthogonalAspect { .. } => {
                reopen_scope != ReopenScope::None
                    && (is_cross
                        || record.target_surface.as_deref().is_some_and(|t| {
                            normalize_surface_identity(t)
                                == normalize_surface_identity(&cell.surface_key)
                        })
                        || rec_host.as_deref().is_some_and(|h| {
                            extract_target_host(&cell.surface_key)
                                .as_deref()
                                .is_some_and(|ch| hosts_match(ch, h))
                        }))
            }
        };
        if !should_unlock {
            continue;
        }
        match &cell.wait_condition {
            WaitCondition::AwaitingHigherPrivilege { target_host } => {
                unlocked_waiters.push((
                    cell.cell_key.clone(),
                    BoostReason::UnblockPrivilege,
                    (!target_host.trim().is_empty()).then(|| normalize_host_key(target_host)),
                ));
            }
            WaitCondition::AwaitingReachability { target_host } => {
                unlocked_waiters.push((
                    cell.cell_key.clone(),
                    BoostReason::UnblockReachability,
                    (!target_host.trim().is_empty()).then(|| normalize_host_key(target_host)),
                ));
            }
            WaitCondition::AwaitingOrthogonalAspect { .. } => {
                unlocked_waiters.push((
                    cell.cell_key.clone(),
                    BoostReason::OrthogonalAspectPivot,
                    extract_target_host(&cell.surface_key),
                ));
            }
            WaitCondition::None | WaitCondition::AwaitingRebind { .. } => {}
        }
        unlock_single_cell(store, &mut cell, &format!("unlocked_by:{}", record.key), now, author)
            .await?;
        unlocked.push(cell.cell_key);
    }
    if !unlocked_waiters.is_empty() {
        let _ = reclaim_boost_leases_for_unlocked(store, &unlocked_waiters, author).await;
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
    let services = load_service_identities(store).await.unwrap_or_default();
    let lease_host = lease
        .target
        .as_deref()
        .map(|t| resolve_service_entity_key(&services, t))
        .filter(|s| !s.is_empty());

    let cells = FrontierMatrix::load_all(store).await?;
    let mut unlocked = Vec::new();
    let mut unlocked_waiters: Vec<(String, BoostReason, Option<String>)> = Vec::new();
    let now = Utc::now();
    for mut cell in cells {
        let matches = match &cell.wait_condition {
            WaitCondition::None => false,
            WaitCondition::AwaitingReachability { target_host } => {
                let resolved_wait_host = resolve_service_entity_key(&services, target_host);
                kind.is_reachability_provider()
                    && (lease_host.is_none()
                        || target_host.trim().is_empty()
                        || lease_host
                            .as_deref()
                            .is_some_and(|h| hosts_match(h, target_host) || hosts_match(h, &resolved_wait_host)))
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
            // Volatile rebind fences & aspect-exhaustion waits are lifted strictly by live
            // verification / orthogonal evidence, never by unrelated asset leases.
            WaitCondition::AwaitingRebind { .. }
            | WaitCondition::AwaitingOrthogonalAspect { .. } => false,
        };
        if !matches {
            continue;
        }
        match &cell.wait_condition {
            WaitCondition::AwaitingHigherPrivilege { target_host } => {
                unlocked_waiters.push((
                    cell.cell_key.clone(),
                    BoostReason::UnblockPrivilege,
                    (!target_host.trim().is_empty()).then(|| normalize_host_key(target_host)),
                ));
            }
            WaitCondition::AwaitingReachability { target_host } => {
                unlocked_waiters.push((
                    cell.cell_key.clone(),
                    BoostReason::UnblockReachability,
                    (!target_host.trim().is_empty()).then(|| normalize_host_key(target_host)),
                ));
            }
            _ => {}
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
    if !unlocked_waiters.is_empty() {
        let _ = reclaim_boost_leases_for_unlocked(store, &unlocked_waiters, author).await;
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
    let ver = bump_ledger_version(store, author).await?;
    cell.reopened_at_version = ver;
    cell.ledger_version = ver;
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
    if target_surface.trim().is_empty() || evidence_id.trim().is_empty() {
        return Ok(0);
    }
    let aliases = ArtifactAliasIndex::load(store).await?;
    let cells = FrontierMatrix::load_all(store).await?;
    let mut updated = 0usize;
    for mut cell in cells {
        if same_carrier_surface(&cell.surface_key, target_surface, &aliases)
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
    /// Upserts a cell using canonical 6-aspect convergence + unified carrier-root resolution
    /// (scheme stripping, lexical path normalization, artifact alias resolution, and sub-anchor
    /// coalescing), preserving lossless [`ShortToken`] `intent_tags` and `sub_anchors`, reopening
    /// decayed `ScopedTried` cells on newly discovered sub-anchors, and rejecting structurally
    /// incompatible `(surface, aspect)` pairs.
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
        Self::upsert_canonical_cell_with_tier(
            store,
            surface_key,
            raw_dimension,
            base_priority,
            None,
            trust,
            evidence_event_id,
            meta,
            linked_evidence_ids,
            wait_condition,
            author,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_canonical_cell_with_tier(
        store: &dyn BlackboardStore,
        surface_key: &str,
        raw_dimension: &str,
        base_priority: f64,
        priority_tier: Option<PriorityTier>,
        trust: FrontierTrust,
        evidence_event_id: Option<&str>,
        mut meta: Option<serde_json::Value>,
        linked_evidence_ids: &[String],
        wait_condition: WaitCondition,
        author: &AgentId,
    ) -> CoreResult<Option<(FrontierCell, bool)>> {
        let aliases = if extract_target_host(surface_key).is_none()
            && !is_relative_service_route(surface_key)
        {
            ArtifactAliasIndex::load(store).await?
        } else {
            ArtifactAliasIndex::default()
        };
        let mode = super::dimensions::load_surface_canonicalization_mode(store).await;
        let root = super::carrier::resolve_carrier_root_with_mode(surface_key, &aliases, mode);
        let carrier_surface = root.canonical_surface;
        let sub_anchor = root.sub_anchor;
        if let Some(ref host) = root.matched_artifact_host {
            let needs_host = meta
                .as_ref()
                .and_then(|v| v.as_object())
                .is_none_or(|m| !m.contains_key("target_host") && !m.contains_key("origin_host"));
            if needs_host {
                let obj = meta
                    .get_or_insert_with(|| serde_json::json!({}))
                    .as_object_mut();
                if let Some(map) = obj {
                    map.insert("origin_host".to_owned(), serde_json::json!(host));
                }
            }
        }
        let (canon_dim, intent_tag) = AnalysisAspect::from_raw(raw_dimension);
        if !super::dimensions::is_compatible_surface_dimension_with_mode(
            &carrier_surface,
            canon_dim,
            mode,
        ) {
            return Ok(None);
        }
        let (mut cell, created) = Self::upsert_cell_with_tier(
            store,
            &carrier_surface,
            canon_dim.as_str(),
            base_priority,
            priority_tier,
            trust,
            evidence_event_id,
            meta,
            author,
        )
        .await?;
        let mut dirty = false;
        let mut reopened_now = false;
        if let Some(tag) = intent_tag
            && cell.intent_tags.insert(tag)
        {
            dirty = true;
        }
        if let Some(anchor) = sub_anchor {
            let anchor_str = anchor.as_str().to_owned();
            if cell.sub_anchors.insert(anchor) {
                dirty = true;
                if cell.effective_trust() != FrontierTrust::IsolatedNoise
                    && let FrontierCellState::ScopedTried { scopes, .. } = &cell.state
                {
                    let mut prior_scopes = scopes.clone();
                    for rec in &cell.tried_scopes {
                        prior_scopes.insert(rec.scope_key.clone());
                    }
                    let reason = format!("new_sub_anchor:{anchor_str}");
                    cell.state = FrontierCellState::ReopenCandidate {
                        reason: reason.clone(),
                        prior_scopes,
                    };
                    cell.reopen_reason = Some(reason);
                    cell.zero_gain_streak = 0;
                    cell.consecutive_scoped_strikes = 0;
                    cell.circuit_broken = false;
                    cell.circuit_break_reason = None;
                    reopened_now = true;
                }
            }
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
            let ver = bump_ledger_version(store, author).await?;
            if created {
                cell.created_at_version = ver;
            }
            if reopened_now {
                cell.reopened_at_version = ver;
            }
            cell.ledger_version = ver;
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
            if cell.is_sealed_deliverable() || cell.reopen_count >= MAX_CELL_REOPENS {
                continue;
            }
            let prior_from_state: Option<BTreeSet<String>> = match &cell.state {
                FrontierCellState::ScopedTried {
                    scopes, expandable, ..
                } => {
                    if cell.circuit_broken && !*expandable {
                        None
                    } else {
                        Some(scopes.clone())
                    }
                }
                FrontierCellState::HardClosed { .. }
                    if is_cross_surface
                        && cell.closure_origin != ClosureOrigin::MergeAlias
                        && cell.closure_proof != ClosureProofKind::StructuralAbsence =>
                {
                    Some(BTreeSet::new())
                }
                _ => None,
            };
            let Some(mut prior_scopes) = prior_from_state else {
                continue;
            };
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
            for rec in &cell.tried_scopes {
                prior_scopes.insert(rec.scope_key.clone());
            }
            let reason = format!("evidence:{fact_key}");
            cell.state = FrontierCellState::ReopenCandidate {
                reason: reason.clone(),
                prior_scopes,
            };
            cell.reopen_reason = Some(reason);
            cell.reopen_count = cell.reopen_count.saturating_add(1);
            cell.zero_gain_streak = 0;
            cell.consecutive_scoped_strikes = 0;
            cell.circuit_broken = false;
            cell.circuit_break_reason = None;
            let ver = bump_ledger_version(store, author).await?;
            cell.reopened_at_version = ver;
            cell.ledger_version = ver;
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

/// Grants a temporary, self-revoking `DeepReplanPivot` boost lease (+0.25) to newly emitted
/// uncovered `DeepReplan` slices so Slot #1 immediately prioritizes fresh orthogonal proposals
/// ahead of stale pre-replan `ReopenCandidate` cells.
pub async fn boost_deep_replan_surfaces(
    store: &dyn BlackboardStore,
    surface_uris: &[String],
    ttl_versions: u64,
    author: &AgentId,
) -> CoreResult<usize> {
    if surface_uris.is_empty() {
        return Ok(0);
    }
    let mode = super::dimensions::load_surface_canonicalization_mode(store).await;
    let aliases = ArtifactAliasIndex::load(store).await?;
    let mut target_surfaces: HashSet<String> = HashSet::new();
    for u in surface_uris {
        let resolved = super::carrier::resolve_carrier_root_with_mode(u, &aliases, mode)
            .canonical_surface;
        target_surfaces.insert(super::dimensions::canonicalize_surface_key_with_mode(
            &resolved, mode,
        ));
        target_surfaces.insert(resolved);
        target_surfaces.insert(super::dimensions::canonicalize_surface_key_with_mode(
            u, mode,
        ));
    }
    let mut cells = FrontierMatrix::load_all(store).await?;
    let cur_v = current_ledger_version(store).await?;
    let mut boosted = 0usize;
    for cell in &mut cells {
        if cell.state.is_covered() || cell.zero_gain_streak > 0 {
            continue;
        }
        let canon = super::dimensions::canonicalize_surface_key_with_mode(&cell.surface_key, mode);
        if !target_surfaces.contains(&canon) && !target_surfaces.contains(&cell.surface_key) {
            continue;
        }
        upsert_boost_lease(
            &mut cell.active_boosts,
            PriorityBoostLease {
                reason: BoostReason::DeepReplanPivot,
                granted_for_key: None,
                target_host: None,
                bonus: MAX_PREREQ_LEASE_BONUS,
                granted_at_version: cur_v,
                ttl_versions,
            },
        );
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = Utc::now();
        FrontierMatrix::write_cell(store, cell, author).await?;
        boosted += 1;
    }
    Ok(boosted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m14_frontier_ledger::sink::{FrontierSinkRecord, ingest_frontier_records};
    use qioqio_core::InMemoryBlackboardStore;

    #[tokio::test]
    async fn local_cohesive_carrier_bundles_ready_aspects_and_multi_host_stays_concurrent() {
        let store = InMemoryBlackboardStore::new();
        let owner = AgentId::from_string("scheduler-test");
        ingest_frontier_records(
            &store,
            &[FrontierSinkRecord {
                uri: "artifacts/sample_module.bin".to_owned(),
                dims: vec![
                    "structure_and_surface".to_owned(),
                    "computation_and_transform".to_owned(),
                    "runtime_and_trace".to_owned(),
                ],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
                ..Default::default()
            }],
            &[],
            None,
            &owner,
        )
        .await
        .unwrap();

        let locked = HashSet::new();
        let mut host_counts = HashMap::new();
        let mut in_flight_surfaces = HashSet::new();

        let first = claim_next_pool_cell(
            &store,
            &owner,
            false,
            &locked,
            &host_counts,
            &in_flight_surfaces,
            false,
        )
        .await
        .unwrap()
        .expect("single local carrier must be claimed");
        assert!(first.is_bundled());
        assert_eq!(first.bundled_cells.len(), 2);
        assert_eq!(
            first.bundled_aspects(),
            BTreeSet::from([
                AnalysisAspect::StructureAndSurface,
                AnalysisAspect::ComputationAndTransform,
                AnalysisAspect::RuntimeAndTrace,
            ])
        );
        in_flight_surfaces.insert(normalize_surface_identity(&first.cell.surface_key));
        *host_counts.entry(first.host_key.clone()).or_insert(0) += 1;

        // No second slot may claim the same local carrier while in-flight.
        let second = claim_next_pool_cell(
            &store,
            &owner,
            false,
            &locked,
            &host_counts,
            &in_flight_surfaces,
            false,
        )
        .await
        .unwrap();
        assert!(second.is_none());

        // Independent remote hosts remain fully concurrent (K=3).
        let multi_store = InMemoryBlackboardStore::new();
        ingest_frontier_records(
            &multi_store,
            &[
                FrontierSinkRecord {
                    uri: "http://10.0.0.1/status".to_owned(),
                    dims: vec!["structure_and_surface".to_owned()],
                    trust: FrontierTrust::Confirmed,
                    ..Default::default()
                },
                FrontierSinkRecord {
                    uri: "http://10.0.0.2/status".to_owned(),
                    dims: vec!["structure_and_surface".to_owned()],
                    trust: FrontierTrust::Confirmed,
                    ..Default::default()
                },
                FrontierSinkRecord {
                    uri: "http://10.0.0.3/status".to_owned(),
                    dims: vec!["structure_and_surface".to_owned()],
                    trust: FrontierTrust::Confirmed,
                    ..Default::default()
                },
            ],
            &[],
            None,
            &owner,
        )
        .await
        .unwrap();
        let mut multi_hosts = HashMap::new();
        let mut multi_surfs = HashSet::new();
        for _ in 0..3 {
            let claimed = claim_next_pool_cell(
                &multi_store,
                &owner,
                false,
                &locked,
                &multi_hosts,
                &multi_surfs,
                false,
            )
            .await
            .unwrap()
            .expect("all 3 distinct remote hosts must dispatch concurrently");
            assert!(!claimed.is_bundled());
            *multi_hosts.entry(claimed.host_key).or_insert(0) += 1;
            multi_surfs.insert(normalize_surface_identity(&claimed.cell.surface_key));
        }

        // Verify local command-style carriers bundle while method-qualified HTTP routes do not.
        let mut local_cmd = first.cell.clone();
        local_cmd.surface_key = "RUN ./sample_binary <arg>".to_owned();
        assert!(is_local_cohesive_carrier(&local_cmd));
        local_cmd.surface_key = "GET /svc?q".to_owned();
        assert!(!is_local_cohesive_carrier(&local_cmd));
    }
}
