//! Append-only, non-destructive surface/carrier alias overlays (`SurfaceAliasOverlay`) for `M14`.
//!
//! Guarantees:
//! - **100% Non-Destructive**: Never deletes or mutates prior `FrontierCell` or `EvidenceRecord`
//!   entries. Instead appends a lightweight `active_prefix -> supersedes_prefix` mapping plus a
//!   `Critical` `ProtocolInvariant` anchor.
//! - **100% Domain-Agnostic**: Operates over arbitrary normalized surface prefixes or authorities
//!   (renamed source modules, migrated preview servers, or rotated endpoints).
//! - **Read-Time Projection & Shadowing**: Schedulers skip unverified queued cells covered by a
//!   superseded prefix, while read-time slice projection recalls durable evidence and tried-path
//!   summaries from superseded prefixes onto the active prefix.

use std::collections::{BTreeSet, VecDeque};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, fnv1a_hex,
};
use serde::{Deserialize, Serialize};

use crate::m04_state_blackboard::ledger::slugify;
use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::dimensions::{
    bump_ledger_version, extract_target_host, hosts_match, normalize_host_key,
};
use super::governance::is_entry_stale;
use super::ledger::{
    InvariantPriority, InvariantScope, MAX_PROTOCOL_INVARIANTS, register_protocol_invariant_scoped,
};

pub const ALIAS_OVERLAY_KEY_PREFIX: &str = "frontier/alias_overlay/";

/// Append-only record declaring that `active_prefix` supersedes `supersedes_prefix` without
/// deleting or mutating historical ledger records under `supersedes_prefix`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceAliasOverlay {
    pub id: String,
    pub active_prefix: String,
    pub supersedes_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub ledger_version: u64,
    pub recorded_at: DateTime<Utc>,
    pub author: AgentId,
}

pub fn alias_overlay_storage_key(active_prefix: &str, supersedes_prefix: &str) -> String {
    let a = normalize_overlay_prefix(active_prefix);
    let s = normalize_overlay_prefix(supersedes_prefix);
    let digest = fnv1a_hex(format!("{a}\0{s}").as_bytes());
    format!(
        "{ALIAS_OVERLAY_KEY_PREFIX}{}-{}-{}",
        slugify(&a),
        slugify(&s),
        &digest[..8]
    )
}

pub fn normalize_overlay_prefix(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Returns `true` when `surface_key` falls under `prefix` either by normalized string prefix
/// (respecting path/delimiter boundaries) or by normalized authority/host match.
pub fn surface_matches_overlay_prefix(surface_key: &str, prefix: &str) -> bool {
    let surf = normalize_overlay_prefix(surface_key);
    let pref = normalize_overlay_prefix(prefix);
    if surf.is_empty() || pref.is_empty() {
        return false;
    }
    // Strip optional leading HTTP/method verb token (e.g. "get http://..." -> "http://...").
    let surf_no_verb = surf
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(surf.as_str());
    for candidate in [surf.as_str(), surf_no_verb] {
        if candidate == pref {
            return true;
        }
        if let Some(rest) = candidate.strip_prefix(&pref)
            && (rest.is_empty()
                || rest.starts_with('/')
                || rest.starts_with(':')
                || rest.starts_with('?')
                || rest.starts_with('#')
                || rest.starts_with("::"))
        {
            return true;
        }
    }
    if let (Some(surf_host), Some(pref_host)) = (
        extract_target_host(surface_key),
        extract_target_host(prefix).or_else(|| {
            (!prefix.contains('/') && !prefix.contains(' '))
                .then(|| normalize_host_key(prefix))
                .filter(|h| !h.is_empty())
        }),
    ) && hosts_match(&surf_host, &pref_host)
    {
        return true;
    }
    false
}

/// Appends a non-destructive [`SurfaceAliasOverlay`] mapping `active_prefix -> supersedes_prefix`
/// and registers a companion `Critical` `ProtocolInvariant` anchor.
pub async fn register_surface_alias_overlay(
    store: &dyn BlackboardStore,
    active_prefix: &str,
    supersedes_prefix: &str,
    reason: Option<&str>,
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<SurfaceAliasOverlay> {
    let active = active_prefix.trim();
    let superseded = supersedes_prefix.trim();
    if active.is_empty() || superseded.is_empty() {
        return Err(CoreError::Blackboard(
            "alias_overlay requires non-empty 'active_prefix' and 'supersedes_prefix'".to_owned(),
        ));
    }
    if normalize_overlay_prefix(active) == normalize_overlay_prefix(superseded) {
        return Err(CoreError::Blackboard(
            "alias_overlay 'active_prefix' and 'supersedes_prefix' must differ".to_owned(),
        ));
    }

    let storage_key = alias_overlay_storage_key(active, superseded);
    let id = storage_key
        .strip_prefix(ALIAS_OVERLAY_KEY_PREFIX)
        .unwrap_or(&storage_key)
        .to_owned();
    let ledger_version = bump_ledger_version(store, author).await?;
    let record = SurfaceAliasOverlay {
        id: id.clone(),
        active_prefix: active.to_owned(),
        supersedes_prefix: superseded.to_owned(),
        reason: reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ledger_version,
        recorded_at: Utc::now(),
        author: author.clone(),
    };
    let entry = BlackboardEntry::new(
        storage_key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&record)?,
        author.clone(),
    );
    store.write(entry).await?;

    let inv_key = format!("alias_overlay/{id}");
    let inv_rule = format!(
        "Active '{active}' supersedes '{superseded}'; inherit durable findings on '{active}' and skip '{superseded}'."
    );
    let _ = register_protocol_invariant_scoped(
        store,
        &inv_key,
        &inv_rule,
        InvariantScope::Global,
        InvariantPriority::Critical,
        evidence_event_id,
        MAX_PROTOCOL_INVARIANTS,
        author,
    )
    .await;

    Ok(record)
}

/// Loads all active [`SurfaceAliasOverlay`] entries ordered newest-first.
pub async fn load_surface_alias_overlays(
    store: &dyn BlackboardStore,
) -> CoreResult<Vec<SurfaceAliasOverlay>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(ALIAS_OVERLAY_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut overlays = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<SurfaceAliasOverlay>(entry.value) {
            overlays.push(rec);
        }
    }
    overlays.sort_by(|a, b| {
        b.ledger_version
            .cmp(&a.ledger_version)
            .then_with(|| b.recorded_at.cmp(&a.recorded_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(overlays)
}

/// Returns `true` when `surface_key` is shadowed by a newer `active_prefix` overlay
/// (and does not itself match the overriding `active_prefix`).
pub fn is_surface_superseded_by_overlay(
    surface_key: &str,
    overlays: &[SurfaceAliasOverlay],
) -> bool {
    if overlays.is_empty() || surface_key.trim().is_empty() {
        return false;
    }
    // Newest overlay mentioning `surface_key` wins: if a later overlay re-activated this prefix,
    // do not treat it as superseded by an older entry.
    for ov in overlays {
        if surface_matches_overlay_prefix(surface_key, &ov.active_prefix) {
            return false;
        }
        if surface_matches_overlay_prefix(surface_key, &ov.supersedes_prefix) {
            return true;
        }
    }
    false
}

/// Returns all prior prefixes transitively superseded by `surface_key` (for read-time evidence
/// and tried-path lineage recall without mutating historical records).
pub fn superseded_prefixes_for_surface(
    surface_key: &str,
    overlays: &[SurfaceAliasOverlay],
) -> Vec<String> {
    if overlays.is_empty() || surface_key.trim().is_empty() {
        return Vec::new();
    }
    let mut visited = BTreeSet::new();
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(surface_key.to_owned());

    while let Some(current) = queue.pop_front() {
        for ov in overlays {
            if surface_matches_overlay_prefix(&current, &ov.active_prefix) {
                let norm = normalize_overlay_prefix(&ov.supersedes_prefix);
                if visited.insert(norm) {
                    out.push(ov.supersedes_prefix.clone());
                    queue.push_back(ov.supersedes_prefix.clone());
                }
            }
        }
    }
    out
}
