//! Cross-round service identity registry and atomic container IP rotation rebinding for `M14`.
//!
//! Decouples logical `service_id` from ephemeral container endpoints (`host:port`) via
//! structural fingerprints (`open_ports` + normalized `banner_or_title_sig`). On resume startup
//! or endpoint rotation (including simultaneous IP swaps such as `.2` <-> `.4`), rebinds
//! active frontier cells, evidence target refs, and host-scoped protocol invariants in a single
//! collision-free pass while marking stale prior-round ephemeral leases `Stale`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, fnv1a_hex,
};
use serde::{Deserialize, Serialize};

use crate::m04_state_blackboard::ledger::slugify;
use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::dimensions::{
    WaitCondition, bump_ledger_version, canonicalize_surface_key_structural, extract_target_host,
    hosts_match, normalize_host_key,
};
use super::governance::{is_entry_stale, load_active_assets, mark_asset_stale};
use super::lease_host::AssetLeaseKind;
use super::ledger::{
    InvariantScope, evidence_storage_key, invariant_storage_key, load_active_evidence,
    load_protocol_invariants,
};
use super::matrix::{FrontierCellState, FrontierMatrix, derive_path_prefix, frontier_cell_key};

pub const SERVICE_IDENTITY_KEY_PREFIX: &str = "frontier/service/";
pub const ENVIRONMENT_EPOCH_KEY: &str = "frontier/meta/environment_epoch";

/// Loads the last persisted opaque environment instance identifier (`environment_epoch`).
pub async fn load_environment_epoch(store: &dyn BlackboardStore) -> CoreResult<Option<String>> {
    let Some(entry) = store.read(ENVIRONMENT_EPOCH_KEY).await? else {
        return Ok(None);
    };
    Ok(entry
        .value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned))
}

/// Compares the caller-supplied opaque `current_epoch` against the last persisted epoch:
/// - Returns `Ok(true)` ONLY when `current_epoch` is `Some(non_empty)` and matches the stored epoch
///   (proving the same live environment instance is being reused across waves/rounds).
/// - When `current_epoch` is `Some(non_empty)` and differs (or no epoch was stored yet), persists
///   the new epoch and returns `Ok(false)`.
/// - When `current_epoch` is `None`/empty, preserves fail-closed resume behavior (`Ok(false)`).
pub async fn check_and_update_environment_epoch(
    store: &dyn BlackboardStore,
    current_epoch: Option<&str>,
    author: &AgentId,
) -> CoreResult<bool> {
    let Some(epoch) = current_epoch.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if let Some(prev) = load_environment_epoch(store).await?
        && prev == epoch
    {
        return Ok(true);
    }
    let entry = BlackboardEntry::new(
        ENVIRONMENT_EPOCH_KEY.to_owned(),
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::Value::String(epoch.to_owned()),
        author.clone(),
    );
    store.write(entry).await?;
    Ok(false)
}

/// Lightweight structural fingerprint identifying a logical service across container IP rotations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceFingerprint {
    #[serde(default)]
    pub open_ports: BTreeSet<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner_or_title_sig: Option<String>,
}

impl ServiceFingerprint {
    fn normalized_sig(&self) -> Option<String> {
        self.banner_or_title_sig
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    }

    /// Computes a deterministic structural match score (`0` = incompatible).
    pub fn match_score(&self, other: &Self) -> u32 {
        let mut score = 0u32;
        if let (Some(a), Some(b)) = (self.normalized_sig(), other.normalized_sig()) {
            if a == b {
                score += 1_000;
            } else {
                // Conflicting explicit banner/title signatures never match.
                return 0;
            }
        }
        if !self.open_ports.is_empty() && !other.open_ports.is_empty() {
            if self.open_ports == other.open_ports {
                score += 500;
            } else {
                let inter = self.open_ports.intersection(&other.open_ports).count();
                let union = self.open_ports.union(&other.open_ports).count();
                if inter > 0 && inter * 2 >= union {
                    score += ((inter * 250) / union.max(1)) as u32;
                } else if score == 0 {
                    return 0;
                }
            }
        }
        score
    }
}

/// Whether a logical service endpoint is statically addressed (mission entry point) or
/// dynamically assigned across container/environment restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointMutability {
    Static,
    #[default]
    Volatile,
}

/// Domain-agnostic logical entity category for [`ServiceIdentityRecord`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    #[default]
    HostOrService,
    Principal,
    Resource,
    Boundary,
}

/// Non-replacing alias bound to a logical [`ServiceIdentityRecord`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityAlias {
    pub value: String,
    #[serde(default)]
    pub volatile: bool,
}

/// Persisted logical service identity bound to its current `host:port` endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceIdentityRecord {
    pub service_id: String,
    pub current_endpoint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_endpoints: Vec<String>,
    #[serde(default)]
    pub mutability: EndpointMutability,
    #[serde(default)]
    pub entity_kind: EntityKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<EntityAlias>,
    #[serde(default)]
    pub fingerprint: ServiceFingerprint,
    pub updated_at: DateTime<Utc>,
}

/// Resolves a raw host/endpoint or logical alias against registered [`ServiceIdentityRecord`]s,
/// returning the canonical normalized `current_endpoint` when matched (never mapping loopback
/// addresses onto remote entities).
pub fn resolve_service_entity_key(services: &[ServiceIdentityRecord], raw: &str) -> String {
    let norm = normalize_host_key(raw);
    if norm.is_empty() {
        return norm;
    }
    let base = norm.rsplit_once(':').map(|(h, _)| h).unwrap_or(&norm);
    if matches!(base, "127.0.0.1" | "::1" | "[::1]" | "localhost" | "0.0.0.0") {
        return norm;
    }
    for svc in services {
        let cur = normalize_host_key(&svc.current_endpoint);
        if cur.is_empty() {
            continue;
        }
        if hosts_match(&cur, &norm)
            || svc.service_id.eq_ignore_ascii_case(&norm)
            || svc
                .aliases
                .iter()
                .any(|a| hosts_match(&normalize_host_key(&a.value), &norm))
        {
            return cur;
        }
    }
    norm
}

/// Summary of a resume-time volatile endpoint isolation fence pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolatileFenceReport {
    pub cells_fenced: usize,
    pub fenced_hosts: BTreeSet<String>,
    pub leases_invalidated: usize,
}

/// Live endpoint fingerprint observed during startup/resume probing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedServiceEndpoint {
    pub endpoint: String,
    #[serde(default)]
    pub fingerprint: ServiceFingerprint,
}

/// Summary of one logical service endpoint rebind operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRebindReport {
    pub service_id: String,
    pub old_endpoint: String,
    pub new_endpoint: String,
    pub cells_rebound: usize,
    pub evidence_rebound: usize,
    pub invariants_rebound: usize,
    pub leases_invalidated: usize,
}

pub fn service_identity_storage_key(service_id: &str) -> String {
    let trimmed = service_id.trim();
    if trimmed.starts_with(SERVICE_IDENTITY_KEY_PREFIX) {
        trimmed.to_owned()
    } else {
        let digest = fnv1a_hex(trimmed.as_bytes());
        format!(
            "{SERVICE_IDENTITY_KEY_PREFIX}{}-{}",
            slugify(trimmed),
            &digest[..8]
        )
    }
}

pub async fn register_service_identity(
    store: &dyn BlackboardStore,
    mut record: ServiceIdentityRecord,
    author: &AgentId,
) -> CoreResult<ServiceIdentityRecord> {
    if record.service_id.trim().is_empty() || record.current_endpoint.trim().is_empty() {
        return Err(CoreError::Blackboard(
            "service identity requires non-empty 'service_id' and 'current_endpoint'".to_owned(),
        ));
    }
    record.service_id = record.service_id.trim().to_owned();
    record.current_endpoint = normalize_host_key(&record.current_endpoint);
    record.updated_at = Utc::now();
    let key = service_identity_storage_key(&record.service_id);
    let entry = BlackboardEntry::new(
        key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&record)?,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(record)
}

pub async fn load_service_identities(
    store: &dyn BlackboardStore,
) -> CoreResult<Vec<ServiceIdentityRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(SERVICE_IDENTITY_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<ServiceIdentityRecord>(entry.value) {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| a.service_id.cmp(&b.service_id));
    Ok(out)
}

/// Marks prior-round dynamic tunnels, proxies, processes, and ephemeral sessions `Stale` on resume.
pub async fn invalidate_ephemeral_leases_on_resume(
    store: &dyn BlackboardStore,
    author: &AgentId,
) -> CoreResult<usize> {
    let active = load_active_assets(store).await?;
    let mut invalidated = 0usize;
    for asset in active {
        let kind = asset
            .lease_kind
            .unwrap_or_else(|| AssetLeaseKind::from_kind_str(&asset.kind));
        if kind.is_ephemeral_on_resume()
            && mark_asset_stale(
                store,
                &asset.id,
                "invalidated prior-round ephemeral lease on session resume",
                None,
                None,
                author,
            )
            .await?
        {
            invalidated += 1;
        }
    }
    Ok(invalidated)
}

fn split_host_port(ep: &str) -> (&str, Option<&str>) {
    if let Some((h, p)) = ep.rsplit_once(':')
        && !h.is_empty()
        && p.chars().all(|c| c.is_ascii_digit())
    {
        return (h, Some(p));
    }
    (ep, None)
}

/// Replaces the host/endpoint inside a surface/URI string using a simultaneous lookup map so
/// swaps (`A -> B` and `B -> A`) never collide or double-rewrite.
fn rewrite_endpoint_in_surface(
    surface: &str,
    endpoint_map: &BTreeMap<String, String>,
    host_only_map: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    let extracted = extract_target_host(surface)?;
    if let Some(new_ep) = endpoint_map.get(&extracted) {
        let rewritten = replace_case_insensitive_once(surface, &extracted, new_ep)?;
        return Some((extracted, rewritten));
    }
    let (h_only, port_opt) = split_host_port(&extracted);
    if let Some(new_h) = host_only_map.get(h_only) {
        let replacement = match port_opt {
            Some(p) => format!("{new_h}:{p}"),
            None => new_h.clone(),
        };
        let rewritten = replace_case_insensitive_once(surface, &extracted, &replacement)?;
        return Some((extracted, rewritten));
    }
    None
}

fn replace_case_insensitive_once(haystack: &str, needle_lower: &str, replacement: &str) -> Option<String> {
    let low = haystack.to_ascii_lowercase();
    let idx = low.find(needle_lower)?;
    let mut out = String::with_capacity(haystack.len() + replacement.len());
    out.push_str(&haystack[..idx]);
    out.push_str(replacement);
    out.push_str(&haystack[idx + needle_lower.len()..]);
    Some(out)
}

/// Simultaneous batch rebind for one or more rotated services `(service_id, new_endpoint)`.
/// Safely handles mutual swaps (e.g. `.2` <-> `.4`) in one pass with zero collisions.
pub async fn rebind_service_endpoints_batch(
    store: &dyn BlackboardStore,
    rebinds: &[(String, String)],
    author: &AgentId,
) -> CoreResult<Vec<ServiceRebindReport>> {
    if rebinds.is_empty() {
        return Ok(Vec::new());
    }
    let services = load_service_identities(store).await?;
    let by_id: HashMap<String, ServiceIdentityRecord> = services
        .into_iter()
        .map(|s| (s.service_id.clone(), s))
        .collect();

    let mut endpoint_map: BTreeMap<String, String> = BTreeMap::new();
    let mut host_only_map: BTreeMap<String, String> = BTreeMap::new();
    let mut reports_by_old: BTreeMap<String, ServiceRebindReport> = BTreeMap::new();
    let mut updated_services = Vec::new();

    for (svc_id, new_raw) in rebinds {
        let Some(mut svc) = by_id.get(svc_id.trim()).cloned() else {
            return Err(CoreError::Blackboard(format!(
                "unknown service_id '{svc_id}' in rebind request"
            )));
        };
        let old_ep = normalize_host_key(&svc.current_endpoint);
        let new_ep = normalize_host_key(new_raw);
        if old_ep.is_empty() || new_ep.is_empty() || old_ep == new_ep {
            continue;
        }
        endpoint_map.insert(old_ep.clone(), new_ep.clone());
        let (old_h, _) = split_host_port(&old_ep);
        let (new_h, _) = split_host_port(&new_ep);
        if old_h != new_h {
            host_only_map.insert(old_h.to_owned(), new_h.to_owned());
        }
        if !svc.previous_endpoints.contains(&old_ep) {
            svc.previous_endpoints.push(old_ep.clone());
        }
        svc.current_endpoint = new_ep.clone();
        svc.updated_at = Utc::now();
        updated_services.push(svc);
        reports_by_old.insert(
            old_ep.clone(),
            ServiceRebindReport {
                service_id: svc_id.trim().to_owned(),
                old_endpoint: old_ep,
                new_endpoint: new_ep,
                cells_rebound: 0,
                evidence_rebound: 0,
                invariants_rebound: 0,
                leases_invalidated: 0,
            },
        );
    }

    if endpoint_map.is_empty() {
        return Ok(Vec::new());
    }

    let now = Utc::now();
    let version = bump_ledger_version(store, author).await?;

    // 1. Rebind active FrontierCells simultaneously (staging updated cells before removing old keys).
    let cells = FrontierMatrix::load_all(store).await?;
    let mut staged_cells = Vec::new();
    let mut old_keys_to_remove = BTreeSet::new();
    let mut new_keys_written = BTreeSet::new();
    for mut cell in cells {
        let mut changed = false;
        let mut matched_old: Option<String> = None;
        if let Some((old_ep, new_surf)) =
            rewrite_endpoint_in_surface(&cell.surface_key, &endpoint_map, &host_only_map)
        {
            let old_key = cell.cell_key.clone();
            let canon = canonicalize_surface_key_structural(&new_surf);
            cell.surface_key = canon.clone();
            cell.path_prefix = derive_path_prefix(&canon);
            cell.cell_key = frontier_cell_key(&canon, &cell.dimension);
            if old_key != cell.cell_key {
                old_keys_to_remove.insert(old_key);
            }
            new_keys_written.insert(cell.cell_key.clone());
            matched_old = Some(old_ep);
            changed = true;
        }
        if let Some(wait_host) = cell.wait_condition.target_host().map(ToOwned::to_owned)
            && let Some(new_ep) = endpoint_map
                .get(&normalize_host_key(&wait_host))
                .or_else(|| host_only_map.get(split_host_port(&normalize_host_key(&wait_host)).0))
        {
            cell.wait_condition = match cell.wait_condition {
                WaitCondition::AwaitingReachability { .. } => WaitCondition::AwaitingReachability {
                    target_host: new_ep.clone(),
                },
                WaitCondition::AwaitingHigherPrivilege { .. } => {
                    WaitCondition::AwaitingHigherPrivilege {
                        target_host: new_ep.clone(),
                    }
                }
                // Rebinding directly satisfies the volatile rebind fence for this cell.
                WaitCondition::AwaitingRebind { .. } | WaitCondition::None => WaitCondition::None,
                other @ WaitCondition::AwaitingOrthogonalAspect { .. } => other,
            };
            changed = true;
        } else if matched_old.is_some()
            && matches!(cell.wait_condition, WaitCondition::AwaitingRebind { .. })
        {
            cell.wait_condition = WaitCondition::None;
            changed = true;
        }
        if changed {
            cell.ledger_version = version;
            cell.updated_at = now;
            if let Some(ref old_ep) = matched_old
                && let Some(rep) = find_report_mut(&mut reports_by_old, old_ep)
            {
                rep.cells_rebound += 1;
            }
            staged_cells.push(cell);
        }
    }
    for obsolete_key in old_keys_to_remove {
        if !new_keys_written.contains(&obsolete_key) {
            let _ = store.delete(&obsolete_key, author).await;
        }
    }
    for cell in staged_cells {
        FrontierMatrix::write_cell(store, &cell, author).await?;
    }

    // 2. Rebind active EvidenceRecord target_surface & target_host.
    let evidence = load_active_evidence(store).await?;
    for mut rec in evidence {
        let mut changed = false;
        let mut matched_old: Option<String> = None;
        if let Some(surf) = rec.target_surface.clone()
            && let Some((old_ep, new_surf)) =
                rewrite_endpoint_in_surface(&surf, &endpoint_map, &host_only_map)
        {
            rec.target_surface = Some(new_surf.clone());
            rec.target_host = extract_target_host(&new_surf);
            matched_old = Some(old_ep);
            changed = true;
        } else if let Some(host) = rec.target_host.clone() {
            let nh = normalize_host_key(&host);
            if let Some(new_ep) = endpoint_map.get(&nh) {
                rec.target_host = Some(new_ep.clone());
                matched_old = Some(nh);
                changed = true;
            } else if let Some(new_h) = host_only_map.get(split_host_port(&nh).0) {
                rec.target_host = Some(new_h.clone());
                matched_old = Some(nh);
                changed = true;
            }
        }
        if changed {
            rec.ledger_version = version;
            let key = evidence_storage_key(&rec.key);
            let entry = BlackboardEntry::new(
                key,
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&rec)?,
                author.clone(),
            );
            store.write(entry).await?;
            if let Some(ref old_ep) = matched_old
                && let Some(rep) = find_report_mut(&mut reports_by_old, old_ep)
            {
                rep.evidence_rebound += 1;
            }
        }
    }

    // 3. Rebind host-scoped ProtocolInvariants (and endpoint references inside rules).
    let invariants = load_protocol_invariants(store).await?;
    for mut inv in invariants {
        let mut changed = false;
        let mut matched_old: Option<String> = None;
        if let InvariantScope::ServiceHost(ref h) = inv.scope {
            let nh = normalize_host_key(h);
            if let Some(new_ep) = endpoint_map.get(&nh) {
                inv.scope = InvariantScope::ServiceHost(new_ep.clone());
                matched_old = Some(nh);
                changed = true;
            } else if let Some(new_h) = host_only_map.get(split_host_port(&nh).0) {
                inv.scope = InvariantScope::ServiceHost(new_h.clone());
                matched_old = Some(nh);
                changed = true;
            }
        }
        // Simultaneous token replacement in rule text so swapped endpoints rewrite cleanly.
        let mut placeholders: Vec<(String, String)> = Vec::new();
        let mut rule_buf = inv.rule.clone();
        for (idx, (old_ep, new_ep)) in endpoint_map.iter().enumerate() {
            if rule_buf.to_ascii_lowercase().contains(old_ep) {
                let marker = format!("__QIOQIO_REBIND_{idx}__");
                if let Some(next) = replace_case_insensitive_once(&rule_buf, old_ep, &marker) {
                    rule_buf = next;
                    placeholders.push((marker, new_ep.clone()));
                    if matched_old.is_none() {
                        matched_old = Some(old_ep.clone());
                    }
                    changed = true;
                }
            }
        }
        for (marker, new_ep) in placeholders {
            rule_buf = rule_buf.replace(&marker, &new_ep);
        }
        if changed {
            inv.rule = rule_buf;
            inv.updated_at = now;
            let key = invariant_storage_key(&inv.key);
            let entry = BlackboardEntry::new(
                key,
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&inv)?,
                author.clone(),
            );
            store.write(entry).await?;
            if let Some(ref old_ep) = matched_old
                && let Some(rep) = find_report_mut(&mut reports_by_old, old_ep)
            {
                rep.invariants_rebound += 1;
            }
        }
    }

    // 4. Mark ephemeral leases bound to rotated endpoints as Stale.
    let active_assets = load_active_assets(store).await?;
    for asset in active_assets {
        let Some(target) = asset.target.as_deref() else {
            continue;
        };
        let matching_old = endpoint_map
            .keys()
            .find(|old_ep| hosts_match(old_ep, target))
            .cloned();
        if let Some(old_ep) = matching_old
            && mark_asset_stale(
                store,
                &asset.id,
                "service endpoint rotated across rounds",
                None,
                None,
                author,
            )
            .await?
            && let Some(rep) = reports_by_old.get_mut(&old_ep)
        {
            rep.leases_invalidated += 1;
        }
    }

    // 5. Persist updated ServiceIdentityRecords.
    for svc in updated_services {
        let key = service_identity_storage_key(&svc.service_id);
        let entry = BlackboardEntry::new(
            key,
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            serde_json::to_value(&svc)?,
            author.clone(),
        );
        store.write(entry).await?;
    }

    Ok(reports_by_old.into_values().collect())
}

fn find_report_mut<'a>(
    reports_by_old: &'a mut BTreeMap<String, ServiceRebindReport>,
    old_ep: &str,
) -> Option<&'a mut ServiceRebindReport> {
    if reports_by_old.contains_key(old_ep) {
        return reports_by_old.get_mut(old_ep);
    }
    let key = reports_by_old
        .keys()
        .find(|k| hosts_match(k, old_ep))
        .cloned()?;
    reports_by_old.get_mut(&key)
}

/// Deterministic rebind of a single logical service to a new `host:port` endpoint.
pub async fn rebind_service_endpoint(
    store: &dyn BlackboardStore,
    service_id: &str,
    new_endpoint: &str,
    author: &AgentId,
) -> CoreResult<ServiceRebindReport> {
    let mut reports = rebind_service_endpoints_batch(
        store,
        &[(service_id.to_owned(), new_endpoint.to_owned())],
        author,
    )
    .await?;
    reports.pop().ok_or_else(|| {
        CoreError::Blackboard(format!(
            "service '{service_id}' already bound to '{new_endpoint}'"
        ))
    })
}

/// Matches newly observed service endpoints by structural fingerprint against registered logical
/// services and atomically rebinds any rotated endpoints (including mutual `.2 <-> .4` swaps).
pub async fn match_and_rebind_rotated_services(
    store: &dyn BlackboardStore,
    observed: &[ObservedServiceEndpoint],
    author: &AgentId,
) -> CoreResult<Vec<ServiceRebindReport>> {
    let services = load_service_identities(store).await?;
    if services.is_empty() || observed.is_empty() {
        return Ok(Vec::new());
    }

    // Score all compatible `(service_idx, observed_idx)` pairs.
    let mut pairs: Vec<(u32, usize, usize)> = Vec::new();
    for (s_idx, svc) in services.iter().enumerate() {
        for (o_idx, obs) in observed.iter().enumerate() {
            let score = svc.fingerprint.match_score(&obs.fingerprint);
            if score > 0 {
                pairs.push((score, s_idx, o_idx));
            }
        }
    }
    pairs.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| services[a.1].service_id.cmp(&services[b.1].service_id))
            .then_with(|| observed[a.2].endpoint.cmp(&observed[b.2].endpoint))
    });

    let mut matched_services = BTreeSet::new();
    let mut matched_obs = BTreeSet::new();
    let mut pending_rebinds = Vec::new();
    let mut verified_live_endpoints = BTreeSet::new();

    for (_score, s_idx, o_idx) in pairs {
        if !matched_services.insert(s_idx) {
            continue;
        }
        if !matched_obs.insert(o_idx) {
            matched_services.remove(&s_idx);
            continue;
        }
        let svc = &services[s_idx];
        let new_ep = normalize_host_key(&observed[o_idx].endpoint);
        verified_live_endpoints.insert(new_ep.clone());
        if normalize_host_key(&svc.current_endpoint) != new_ep {
            pending_rebinds.push((svc.service_id.clone(), new_ep));
        }
    }

    let reports = rebind_service_endpoints_batch(store, &pending_rebinds, author).await?;
    for live_ep in &verified_live_endpoints {
        let _ = release_rebind_fence_for_host(store, live_ep, author).await?;
    }
    Ok(reports)
}

/// Applies a resume-time isolation fence (`WaitCondition::AwaitingRebind`) to persisted cells
/// bound to [`EndpointMutability::Volatile`] endpoints so stale addresses from prior rounds are
/// never dispatched before live fingerprint verification/rebinding completes.
pub async fn apply_volatile_binding_fence(
    store: &dyn BlackboardStore,
    static_hosts: &BTreeSet<String>,
    author: &AgentId,
) -> CoreResult<VolatileFenceReport> {
    let leases_invalidated = invalidate_ephemeral_leases_on_resume(store, author).await?;
    let services = load_service_identities(store).await?;
    let mut effective_static: BTreeSet<String> = static_hosts
        .iter()
        .map(|h| normalize_host_key(h))
        .filter(|h| !h.is_empty())
        .collect();
    let mut explicit_volatile: BTreeSet<String> = BTreeSet::new();
    for svc in &services {
        if svc.aliases.iter().any(|a| a.volatile) {
            let mut cleaned = svc.clone();
            cleaned.aliases.retain(|a| !a.volatile);
            cleaned.updated_at = Utc::now();
            let entry = BlackboardEntry::new(
                service_identity_storage_key(&cleaned.service_id),
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&cleaned)?,
                author.clone(),
            );
            let _ = store.write(entry).await;
        }
        let ep = normalize_host_key(&svc.current_endpoint);
        if ep.is_empty() {
            continue;
        }
        match svc.mutability {
            EndpointMutability::Static => {
                effective_static.insert(ep);
            }
            EndpointMutability::Volatile => {
                explicit_volatile.insert(ep);
            }
        }
    }

    let cells = FrontierMatrix::load_all(store).await?;
    let has_static_or_local_entry = cells.iter().any(|c| {
        !c.circuit_broken
            && !c.wait_condition.is_waiting()
            && !matches!(
                c.state,
                FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. }
            )
            && match extract_target_host(&c.surface_key) {
                None => true,
                Some(h) => effective_static.iter().any(|sh| hosts_match(sh, &h)),
            }
    });

    let now = Utc::now();
    let mut report = VolatileFenceReport {
        leases_invalidated,
        ..VolatileFenceReport::default()
    };
    for mut cell in cells {
        if matches!(
            cell.state,
            FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. }
        ) || matches!(cell.wait_condition, WaitCondition::AwaitingRebind { .. })
        {
            continue;
        }
        let Some(host) = extract_target_host(&cell.surface_key) else {
            continue;
        };
        if effective_static.iter().any(|sh| hosts_match(sh, &host)) {
            continue;
        }
        let is_explicit_volatile = explicit_volatile.iter().any(|vh| hosts_match(vh, &host));
        let infer_volatile = !effective_static.is_empty() && has_static_or_local_entry;
        if !is_explicit_volatile && !infer_volatile {
            continue;
        }
        cell.wait_condition = WaitCondition::AwaitingRebind {
            target_host: host.clone(),
        };
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        report.cells_fenced += 1;
        report.fenced_hosts.insert(host);
    }
    Ok(report)
}

/// Clears `WaitCondition::AwaitingRebind` on every cell whose target host matches `live_host`.
pub async fn release_rebind_fence_for_host(
    store: &dyn BlackboardStore,
    live_host: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let norm = normalize_host_key(live_host);
    if norm.is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let now = Utc::now();
    let mut released = 0usize;
    for mut cell in cells {
        let matches = match &cell.wait_condition {
            WaitCondition::AwaitingRebind { target_host } => {
                hosts_match(target_host, &norm)
                    || extract_target_host(&cell.surface_key)
                        .as_deref()
                        .is_some_and(|h| hosts_match(h, &norm))
            }
            _ => false,
        };
        if !matches {
            continue;
        }
        cell.wait_condition = WaitCondition::None;
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        released += 1;
    }
    Ok(released)
}

/// Archives (circuit-breaks & clears wait) remaining `AwaitingRebind` cells for a volatile host
/// confirmed vanished after an environment restart.
pub async fn archive_vanished_volatile_cells(
    store: &dyn BlackboardStore,
    vanished_host: &str,
    author: &AgentId,
) -> CoreResult<usize> {
    let norm = normalize_host_key(vanished_host);
    if norm.is_empty() {
        return Ok(0);
    }
    let cells = FrontierMatrix::load_all(store).await?;
    let now = Utc::now();
    let mut archived = 0usize;
    for mut cell in cells {
        let is_fenced_match = match &cell.wait_condition {
            WaitCondition::AwaitingRebind { target_host } => hosts_match(target_host, &norm),
            _ => false,
        };
        if !is_fenced_match {
            continue;
        }
        cell.wait_condition = WaitCondition::None;
        cell.circuit_broken = true;
        cell.circuit_break_reason = Some(format!("volatile_endpoint_vanished:{norm}"));
        cell.ledger_version = bump_ledger_version(store, author).await?;
        cell.updated_at = now;
        FrontierMatrix::write_cell(store, &cell, author).await?;
        archived += 1;
    }
    Ok(archived)
}
