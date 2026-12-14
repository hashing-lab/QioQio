//! Domain-agnostic Channel & Prerequisite Graph (`M14` reachability layer).
//!
//! Models directed access edges between logical entities (`ORIGIN_ENTITY_ID` or normalized
//! host/service keys) with strict channel fidelity ordering, per-edge blackboard keys (avoiding
//! whole-graph concurrent lost updates), live [`AssetLeaseRecord`] single-source liveness
//! validation, deterministic best-channel path resolution, and topological bottleneck detection
//! for [`BoostReason::UnblockReachability`].

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult, fnv1a_hex,
};
use serde::{Deserialize, Serialize};

use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::coalesce::ShortToken;
use super::dimensions::{
    WaitCondition, bump_ledger_version, extract_target_host, hosts_match, normalize_host_key,
};
use super::governance::{AssetLeaseRecord, AssetStatus, is_entry_stale};
use super::lease_host::AssetLeaseKind;
use super::matrix::{FrontierCell, FrontierCellState, FrontierTrust};
use super::service_registry::{ServiceIdentityRecord, resolve_service_entity_key};

pub const ACCESS_EDGE_KEY_PREFIX: &str = "frontier/reachability/";
pub const ORIGIN_ENTITY_ID: &str = "__origin__";
pub const MAX_ACCESS_PATH_HOPS: usize = 4;
pub const MAX_EDGE_CONSTRAINTS: usize = 4;

/// Domain-agnostic channel fidelity and statefulness classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelFidelity {
    IndirectHint,
    StatelessForward,
    StatefulBidirectional,
    Direct,
}

impl ChannelFidelity {
    pub fn rank(self) -> u8 {
        match self {
            Self::IndirectHint => 1,
            Self::StatelessForward => 2,
            Self::StatefulBidirectional => 3,
            Self::Direct => 4,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::IndirectHint => "indirect_hint",
            Self::StatelessForward => "stateless_forward",
            Self::StatefulBidirectional => "stateful_bidirectional",
            Self::Direct => "direct",
        }
    }

    /// Returns `true` for constrained/non-interactive channels that motivate upgrading an
    /// upstream bottleneck entity when downstream targets are blocked or degraded.
    pub fn is_constrained(self) -> bool {
        matches!(self, Self::IndirectHint | Self::StatelessForward)
    }

    pub fn from_lease_kind(kind: AssetLeaseKind) -> (Self, bool) {
        match kind {
            AssetLeaseKind::Tunnel | AssetLeaseKind::Proxy => (Self::StatefulBidirectional, true),
            AssetLeaseKind::SessionCredential | AssetLeaseKind::Process => {
                (Self::StatefulBidirectional, true)
            }
            AssetLeaseKind::Other => (Self::StatelessForward, false),
        }
    }
}

/// Lifecycle state of an [`AccessEdge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeStatus {
    #[default]
    Active,
    Stale,
    Blocked,
}

/// Directed reachability/channel edge stored under its own per-edge blackboard key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessEdge {
    pub edge_id: String,
    pub from_entity: String,
    pub to_entity: String,
    pub fidelity: ChannelFidelity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub bidirectional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraint_keys: Vec<ShortToken>,
    #[serde(default)]
    pub status: EdgeStatus,
    #[serde(default)]
    pub ledger_version: u64,
    pub updated_at: DateTime<Utc>,
}

/// Deterministic shortest highest-fidelity path from [`ORIGIN_ENTITY_ID`] to a target entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPath {
    pub target_entity: String,
    pub bottleneck_fidelity: ChannelFidelity,
    pub hops: Vec<AccessEdge>,
}

impl AccessPath {
    /// Returns live lease identifiers along this path in traversal order (deduplicated).
    pub fn lease_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for hop in &self.hops {
            if let Some(ref lid) = hop.lease_id
                && !lid.trim().is_empty()
                && !out.iter().any(|existing| existing == lid)
            {
                out.push(lid.clone());
            }
        }
        out
    }

    /// Renders a single concise (`<= 220` chars), domain-agnostic path line for `focus:` headers.
    pub fn format_compact_line(&self, live_assets: &[AssetLeaseRecord]) -> String {
        let mut segs = Vec::with_capacity(self.hops.len() + 1);
        segs.push("origin".to_owned());
        let mut constraints: Vec<String> = Vec::new();
        for hop in &self.hops {
            let via = hop
                .lease_id
                .as_deref()
                .map(|lid| {
                    live_assets
                        .iter()
                        .find(|a| a.id == lid)
                        .and_then(|a| a.local_listen_addr.as_deref().or(Some(a.handle.as_str())))
                        .map(|ep| format!("{lid}@{}", ep.chars().take(48).collect::<String>()))
                        .unwrap_or_else(|| lid.to_owned())
                })
                .unwrap_or_else(|| hop.fidelity.as_str().to_owned());
            segs.push(format!("--[{via}]--> {}", hop.to_entity));
            for c in &hop.constraint_keys {
                let s = c.as_str().to_owned();
                if !constraints.contains(&s) && constraints.len() < 3 {
                    constraints.push(s);
                }
            }
        }
        let suffix = if constraints.is_empty() {
            format!(" ({})", self.bottleneck_fidelity.as_str())
        } else {
            format!(
                " ({}; constraints: {})",
                self.bottleneck_fidelity.as_str(),
                constraints.join(",")
            )
        };
        let raw = format!("{}{suffix}", segs.join(" "));
        raw.chars().take(220).collect()
    }
}

/// Returns `true` when `host` is a local loopback/unspecified address that must never be merged
/// as a remote entity alias.
pub fn is_loopback_host(host: &str) -> bool {
    let norm = normalize_host_key(host);
    let base = norm.rsplit_once(':').map(|(h, _)| h).unwrap_or(&norm);
    matches!(base, "127.0.0.1" | "::1" | "[::1]" | "localhost" | "0.0.0.0")
}

/// Normalizes an entity endpoint/host string into a canonical entity key (`ORIGIN_ENTITY_ID`
/// preserved verbatim).
pub fn normalize_entity_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(ORIGIN_ENTITY_ID)
        || trimmed.eq_ignore_ascii_case("origin")
        || trimmed.eq_ignore_ascii_case("local")
    {
        return ORIGIN_ENTITY_ID.to_owned();
    }
    let extracted = extract_target_host(trimmed).unwrap_or_else(|| trimmed.to_owned());
    normalize_host_key(&extracted)
}

/// Computes a deterministic per-edge storage identifier.
pub fn compute_access_edge_id(
    from_entity: &str,
    to_entity: &str,
    fidelity: ChannelFidelity,
    lease_id: Option<&str>,
) -> String {
    let discriminator = lease_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("logical");
    let key = format!(
        "{}|{}|{}|{}",
        from_entity.to_ascii_lowercase(),
        to_entity.to_ascii_lowercase(),
        fidelity.as_str(),
        discriminator.to_ascii_lowercase()
    );
    format!("edge-{}", fnv1a_hex(key.as_bytes()))
}

pub fn access_edge_storage_key(edge_id: &str) -> String {
    if edge_id.starts_with(ACCESS_EDGE_KEY_PREFIX) {
        edge_id.to_owned()
    } else {
        format!("{ACCESS_EDGE_KEY_PREFIX}{edge_id}")
    }
}

/// Persists (upserts) a single [`AccessEdge`] under its own per-edge blackboard key.
pub async fn upsert_access_edge(
    store: &dyn BlackboardStore,
    mut edge: AccessEdge,
    author: &AgentId,
) -> CoreResult<AccessEdge> {
    edge.from_entity = normalize_entity_ref(&edge.from_entity);
    edge.to_entity = normalize_entity_ref(&edge.to_entity);
    if edge.edge_id.trim().is_empty() {
        edge.edge_id = compute_access_edge_id(
            &edge.from_entity,
            &edge.to_entity,
            edge.fidelity,
            edge.lease_id.as_deref(),
        );
    }
    edge.constraint_keys.truncate(MAX_EDGE_CONSTRAINTS);
    let ver = bump_ledger_version(store, author).await?;
    edge.ledger_version = ver;
    edge.updated_at = Utc::now();
    let layer = if edge.status == EdgeStatus::Active {
        BlackboardLayer::Core
    } else {
        BlackboardLayer::Archive
    };
    let entry = BlackboardEntry::new(
        access_edge_storage_key(&edge.edge_id),
        layer,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&edge)?,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(edge)
}

/// Synchronously derives and upserts an [`AccessEdge`] from a newly registered [`AssetLeaseRecord`].
///
/// Skips leases without a concrete remote `target` (or loopback-only targets) so local handles are
/// never misbound as remote entities.
pub async fn derive_and_upsert_edge_from_lease(
    store: &dyn BlackboardStore,
    lease: &AssetLeaseRecord,
    from_entity: Option<&str>,
    author: &AgentId,
) -> CoreResult<Option<AccessEdge>> {
    if lease.status != AssetStatus::Active {
        return Ok(None);
    }
    let Some(raw_target) = lease.target.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let to_entity = normalize_entity_ref(raw_target);
    if to_entity == ORIGIN_ENTITY_ID || is_loopback_host(&to_entity) {
        return Ok(None);
    }
    let from_norm = from_entity
        .map(normalize_entity_ref)
        .filter(|f| f != &to_entity)
        .unwrap_or_else(|| ORIGIN_ENTITY_ID.to_owned());
    let lease_kind = lease
        .lease_kind
        .unwrap_or_else(|| AssetLeaseKind::from_kind_str(&lease.kind));
    let (fidelity, bidirectional) = ChannelFidelity::from_lease_kind(lease_kind);
    let edge = AccessEdge {
        edge_id: compute_access_edge_id(&from_norm, &to_entity, fidelity, Some(&lease.id)),
        from_entity: from_norm,
        to_entity,
        fidelity,
        lease_id: Some(lease.id.clone()),
        bidirectional,
        constraint_keys: Vec::new(),
        status: EdgeStatus::Active,
        ledger_version: 0,
        updated_at: Utc::now(),
    };
    let saved = upsert_access_edge(store, edge, author).await?;
    Ok(Some(saved))
}

/// Loads all non-archived active [`AccessEdge`] records from the blackboard.
pub async fn load_access_edges(store: &dyn BlackboardStore) -> CoreResult<Vec<AccessEdge>> {
    let entries = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: None,
            prefix: Some(ACCESS_EDGE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(edge) = serde_json::from_value::<AccessEdge>(entry.value)
            && edge.status == EdgeStatus::Active
        {
            out.push(edge);
        }
    }
    out.sort_by(|a, b| a.edge_id.cmp(&b.edge_id));
    Ok(out)
}

/// Marks every active [`AccessEdge`] referencing `lease_id` as [`EdgeStatus::Stale`].
pub async fn mark_edges_stale_for_lease(
    store: &dyn BlackboardStore,
    lease_id: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let lid = lease_id.trim();
    if lid.is_empty() {
        return Ok(0);
    }
    let edges = load_access_edges(store).await?;
    let mut updated = 0usize;
    for mut edge in edges {
        if edge.lease_id.as_deref() == Some(lid) && edge.status == EdgeStatus::Active {
            edge.status = EdgeStatus::Stale;
            let _ = upsert_access_edge(store, edge, author).await?;
            updated += 1;
        }
    }
    Ok(updated)
}

/// Validates whether an edge is live against the single-source `live_assets` list.
fn is_edge_live(edge: &AccessEdge, live_assets: &[AssetLeaseRecord], now: DateTime<Utc>) -> bool {
    if edge.status != EdgeStatus::Active {
        return false;
    }
    if let Some(ref lid) = edge.lease_id {
        return live_assets
            .iter()
            .any(|a| a.id == *lid && a.status == AssetStatus::Active && !a.is_expired_at(now));
    }
    true
}

/// Deterministically resolves the highest-fidelity, fewest-hop active path from
/// [`ORIGIN_ENTITY_ID`] to `target_surface_or_host`.
///
/// Validates all `lease_id`-backed edges against `live_assets` so stale/expired leases never
/// produce ghost paths.
pub fn resolve_best_access_path(
    target_surface_or_host: &str,
    edges: &[AccessEdge],
    live_assets: &[AssetLeaseRecord],
    services: &[ServiceIdentityRecord],
) -> Option<AccessPath> {
    if edges.is_empty() {
        return None;
    }
    let raw_target = normalize_entity_ref(target_surface_or_host);
    if raw_target == ORIGIN_ENTITY_ID || raw_target.is_empty() {
        return None;
    }
    let target_entity = resolve_service_entity_key(services, &raw_target);
    let now = Utc::now();

    let mut adj: BTreeMap<String, Vec<AccessEdge>> = BTreeMap::new();
    for edge in edges {
        if !is_edge_live(edge, live_assets, now) {
            continue;
        }
        let from = if edge.from_entity == ORIGIN_ENTITY_ID {
            ORIGIN_ENTITY_ID.to_owned()
        } else {
            resolve_service_entity_key(services, &edge.from_entity)
        };
        let to = resolve_service_entity_key(services, &edge.to_entity);
        if from == to || to == ORIGIN_ENTITY_ID {
            continue;
        }
        let mut norm_edge = edge.clone();
        norm_edge.from_entity = from.clone();
        norm_edge.to_entity = to;
        adj.entry(from).or_default().push(norm_edge);
    }
    if !adj.contains_key(ORIGIN_ENTITY_ID) {
        return None;
    }

    #[derive(Clone, Eq, PartialEq)]
    struct PathState {
        rank: u8,
        hops: usize,
        node: String,
        path: Vec<AccessEdge>,
    }
    impl Ord for PathState {
        fn cmp(&self, other: &Self) -> Ordering {
            self.rank
                .cmp(&other.rank)
                .then_with(|| Reverse(self.hops).cmp(&Reverse(other.hops)))
                .then_with(|| other.node.cmp(&self.node))
        }
    }
    impl PartialOrd for PathState {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    // Priority key: maximize bottleneck fidelity rank, then minimize hop count.
    let mut heap: BinaryHeap<PathState> = BinaryHeap::new();
    let mut best_seen: BTreeMap<String, (u8, Reverse<usize>)> = BTreeMap::new();
    heap.push(PathState {
        rank: u8::MAX,
        hops: 0,
        node: ORIGIN_ENTITY_ID.to_owned(),
        path: Vec::new(),
    });
    best_seen.insert(ORIGIN_ENTITY_ID.to_owned(), (u8::MAX, Reverse(0)));

    let mut best_target: Option<AccessPath> = None;
    while let Some(PathState {
        rank: cur_rank,
        hops: hops_len,
        node,
        path,
    }) = heap.pop()
    {
        if node != ORIGIN_ENTITY_ID && hosts_match(&node, &target_entity) {
            let bottleneck = path
                .iter()
                .map(|e| e.fidelity)
                .min_by_key(|f| f.rank())
                .unwrap_or(ChannelFidelity::Direct);
            best_target = Some(AccessPath {
                target_entity: node,
                bottleneck_fidelity: bottleneck,
                hops: path,
            });
            break;
        }
        if hops_len >= MAX_ACCESS_PATH_HOPS {
            continue;
        }
        let Some(next_edges) = adj.get(&node) else {
            continue;
        };
        for edge in next_edges {
            if path
                .iter()
                .any(|p| hosts_match(&p.to_entity, &edge.to_entity) || p.from_entity == edge.to_entity)
            {
                continue;
            }
            let next_rank = cur_rank.min(edge.fidelity.rank());
            let next_hops = hops_len + 1;
            let next_score = (next_rank, Reverse(next_hops));
            if best_seen
                .get(&edge.to_entity)
                .is_some_and(|prev| *prev >= next_score)
            {
                continue;
            }
            best_seen.insert(edge.to_entity.clone(), next_score);
            let mut next_path = path.clone();
            next_path.push(edge.clone());
            heap.push(PathState {
                rank: next_rank,
                hops: next_hops,
                node: edge.to_entity.clone(),
                path: next_path,
            });
        }
    }
    best_target
}

/// Identifies upstream bottleneck entities (`upstream_host`, `downstream_host`, `waiter_cell_key`)
/// for downstream cells that are either explicitly waiting on reachability
/// (`WaitCondition::AwaitingReachability`) or only reachable via a constrained channel
/// (`StatelessForward | IndirectHint`) through an intermediate upstream entity.
pub fn compute_reachability_bottleneck_hosts(
    cells: &[FrontierCell],
    edges: &[AccessEdge],
    live_assets: &[AssetLeaseRecord],
    services: &[ServiceIdentityRecord],
) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for cell in cells {
        if cell.circuit_broken
            || cell.effective_trust() == FrontierTrust::IsolatedNoise
            || matches!(
                cell.state,
                FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. }
            )
        {
            continue;
        }
        let is_waiting_reach =
            matches!(cell.wait_condition, WaitCondition::AwaitingReachability { .. });
        let Some(target_host) = (match &cell.wait_condition {
            WaitCondition::AwaitingReachability { target_host } if !target_host.trim().is_empty() => {
                Some(normalize_host_key(target_host))
            }
            _ => extract_target_host(&cell.surface_key),
        }) else {
            continue;
        };
        let target_entity = resolve_service_entity_key(services, &target_host);
        let best_path = resolve_best_access_path(&target_entity, edges, live_assets, services);

        let needs_upstream_unblock = if is_waiting_reach {
            best_path
                .as_ref()
                .is_none_or(|p| p.bottleneck_fidelity.is_constrained())
        } else {
            best_path
                .as_ref()
                .is_some_and(|p| p.bottleneck_fidelity.is_constrained())
        };
        if !needs_upstream_unblock {
            continue;
        }

        // Collect intermediate upstream entity (last non-origin hop before target_entity).
        let upstream = best_path
            .as_ref()
            .and_then(|p| {
                p.hops
                    .iter()
                    .rev()
                    .find(|h| {
                        h.from_entity != ORIGIN_ENTITY_ID
                            && !hosts_match(&h.from_entity, &target_entity)
                    })
                    .map(|h| h.from_entity.clone())
            })
            .or_else(|| {
                // Fallback for AwaitingReachability when only a direct/stale constrained edge mentions upstream.
                edges.iter().find_map(|e| {
                    let to = resolve_service_entity_key(services, &e.to_entity);
                    let from = resolve_service_entity_key(services, &e.from_entity);
                    (e.from_entity != ORIGIN_ENTITY_ID
                        && hosts_match(&to, &target_entity)
                        && !hosts_match(&from, &target_entity))
                    .then_some(from)
                })
            });

        if let Some(up_host) = upstream
            && seen.insert((up_host.clone(), target_entity.clone()))
        {
            out.push((up_host, target_entity, Some(cell.cell_key.clone())));
        }
    }
    out
}

/// Formats a compact, token-bounded active topology summary for conditional Synthesizer context
/// (at most `max_edges` active lines; returns `None` when no active edges exist).
pub fn format_compact_topology_summary(
    edges: &[AccessEdge],
    live_assets: &[AssetLeaseRecord],
    max_edges: usize,
) -> Option<String> {
    let now = Utc::now();
    let live: Vec<&AccessEdge> = edges
        .iter()
        .filter(|e| is_edge_live(e, live_assets, now))
        .take(max_edges.max(1))
        .collect();
    if live.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(live.len());
    for edge in live {
        let from_disp = if edge.from_entity == ORIGIN_ENTITY_ID {
            "origin"
        } else {
            edge.from_entity.as_str()
        };
        let via = edge
            .lease_id
            .as_deref()
            .map(|lid| format!("lease={lid}"))
            .unwrap_or_else(|| edge.fidelity.as_str().to_owned());
        let cons = if edge.constraint_keys.is_empty() {
            String::new()
        } else {
            let joined: Vec<&str> = edge.constraint_keys.iter().map(ShortToken::as_str).collect();
            format!(" constraints=[{}]", joined.join(","))
        };
        lines.push(format!(
            "  - {from_disp} --[{via}; {}]--> {}{cons}",
            edge.fidelity.as_str(),
            edge.to_entity
        ));
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
#[path = "reachability_tests.rs"]
mod tests;
