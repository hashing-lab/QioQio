//! Cybernetic governance primitives for `M04`:
//! - Isomorphic subtree damping (`0.1x` weight penalty after `>= 5` identical skeleton hashes
//!   with zero new topology / zero new facts under the same path prefix)
//! - Positive asset lease invalidation (marks Cookies/Tokens/Tunnels `Stale` and archives
//!   them out of active projection on `401 Unauthorized`, `ECONNREFUSED`, or explicit
//!   `supersedes: [fact_id]`)
//! - Cross-branch kill-chain synthesis footer formatting

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ledger::slugify;
use super::types::LEDGER_QUERY_TOP_K;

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

/// Records one response skeleton observation under `path_prefix`.
///
/// When `>= threshold` (default 5) consecutive child probes under the same `path_prefix`
/// return the identical `skeleton_hash` with zero new topology and zero new facts,
/// multiplies the subtree's scheduling weight by `0.1`.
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
    /// E.g. `"cookie"`, `"token"`, `"tunnel"`, `"credential"`, `"pivot"`.
    pub kind: String,
    /// Compact non-secret or handle identifier exposed to stateless probes.
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub status: AssetStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_reason: Option<String>,
    pub updated_at: DateTime<Utc>,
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
    mut record: AssetLeaseRecord,
    author: &AgentId,
) -> CoreResult<AssetLeaseRecord> {
    record.updated_at = Utc::now();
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
        return Ok(true);
    }

    // Fallback for generic fact entries superseded by key.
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

/// Atomically marks every fact/asset listed in `supersedes` as `Stale` and archives it
/// out of active `Core`/`Working` projections.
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
        // Try literal key first, then asset prefix key.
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

/// Scans tool output (and optionally the invoked command) for `401 Unauthorized` or
/// `ECONNREFUSED` signals, invalidating affected active Cookie/Token/Tunnel leases.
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
    let is_conn_refused = lower_out.contains("econnrefused")
        || lower_out.contains("connection refused");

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

/// Returns `true` if a blackboard entry has been marked `Stale` and must be excluded from
/// active projections.
pub fn is_entry_stale(entry: &BlackboardEntry) -> bool {
    entry.layer == BlackboardLayer::Archive
        || entry
            .value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("stale"))
}

/// Formats the single-line dynamic tail note triggered after a wave records `+N` Verified Facts.
pub fn format_synthesis_footer(verified_fact_delta: usize) -> String {
    format!(
        "[Blackboard +{verified_fact_delta} verified facts: 优先执行跨分支杀伤链合成检查]"
    )
}
