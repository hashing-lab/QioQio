//! Domain-agnostic `$QIOQIO_FRONTIER_SINK` JSONL sidecar ingestion, `frontier_upsert` tool,
//! and `state_bridge::FrontierSinkHandle` implementation for `M14`.
//!
//! Supports 4 typed JSONL record kinds appended by subprocesses or workers in real time:
//! - Default / `"record_kind": "surface"`: `{"uri": "...", "dims": [...], "trust": "confirmed"}`
//! - `"record_kind": "evidence"`: `{"record_kind": "evidence", "key": "...", "kind": "interesting_primitive", "target": "...", "value": ...}`
//! - `"record_kind": "artifact"`: `{"record_kind": "artifact", "artifact_kind": "source_dump|verified_script|...", "source_path": "...", "target_host": "..."}`
//! - `"record_kind": "lease"`: `{"record_kind": "lease", "id": "...", "lease_kind": "tunnel|proxy|session_credential", "handle": "...", "pid": 1234, "local_listen_addr": "127.0.0.1:1080"}`
//!
//! After EVERY tool call completes, `M14` and cold-probe runtime guards incrementally ingest newly
//! appended bytes using a per-path byte cursor so mid-probe timeouts NEVER lose earlier steps'
//! discoveries, credentials, artifacts, or leases.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardStore, CoreError, CoreResult, EventLog, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state_bridge::{BridgeSinkRecord, BridgeSinkReport, FrontierSinkHandle};

use super::alias_overlay::register_surface_alias_overlay;
use super::artifacts::{ArtifactCommitRequest, ArtifactKind, commit_artifact_in_workdir};
use super::carrier::{
    ArtifactAliasIndex, BareTokenResolution, is_relative_service_route,
    normalize_single_remote_relative_route, resolve_bare_remote_surface_token,
};
use super::dimensions::{
    SurfaceCanonicalizationMode, WaitCondition, extract_target_host, normalize_host_key,
    set_surface_canonicalization_mode,
};
use super::governance::{
    AssetLeaseRecord, AssetStatus, mark_asset_stale, register_asset_lease_with_origin,
};
use super::lease_host::{AssetLeaseKind, DetachedLeaseManager};
use super::ledger::{
    EvidenceKind, EvidenceProgressState, EvidenceProvenance, EvidenceWriteInput, ReopenScope,
    format_evidence_log_line, record_evidence_with_provenance,
};
use super::matrix::{
    DECOY_FLOOR, DEFAULT_PRIORITY, FrontierMatrix, FrontierTrust, HANDOFF_META_KEY,
    INFERRED_PRIORITY, SliceHandoff, deserialize_lenient_handoff, deserialize_opt_string_or_first,
    deserialize_string_or_vec,
};
use super::policy::PriorityTier;
use super::service_registry::{
    EndpointMutability, EntityKind, ObservedServiceEndpoint, ServiceFingerprint,
    ServiceIdentityRecord, load_service_identities, match_and_rebind_rotated_services,
    register_service_identity, release_rebind_fence_for_host,
};

pub const FRONTIER_SINK_ENV_VAR: &str = crate::state_bridge::consts::ENV_FRONTIER_SINK;
pub const MAX_SINK_RECORDS_PER_CALL: usize = 500;
pub const DEFAULT_SINK_DIMENSIONS: &[&str] = &["state_and_identity", "dataflow_and_input"];

fn default_sink_trust() -> FrontierTrust {
    FrontierTrust::Inferred
}

fn deserialize_dims<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        Some(OneOrMany::One(s)) => vec![s],
        Some(OneOrMany::Many(v)) => v,
        None => Vec::new(),
    })
}

/// Typed sink record discriminator for multi-kind `$QIOQIO_FRONTIER_SINK` JSONL ingestion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkRecordKind {
    #[default]
    Surface,
    Evidence,
    Artifact,
    #[serde(alias = "handle")]
    Lease,
    #[serde(alias = "observed_endpoint")]
    ServiceIdentity,
    #[serde(alias = "alias", alias = "overlay")]
    AliasOverlay,
}

/// Canonical JSONL surface record accepted by `$QIOQIO_FRONTIER_SINK`, `M01` indexers, and `frontier_upsert`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontierSinkRecord {
    #[serde(alias = "surface", alias = "surface_key", alias = "target")]
    pub uri: String,
    #[serde(
        default,
        alias = "dimensions",
        alias = "dimension",
        deserialize_with = "deserialize_dims"
    )]
    pub dims: Vec<String>,
    #[serde(default = "default_sink_trust")]
    pub trust: FrontierTrust,
    #[serde(default)]
    pub priority: Option<f64>,
    #[serde(default, alias = "tier", skip_serializing_if = "Option::is_none")]
    pub priority_tier: Option<PriorityTier>,
    #[serde(
        default,
        alias = "ev",
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub linked_evidence_ids: Vec<String>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_artifact_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_lenient_handoff"
    )]
    pub handoff: Option<SliceHandoff>,
    #[serde(
        default,
        alias = "consultant",
        alias = "source_consultant",
        alias = "from_consultant",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_first"
    )]
    pub origin_consultant: Option<String>,
}

/// Typed real-time evidence JSONL line appended to `$QIOQIO_FRONTIER_SINK`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SinkEvidenceLine {
    pub key: String,
    #[serde(default)]
    pub kind: EvidenceKind,
    #[serde(default, alias = "target_surface")]
    pub target: Option<String>,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub spill_path: Option<String>,
    #[serde(default)]
    pub reopen_scope: ReopenScope,
    #[serde(default, alias = "progress")]
    pub progress_state: EvidenceProgressState,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub supersedes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<EvidenceProvenance>,
}

/// Typed real-time shared artifact registration line appended to `$QIOQIO_FRONTIER_SINK`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkArtifactLine {
    #[serde(alias = "kind")]
    pub artifact_kind: ArtifactKind,
    #[serde(alias = "path")]
    pub source_path: String,
    #[serde(default)]
    pub target_host: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

/// Typed real-time asset/tunnel lease registration line appended to `$QIOQIO_FRONTIER_SINK`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkLeaseLine {
    pub id: String,
    #[serde(default = "default_lease_kind_str")]
    pub kind: String,
    #[serde(default)]
    pub lease_kind: Option<AssetLeaseKind>,
    pub handle: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub local_listen_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AssetStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_reason: Option<String>,
    /// Optional upstream entity/host that originates this multi-hop lease channel.
    #[serde(default, alias = "via", alias = "pivot_host", skip_serializing_if = "Option::is_none")]
    pub from_entity: Option<String>,
}

/// Typed real-time service fingerprint / endpoint observation line appended to
/// `$QIOQIO_FRONTIER_SINK` for cross-round volatile endpoint rebinding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkServiceIdentityLine {
    #[serde(default)]
    pub service_id: Option<String>,
    #[serde(alias = "host", alias = "addr")]
    pub endpoint: String,
    #[serde(default)]
    pub open_ports: BTreeSet<u16>,
    #[serde(default, alias = "banner", alias = "sig")]
    pub banner_or_title_sig: Option<String>,
    #[serde(default)]
    pub mutability: Option<EndpointMutability>,
}

/// Typed append-only surface/carrier alias overlay line (`active_prefix` supersedes
/// `supersedes_prefix` without deleting or mutating historical ledger records).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkAliasOverlayLine {
    #[serde(alias = "active", alias = "new_prefix", alias = "into")]
    pub active_prefix: String,
    #[serde(alias = "supersedes", alias = "old_prefix", alias = "from")]
    pub supersedes_prefix: String,
    #[serde(default)]
    pub reason: Option<String>,
}

fn default_lease_kind_str() -> String {
    "other".to_owned()
}

/// Summary returned by incremental sink ingestion or batch `frontier_upsert`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierSinkReport {
    pub lines_scanned: usize,
    pub records_ingested: usize,
    pub malformed_skipped: usize,
    pub truncated_over_cap: usize,
    pub cells_created: usize,
    pub cells_updated: usize,
    #[serde(default)]
    pub rejected_incompatible: usize,
    #[serde(default)]
    pub evidence_recorded: usize,
    #[serde(default)]
    pub primitives_recorded: usize,
    #[serde(default)]
    pub cross_surface_primitives_recorded: usize,
    #[serde(default)]
    pub deliverables_recorded: usize,
    #[serde(default)]
    pub artifacts_committed: usize,
    #[serde(default)]
    pub verified_scripts_committed: usize,
    #[serde(default)]
    pub leases_registered: usize,
    #[serde(default)]
    pub services_rebound: usize,
    #[serde(default)]
    pub fences_released: usize,
    #[serde(default)]
    pub overlays_registered: usize,
    /// Formatted `m14_evidence` log summaries for evidence records ingested during this delta,
    /// allowing live parent-session streaming without waiting for worker slot exit.
    #[serde(default)]
    pub recorded_evidence_logs: Vec<String>,
}

impl FrontierSinkReport {
    /// Returns the total count of objective new discoveries (new surfaces, primitives,
    /// deliverables, live leases, verified artifacts, service rebinds, or alias overlays) used by
    /// momentum-driven escalation.
    pub fn objective_gains(&self) -> usize {
        self.cells_created
            .saturating_add(self.primitives_recorded)
            .saturating_add(self.deliverables_recorded)
            .saturating_add(self.leases_registered)
            .saturating_add(self.artifacts_committed)
            .saturating_add(self.services_rebound)
            .saturating_add(self.overlays_registered)
    }

    /// Returns the count of typed breakthrough signals (newly committed `VerifiedScript` with
    /// exit code 0, `Deliverable`, `InterestingPrimitive` with `CrossSurface` reopen scope, or
    /// active non-expired `AssetLeaseRecord`) qualifying for hot Focus slot continuation.
    pub fn breakthrough_signals(&self) -> usize {
        self.verified_scripts_committed
            .saturating_add(self.deliverables_recorded)
            .saturating_add(self.cross_surface_primitives_recorded)
            .saturating_add(self.leases_registered)
    }
}

/// Optional host execution context supplied to [`ingest_frontier_sink_delta_extended`] so
/// per-step real-time ingestion can validate script exit codes, commit shared read-only
/// artifacts, and track detached lease PIDs.
#[derive(Clone, Copy)]
pub struct SinkIngestContext<'a> {
    pub event_log: Option<&'a dyn EventLog>,
    pub artifacts_dir: Option<&'a Path>,
    pub work_dir: Option<&'a Path>,
    pub tool_exit_code: Option<i32>,
    pub lease_manager: Option<&'a DetachedLeaseManager>,
    pub converge_dimensions: bool,
    /// Optional provenance remote host inherited by hostless local artifacts/surfaces discovered
    /// during a probe targeting that single remote origin.
    pub default_target_host: Option<&'a str>,
}

impl Default for SinkIngestContext<'_> {
    fn default() -> Self {
        Self {
            event_log: None,
            artifacts_dir: None,
            work_dir: None,
            tool_exit_code: None,
            lease_manager: None,
            converge_dimensions: true,
            default_target_host: None,
        }
    }
}

fn default_priority_for_trust(trust: FrontierTrust) -> f64 {
    match trust {
        FrontierTrust::Confirmed => DEFAULT_PRIORITY,
        FrontierTrust::Inferred => INFERRED_PRIORITY,
        FrontierTrust::IsolatedNoise => DECOY_FLOOR,
    }
}

fn parse_bridge_trust(raw: &str) -> FrontierTrust {
    match raw.trim().to_ascii_lowercase().as_str() {
        "confirmed" | "high" | "verified" => FrontierTrust::Confirmed,
        "isolated_noise" | "decoy" | "low_confidence" | "noise" => FrontierTrust::IsolatedNoise,
        _ => FrontierTrust::Inferred,
    }
}

/// Shared ingestion core used by `$QIOQIO_FRONTIER_SINK`, `M01::seed_code_surfaces`, and
/// `frontier_upsert`. Converges dimensions cleanly into the 5 canonical orthogonal buckets.
pub async fn ingest_frontier_records(
    store: &dyn BlackboardStore,
    records: &[FrontierSinkRecord],
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<FrontierSinkReport> {
    ingest_frontier_records_with_mode(store, records, default_dims, evidence_event_id, author, true)
        .await
}

pub async fn ingest_frontier_records_with_mode(
    store: &dyn BlackboardStore,
    records: &[FrontierSinkRecord],
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
    converge_dimensions: bool,
) -> CoreResult<FrontierSinkReport> {
    let fallback_dims: &[&str] = if default_dims.is_empty() {
        DEFAULT_SINK_DIMENSIONS
    } else {
        default_dims
    };
    let mut report = FrontierSinkReport::default();

    for rec in records {
        if report.records_ingested >= MAX_SINK_RECORDS_PER_CALL {
            report.truncated_over_cap += 1;
            continue;
        }
        let uri = rec.uri.trim();
        if uri.is_empty() {
            report.malformed_skipped += 1;
            continue;
        }
        let dims: Vec<String> = {
            let cleaned: Vec<String> = rec
                .dims
                .iter()
                .map(|d| d.trim())
                .filter(|d| !d.is_empty())
                .map(str::to_owned)
                .collect();
            if cleaned.is_empty() {
                fallback_dims.iter().map(|&d| d.to_owned()).collect()
            } else {
                cleaned
            }
        };
        let prio = rec
            .priority_tier
            .map(PriorityTier::base_score)
            .or_else(|| {
                rec.priority
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .map(|p| p.clamp(DECOY_FLOOR, 2.0))
            })
            .unwrap_or_else(|| default_priority_for_trust(rec.trust));
        let mut linked: Vec<String> = rec
            .linked_evidence_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(arr) = rec
            .meta
            .as_ref()
            .and_then(|m| m.get("linked_evidence_ids"))
            .and_then(Value::as_array)
        {
            for item in arr.iter().filter_map(Value::as_str) {
                let t = item.trim();
                if !t.is_empty() && !linked.iter().any(|existing| existing == t) {
                    linked.push(t.to_owned());
                }
            }
        }
        let wait_cond: WaitCondition = rec
            .meta
            .as_ref()
            .and_then(|m| m.get("wait_condition"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(WaitCondition::None);

        let mut effective_meta = rec.meta.clone();
        if let Some(clean_handoff) = rec
            .handoff
            .as_ref()
            .map(SliceHandoff::sanitized)
            .filter(|h| !h.is_empty())
            && let Ok(hval) = serde_json::to_value(&clean_handoff)
            && let Some(map) = effective_meta
                .get_or_insert_with(|| json!({}))
                .as_object_mut()
        {
            map.insert(HANDOFF_META_KEY.to_owned(), hval);
        }

        for dim in &dims {
            if converge_dimensions {
                match FrontierMatrix::upsert_canonical_cell_with_tier(
                    store,
                    uri,
                    dim,
                    prio,
                    rec.priority_tier,
                    rec.trust,
                    evidence_event_id,
                    effective_meta.clone(),
                    &linked,
                    wait_cond.clone(),
                    author,
                )
                .await?
                {
                    Some((_, true)) => report.cells_created += 1,
                    Some((_, false)) => report.cells_updated += 1,
                    None => report.rejected_incompatible += 1,
                }
            } else {
                let (_, created) = FrontierMatrix::upsert_cell_with_tier(
                    store,
                    uri,
                    dim,
                    prio,
                    rec.priority_tier,
                    rec.trust,
                    evidence_event_id,
                    effective_meta.clone(),
                    author,
                )
                .await?;
                if created {
                    report.cells_created += 1;
                } else {
                    report.cells_updated += 1;
                }
            }
        }
        report.records_ingested += 1;
    }

    Ok(report)
}

/// Backward-compatible wrapper around [`ingest_frontier_sink_delta_extended`].
pub async fn ingest_frontier_sink_delta(
    store: &dyn BlackboardStore,
    sink_path: &Path,
    cursors: &StdMutex<HashMap<PathBuf, u64>>,
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<FrontierSinkReport> {
    ingest_frontier_sink_delta_extended(
        store,
        sink_path,
        cursors,
        default_dims,
        evidence_event_id,
        author,
        SinkIngestContext::default(),
    )
    .await
}

/// Incrementally reads newly appended JSONL lines from `sink_path` starting at the tracked byte
/// cursor, ingesting typed surface seeds, evidence records, shared read-only artifacts, and live
/// leases immediately after every tool call.
pub async fn ingest_frontier_sink_delta_extended(
    store: &dyn BlackboardStore,
    sink_path: &Path,
    cursors: &StdMutex<HashMap<PathBuf, u64>>,
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
    ingest_ctx: SinkIngestContext<'_>,
) -> CoreResult<FrontierSinkReport> {
    let Ok(meta) = std::fs::metadata(sink_path) else {
        return Ok(FrontierSinkReport::default());
    };
    let file_len = meta.len();
    let start_offset = {
        let g = cursors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = g.get(sink_path).copied().unwrap_or(0);
        if file_len < prev { 0 } else { prev }
    };
    if file_len <= start_offset {
        return Ok(FrontierSinkReport::default());
    }

    let mut file = match std::fs::File::open(sink_path) {
        Ok(f) => f,
        Err(_) => return Ok(FrontierSinkReport::default()),
    };
    if file.seek(SeekFrom::Start(start_offset)).is_err() {
        return Ok(FrontierSinkReport::default());
    }
    const MAX_DELTA_READ_BYTES: u64 = 4 * 1024 * 1024;
    let mut raw_buf = Vec::new();
    let _ = file.take(MAX_DELTA_READ_BYTES).read_to_end(&mut raw_buf);
    let read_capped = raw_buf.len() as u64 >= MAX_DELTA_READ_BYTES;
    let effective_end = if read_capped || start_offset.saturating_add(raw_buf.len() as u64) < file_len {
        raw_buf.iter().rposition(|&b| b == b'\n').map_or(0, |idx| idx + 1)
    } else if raw_buf.last() == Some(&b'\n') {
        raw_buf.len()
    } else {
        raw_buf.iter().rposition(|&b| b == b'\n').map_or(raw_buf.len(), |idx| idx + 1)
    };
    let next_cursor = start_offset.saturating_add(effective_end as u64);
    raw_buf.truncate(effective_end);
    {
        let mut g = cursors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.insert(sink_path.to_path_buf(), next_cursor);
    }

    let text = String::from_utf8_lossy(&raw_buf);
    let mut parsed_surfaces = Vec::new();
    let mut parsed_services: Vec<SinkServiceIdentityLine> = Vec::new();
    let mut batch_evidence_ids: Vec<String> = Vec::new();
    let mut report = FrontierSinkReport::default();
    let ev_fallback = evidence_event_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("sink-step");

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        report.lines_scanned += 1;
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            report.malformed_skipped += 1;
            continue;
        };
        let kind: SinkRecordKind = val
            .get("record_kind")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(SinkRecordKind::Surface);

        match kind {
            SinkRecordKind::Surface => match serde_json::from_value::<FrontierSinkRecord>(val) {
                Ok(rec) if !rec.uri.trim().is_empty() => {
                    if parsed_surfaces.len() < MAX_SINK_RECORDS_PER_CALL {
                        parsed_surfaces.push(rec);
                    } else {
                        report.truncated_over_cap += 1;
                    }
                }
                _ => report.malformed_skipped += 1,
            },
            SinkRecordKind::Evidence => match serde_json::from_value::<SinkEvidenceLine>(val) {
                Ok(ev_line) if !ev_line.key.trim().is_empty() => {
                    let effective_kind = ev_line
                        .progress_state
                        .effective_evidence_kind(ev_line.kind);
                    if let Ok(out) = record_evidence_with_provenance(
                        store,
                        ingest_ctx.event_log,
                        false,
                        EvidenceWriteInput {
                            kind: effective_kind,
                            key: ev_line.key,
                            target_surface: ev_line.target,
                            value: ev_line.value,
                            evidence_event_id: ev_fallback.to_owned(),
                            spill_path: ev_line.spill_path,
                            supersedes: ev_line.supersedes,
                            reopen_scope: ev_line.reopen_scope,
                            author: author.clone(),
                        },
                        ev_line.provenance,
                    )
                    .await
                    {
                        if !batch_evidence_ids.contains(&out.record.id) {
                            batch_evidence_ids.push(out.record.id.clone());
                        }
                        report.records_ingested += 1;
                        report.evidence_recorded += 1;
                        report
                            .recorded_evidence_logs
                            .push(format_evidence_log_line(&out.record));
                        match out.record.kind {
                            EvidenceKind::InterestingPrimitive => {
                                report.primitives_recorded += 1;
                                if out.record.reopen_scope == ReopenScope::CrossSurface {
                                    report.cross_surface_primitives_recorded += 1;
                                }
                            }
                            EvidenceKind::Deliverable => report.deliverables_recorded += 1,
                            EvidenceKind::VerifiedFact => {}
                        }
                    } else {
                        report.malformed_skipped += 1;
                    }
                }
                _ => report.malformed_skipped += 1,
            },
            SinkRecordKind::Artifact => match serde_json::from_value::<SinkArtifactLine>(val) {
                Ok(art) if !art.source_path.trim().is_empty() => {
                    if let Some(artifacts_dir) = ingest_ctx.artifacts_dir {
                        let raw_p = PathBuf::from(art.source_path.trim());
                        let resolved = if raw_p.is_relative() {
                            ingest_ctx
                                .work_dir
                                .map(|wd| wd.join(&raw_p))
                                .unwrap_or(raw_p)
                        } else {
                            raw_p
                        };
                        if commit_artifact_in_workdir(
                            store,
                            ingest_ctx.event_log,
                            artifacts_dir,
                            ingest_ctx.work_dir,
                            ArtifactCommitRequest {
                                kind: art.artifact_kind,
                                source_path: resolved,
                                target_host: art.target_host.or_else(|| {
                                    ingest_ctx.default_target_host.map(str::to_owned)
                                }),
                                label: art.label,
                                evidence_event_id: ev_fallback.to_owned(),
                                tool_exit_code: ingest_ctx.tool_exit_code,
                                supersedes: art.supersedes,
                                author: author.clone(),
                            },
                        )
                        .await
                        .is_ok()
                        {
                            report.records_ingested += 1;
                            report.artifacts_committed += 1;
                            if art.artifact_kind == ArtifactKind::VerifiedScript {
                                report.verified_scripts_committed += 1;
                            }
                        } else {
                            report.malformed_skipped += 1;
                        }
                    } else {
                        report.malformed_skipped += 1;
                    }
                }
                _ => report.malformed_skipped += 1,
            },
            SinkRecordKind::Lease => match serde_json::from_value::<SinkLeaseLine>(val) {
                Ok(lease)
                    if !lease.id.trim().is_empty() && lease.status == Some(AssetStatus::Stale) =>
                {
                    let reason = lease
                        .invalidated_reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("marked stale via frontier sink");
                    if mark_asset_stale(
                        store,
                        lease.id.trim(),
                        reason,
                        None,
                        Some(ev_fallback),
                        author,
                    )
                    .await
                    .is_ok()
                    {
                        report.records_ingested += 1;
                    } else {
                        report.malformed_skipped += 1;
                    }
                }
                Ok(lease) if !lease.id.trim().is_empty() && !lease.handle.trim().is_empty() => {
                    let typed_kind = lease
                        .lease_kind
                        .unwrap_or_else(|| AssetLeaseKind::from_kind_str(&lease.kind));
                    if let Some(pid) = lease.pid
                        && let Some(mgr) = ingest_ctx.lease_manager
                    {
                        mgr.track_external_pid(lease.id.clone(), pid);
                    }
                    let now = Utc::now();
                    let verify_cmd = lease
                        .verify_cmd
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(200).collect::<String>());
                    let notes = lease
                        .notes
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(200).collect::<String>());
                    let rec = AssetLeaseRecord {
                        id: lease.id,
                        kind: if lease.kind == "other" {
                            typed_kind.as_str().to_owned()
                        } else {
                            lease.kind
                        },
                        lease_kind: Some(typed_kind),
                        handle: lease.handle,
                        target: lease.target,
                        status: AssetStatus::Active,
                        pid: lease.pid,
                        local_listen_addr: lease.local_listen_addr,
                        evidence_event_id: Some(ev_fallback.to_owned()),
                        superseded_by: None,
                        invalidated_reason: None,
                        expires_at: lease.expires_at,
                        refresh_artifact_id: lease.refresh_artifact_id,
                        verify_cmd,
                        last_verified_at: Some(now),
                        notes,
                        ledger_version: 0,
                        updated_at: now,
                    };
                    let lease_is_healthy = !rec.is_expired_at(now);
                    if register_asset_lease_with_origin(
                        store,
                        rec,
                        lease.from_entity.as_deref(),
                        author,
                    )
                    .await
                    .is_ok()
                    {
                        report.records_ingested += 1;
                        if lease_is_healthy {
                            report.leases_registered += 1;
                        }
                    } else {
                        report.malformed_skipped += 1;
                    }
                }
                _ => report.malformed_skipped += 1,
            },
            SinkRecordKind::ServiceIdentity => {
                match serde_json::from_value::<SinkServiceIdentityLine>(val) {
                    Ok(svc_line) if !svc_line.endpoint.trim().is_empty() => {
                        parsed_services.push(svc_line);
                    }
                    _ => report.malformed_skipped += 1,
                }
            }
            SinkRecordKind::AliasOverlay => {
                match serde_json::from_value::<SinkAliasOverlayLine>(val) {
                    Ok(ov)
                        if !ov.active_prefix.trim().is_empty()
                            && !ov.supersedes_prefix.trim().is_empty() =>
                    {
                        if register_surface_alias_overlay(
                            store,
                            &ov.active_prefix,
                            &ov.supersedes_prefix,
                            ov.reason.as_deref(),
                            Some(ev_fallback),
                            author,
                        )
                        .await
                        .is_ok()
                        {
                            report.records_ingested += 1;
                            report.overlays_registered += 1;
                        } else {
                            report.malformed_skipped += 1;
                        }
                    }
                    _ => report.malformed_skipped += 1,
                }
            }
        }
    }

    if !parsed_services.is_empty() {
        let observed: Vec<ObservedServiceEndpoint> = parsed_services
            .iter()
            .map(|s| ObservedServiceEndpoint {
                endpoint: normalize_host_key(&s.endpoint),
                fingerprint: ServiceFingerprint {
                    open_ports: s.open_ports.clone(),
                    banner_or_title_sig: s.banner_or_title_sig.clone(),
                },
            })
            .collect();
        if let Ok(rebound) = match_and_rebind_rotated_services(store, &observed, author).await {
            report.services_rebound += rebound.len();
        }
        let existing_svcs = load_service_identities(store).await.unwrap_or_default();
        for svc_line in &parsed_services {
            let norm_ep = normalize_host_key(&svc_line.endpoint);
            if norm_ep.is_empty() {
                continue;
            }
            let already_tracked = existing_svcs
                .iter()
                .any(|s| normalize_host_key(&s.current_endpoint) == norm_ep);
            if !already_tracked {
                let svc_id = svc_line
                    .service_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("svc-{norm_ep}"));
                let _ = register_service_identity(
                    store,
                    ServiceIdentityRecord {
                        service_id: svc_id,
                        current_endpoint: norm_ep.clone(),
                        previous_endpoints: Vec::new(),
                        mutability: svc_line.mutability.unwrap_or(EndpointMutability::Volatile),
                        entity_kind: EntityKind::HostOrService,
                        aliases: Vec::new(),
                        fingerprint: ServiceFingerprint {
                            open_ports: svc_line.open_ports.clone(),
                            banner_or_title_sig: svc_line.banner_or_title_sig.clone(),
                        },
                        updated_at: Utc::now(),
                    },
                    author,
                )
                .await;
            }
            if let Ok(released) = release_rebind_fence_for_host(store, &norm_ep, author).await {
                report.fences_released += released;
            }
            report.records_ingested += 1;
        }
    }

    if !parsed_surfaces.is_empty() {
        let default_host_raw = ingest_ctx
            .default_target_host
            .map(str::trim)
            .filter(|h| !h.is_empty());
        if let Some(raw_host) = default_host_raw {
            let norm_host = normalize_host_key(raw_host);
            let aliases = ArtifactAliasIndex::load(store).await.unwrap_or_default();
            let mut known_remote_uris: Vec<String> = FrontierMatrix::load_all(store)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|c| extract_target_host(&c.surface_key).is_some())
                .map(|c| c.surface_key)
                .collect();
            for rec in &mut parsed_surfaces {
                if is_relative_service_route(&rec.uri) {
                    rec.uri = normalize_single_remote_relative_route(&rec.uri, raw_host);
                }
                if extract_target_host(&rec.uri).is_some() {
                    known_remote_uris.push(rec.uri.clone());
                }
            }
            let mut normalized = Vec::with_capacity(parsed_surfaces.len());
            for mut rec in parsed_surfaces {
                match resolve_bare_remote_surface_token(
                    &rec.uri,
                    raw_host,
                    &aliases,
                    ingest_ctx.work_dir,
                    &known_remote_uris,
                ) {
                    BareTokenResolution::SkipFragment => continue,
                    BareTokenResolution::Rewritten(rewritten) => {
                        rec.uri = rewritten;
                    }
                    BareTokenResolution::Keep => {
                        if !norm_host.is_empty()
                            && extract_target_host(&rec.uri).is_none()
                            && !is_relative_service_route(&rec.uri)
                        {
                            let needs_host = rec
                                .meta
                                .as_ref()
                                .and_then(Value::as_object)
                                .is_none_or(|m| {
                                    !m.contains_key("target_host") && !m.contains_key("origin_host")
                                });
                            if needs_host {
                                let obj = rec
                                    .meta
                                    .get_or_insert_with(|| json!({}))
                                    .as_object_mut();
                                if let Some(map) = obj {
                                    map.insert("origin_host".to_owned(), json!(norm_host));
                                }
                            }
                        }
                    }
                }
                normalized.push(rec);
            }
            parsed_surfaces = normalized;
        }
        if !batch_evidence_ids.is_empty() {
            for rec in &mut parsed_surfaces {
                for ev_id in &batch_evidence_ids {
                    if !rec.linked_evidence_ids.iter().any(|existing| existing == ev_id) {
                        rec.linked_evidence_ids.push(ev_id.clone());
                    }
                }
            }
        }
        let surf_rep = ingest_frontier_records_with_mode(
            store,
            &parsed_surfaces,
            default_dims,
            evidence_event_id,
            author,
            ingest_ctx.converge_dimensions,
        )
        .await?;
        report.records_ingested += surf_rep.records_ingested;
        report.malformed_skipped += surf_rep.malformed_skipped;
        report.truncated_over_cap += surf_rep.truncated_over_cap;
        report.cells_created += surf_rep.cells_created;
        report.cells_updated += surf_rep.cells_updated;
        report.rejected_incompatible += surf_rep.rejected_incompatible;
    }
    Ok(report)
}

/// Parses `frontier_upsert` tool arguments into one or more [`FrontierSinkRecord`] entries.
pub(crate) fn parse_frontier_upsert_args(args: &Value) -> CoreResult<Vec<FrontierSinkRecord>> {
    if let Some(raw_records) = args.get("records") {
        let parsed_val: Value = match raw_records {
            Value::String(s) => serde_json::from_str(s.trim()).map_err(|e| {
                CoreError::tool(
                    "frontier_upsert",
                    format!("invalid JSON string in 'records': {e}"),
                )
            })?,
            other => other.clone(),
        };
        let items: Vec<Value> = match parsed_val {
            Value::Array(arr) => arr,
            Value::Object(_) => vec![parsed_val],
            _ => {
                return Err(CoreError::tool(
                    "frontier_upsert",
                    "'records' must be a JSON array (or JSON-encoded array string) of objects",
                ));
            }
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let rec: FrontierSinkRecord = serde_json::from_value(item).map_err(|e| {
                CoreError::tool("frontier_upsert", format!("invalid record in 'records': {e}"))
            })?;
            out.push(rec);
        }
        if out.is_empty() {
            return Err(CoreError::tool(
                "frontier_upsert",
                "'records' array must not be empty",
            ));
        }
        return Ok(out);
    }
    let rec: FrontierSinkRecord = serde_json::from_value(args.clone()).map_err(|e| {
        CoreError::tool(
            "frontier_upsert",
            format!("expected 'uri' (or 'records' array): {e}"),
        )
    })?;
    Ok(vec![rec])
}

/// Zero-size bridge handle injected into `M01` exclusively when `M14` is mounted.
#[derive(Clone, Copy, Debug, Default)]
pub struct M14FrontierSinkHandle;

#[async_trait]
impl FrontierSinkHandle for M14FrontierSinkHandle {
    async fn ingest_records(
        &self,
        store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<BridgeSinkReport> {
        let converted: Vec<FrontierSinkRecord> = records
            .iter()
            .map(|r| FrontierSinkRecord {
                uri: r.uri.clone(),
                dims: r.dims.clone(),
                trust: parse_bridge_trust(&r.trust),
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: r.meta.clone(),
                ..Default::default()
            })
            .collect();
        let report = ingest_frontier_records(
            store,
            &converted,
            default_dims,
            evidence_event_id,
            author,
        )
        .await?;
        Ok(BridgeSinkReport {
            records_ingested: report.records_ingested,
            cells_created: report.cells_created,
            cells_updated: report.cells_updated,
        })
    }
}

/// Atomic structured tool exposed by `M14` for registering frontier surface nodes.
pub struct FrontierUpsertTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) surface_canonicalization: SurfaceCanonicalizationMode,
}

#[async_trait]
impl Tool for FrontierUpsertTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "uri".to_owned(),
            json!({
                "type": "string",
                "description": "Domain-agnostic surface URI or identifier (e.g. 'GET /api/export', 'Vault.sol::withdraw', 'tcp://172.18.0.2:8080')"
            }),
        );
        params.insert(
            "dims".to_owned(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional orthogonal aspects (converged into structure_and_surface|state_and_identity|dataflow_and_input|computation_and_transform|runtime_and_trace|dependency_and_pivot)"
            }),
        );
        params.insert(
            "trust".to_owned(),
            json!({
                "type": "string",
                "enum": ["confirmed", "inferred", "isolated_noise"],
                "description": "Confidence level (default: 'inferred'; only 'confirmed' blocks M07 stop gate)"
            }),
        );
        params.insert(
            "meta".to_owned(),
            json!({
                "type": "object",
                "description": "Optional structured metadata attached to the frontier cell"
            }),
        );
        params.insert(
            "records".to_owned(),
            json!({
                "type": "array",
                "items": { "type": "object" },
                "description": "Optional batch array of {uri, dims?, trust?, meta?} records"
            }),
        );
        let mut properties = serde_json::Map::new();
        for (k, v) in params {
            properties.insert(k, v);
        }
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert("properties".to_owned(), Value::Object(properties));
        ToolSpec::new(
            "frontier_upsert",
            "Register one or more domain-agnostic surfaces into M14 FrontierMatrix with explicit trust ('confirmed' | 'inferred' | 'isolated_noise').",
            schema,
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let records = parse_frontier_upsert_args(&args)?;
        if self.surface_canonicalization != SurfaceCanonicalizationMode::EndpointStructural {
            set_surface_canonicalization_mode(
                self.store.as_ref(),
                self.surface_canonicalization,
                &ctx.agent_id,
            )
            .await?;
        }
        let report = ingest_frontier_records(
            self.store.as_ref(),
            &records,
            DEFAULT_SINK_DIMENSIONS,
            None,
            &ctx.agent_id,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
    }
}
