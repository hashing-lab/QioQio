//! Asynchronous, version-guarded semantic ledger curation (`merge_cells`, `supersede_evidence`,
//! retirement audit records) and replayable audit event emission for `M14`.
//!
//! Design invariants:
//! - Zero extra LLM calls on the hot ingestion path: curations are emitted asynchronously by the
//!   periodic `Synthesizer` against a `snapshot_version` and rejected if a target record advanced
//!   after that snapshot (`ledger_version > snapshot_version`).
//! - Hard safety redlines: `EvidenceKind::Deliverable`, `Verified` cells, `InProgress` cells,
//!   `AssetLeaseRecord`, and `PriorInvocationRecord` are NEVER modified or superseded by AI
//!   curation. All mutations remain append-only / archival so `events.jsonl` and `blackboard.db`
//!   preserve full provenance.
//! - Honest disclosure: persisted [`LedgerCurationRecord`] entries are projected concisely to
//!   downstream cold workers for matching targets (and explicitly attributed to the synthesizer so
//!   live tool evidence can override an erroneous curation).

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, CoreResult, EventEnvelope, EventPayload, ExecutorKind, SessionState,
    fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::artifacts::{ArtifactStatus, set_artifact_status_with_author};
use super::carrier::{
    ArtifactAliasIndex, resolve_carrier_root, same_carrier_surface,
};
use super::coalesce::ShortToken;
use super::council_scoring::ConsultantOrigin;
use super::dimensions::{
    AnalysisAspect, WaitCondition, bump_ledger_version, extract_target_host, hosts_match,
    normalize_host_key,
};
use super::governance::{is_entry_stale, load_active_assets, load_prefix_damping_map};
use super::ledger::{
    EVIDENCE_KEY_PREFIX, EvidenceKind, EvidenceRecord, emit_m14_ledger_log, evidence_storage_key,
    load_active_evidence,
};
use super::matrix::{
    FrontierCell, FrontierCellState, FrontierMatrix, FrontierTrust, SliceHandoff,
    deserialize_lenient_handoff, deserialize_opt_string_or_first, deserialize_string_or_vec,
};
use super::reachability::{
    AccessEdge, ChannelFidelity, EdgeStatus, MAX_EDGE_CONSTRAINTS, ORIGIN_ENTITY_ID,
    access_edge_storage_key, compute_access_edge_id, is_loopback_host, normalize_entity_ref,
    upsert_access_edge,
};
use super::service_registry::{
    EndpointMutability, EntityAlias, EntityKind, ServiceFingerprint, ServiceIdentityRecord,
    load_service_identities, register_service_identity,
};
use super::policy::{
    ClosureOrigin, ClosureProofKind, FrontierScoringContext, MAX_CELL_REOPENS, PriorityTier,
    canonicalize_surface_key, check_duplicate_scope, normalize_surface_identity,
};

pub const CURATION_KEY_PREFIX: &str = "frontier/curation/";
pub const DEFERRED_ALT_ID_PREFIX: &str = "deferred-alt-";
pub const MAX_CURATION_REASON_CHARS: usize = usize::MAX;
pub const DEFAULT_SLICE_CURATION_LIMIT: usize = 4;
pub const MAX_MERGED_ALIASES_PER_CELL: usize = 16;
pub const MAX_RETAINED_DEFERRED_ALTERNATIVES: usize = 24;
pub const DEFAULT_DEEP_REPLAN_DEFERRED_ALTS_LIMIT: usize = 8;
pub const MAX_DEFERRED_ALTS_PER_TICK: usize = 6;

/// Typed actor attribution for ledger curation events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurationActor {
    #[default]
    FrontierSynthesizer,
}

impl CurationActor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FrontierSynthesizer => "frontier_synthesizer",
        }
    }
}

/// Strongly typed curation operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurationKind {
    MergeCells,
    SupersedeEvidence,
    RetireCells,
    RetireInvariant,
    ReprioritizeCells,
    ReopenCells,
    UpdateArtifactStatus,
    UpsertTopology,
    DeferredAlternative,
}

impl CurationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MergeCells => "merge_cells",
            Self::SupersedeEvidence => "supersede_evidence",
            Self::RetireCells => "retire_cells",
            Self::RetireInvariant => "retire_invariant",
            Self::ReprioritizeCells => "reprioritize_cells",
            Self::ReopenCells => "reopen_cells",
            Self::UpdateArtifactStatus => "update_artifact_status",
            Self::UpsertTopology => "upsert_topology",
            Self::DeferredAlternative => "deferred_alternative",
        }
    }
}

/// Synthesizer directive archiving a deliberately rejected or deferred sibling branch/hypothesis
/// so future `DeepReplan` rounds avoid re-proposing it unless new evidence invalidates the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredAlternativeSpec {
    #[serde(
        alias = "surface_or_hypothesis",
        alias = "surface",
        alias = "hypothesis",
        alias = "branch"
    )]
    pub label: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default, alias = "batch", skip_serializing_if = "Option::is_none")]
    pub batch_tag: Option<String>,
    #[serde(
        default,
        alias = "ev",
        alias = "ev_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub evidence_id: Option<String>,
}

/// Narrow Synthesizer (`DeepReplan`) directive to reopen a previously closed or circuit-broken
/// cell to test a strictly non-overlapping `required_new_scope` gap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReopenCellSpec {
    #[serde(alias = "target", alias = "uri")]
    pub surface: String,
    #[serde(default, alias = "dim")]
    pub dimension: Option<String>,
    /// Mandatory concrete, non-overlapping scope describing the untested gap to probe next.
    #[serde(alias = "new_scope", alias = "gap_scope")]
    pub required_new_scope: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default, alias = "ev", deserialize_with = "deserialize_string_or_vec")]
    pub linked_evidence_ids: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_lenient_handoff")]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_origin: Option<ConsultantOrigin>,
}

/// Narrow Synthesizer directive for upserting a non-lease logical reachability edge or registering
/// non-replacing entity aliases (capped per tick; per-edge idempotent upsert).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertTopologyEdgeSpec {
    #[serde(default, alias = "from", alias = "via")]
    pub from_entity: Option<String>,
    #[serde(alias = "to", alias = "target")]
    pub to_entity: String,
    #[serde(default = "default_topology_fidelity")]
    pub fidelity: ChannelFidelity,
    #[serde(default)]
    pub bidirectional: bool,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub constraint_keys: Vec<String>,
    #[serde(default)]
    pub status: Option<EdgeStatus>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

fn default_topology_fidelity() -> ChannelFidelity {
    ChannelFidelity::StatelessForward
}

/// Synthesizer directive updating the lifecycle status (`superseded` / `broken` / `active`) of
/// an indexed shared artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateArtifactStatusSpec {
    #[serde(alias = "artifact_id", alias = "artifact", alias = "ref")]
    pub artifact_ref: String,
    pub status: ArtifactStatus,
    #[serde(default)]
    pub reason: String,
}

/// Synthesizer directive requesting non-destructive priority tier adjustment on matching cells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReprioritizeCellSpec {
    #[serde(alias = "surface_or_prefix", alias = "uri", alias = "prefix")]
    pub surface: String,
    #[serde(default, alias = "dim", alias = "aspect")]
    pub dimension: Option<String>,
    #[serde(alias = "tier")]
    pub priority_tier: PriorityTier,
    #[serde(default)]
    pub reason: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_origin: Option<ConsultantOrigin>,
}

/// Synthesizer directive requesting semantic merge of a duplicate/alias cell into a canonical cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeCellSpec {
    #[serde(alias = "from", alias = "source", alias = "source_surface")]
    pub from_surface: String,
    #[serde(alias = "into", alias = "target", alias = "target_surface")]
    pub into_surface: String,
    #[serde(default, alias = "aspect")]
    pub dimension: Option<String>,
    #[serde(default)]
    pub reason: String,
}

/// Synthesizer directive requesting archival of a contradicted or duplicate non-deliverable fact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupersedeEvidenceSpec {
    #[serde(alias = "key", alias = "evidence_key")]
    pub old_key: String,
    #[serde(default, alias = "replaced_by")]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub reason: String,
}

/// Persisted audit record describing one applied curation mutation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerCurationRecord {
    pub id: String,
    pub kind: CurationKind,
    pub actor: CurationActor,
    pub snapshot_version: u64,
    pub applied_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    pub source_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_sub_anchors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_tried_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    pub reason: String,
    pub recorded_at: DateTime<Utc>,
}

/// Summary returned when applying a batch of semantic curation directives.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurationApplyReport {
    pub applied: usize,
    pub skipped_stale: usize,
    pub skipped_protected: usize,
    pub skipped_noop: usize,
    pub records: Vec<LedgerCurationRecord>,
}

fn clip_reason(raw: &str) -> String {
    let single: String = raw
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .collect();
    let trimmed = single.trim();
    if trimmed.is_empty() {
        return "synthesizer_curation".to_owned();
    }
    trimmed.to_owned()
}

fn curation_storage_key(id: &str) -> String {
    if id.starts_with(CURATION_KEY_PREFIX) {
        id.to_owned()
    } else {
        format!("{CURATION_KEY_PREFIX}{id}")
    }
}

fn trust_rank(t: FrontierTrust) -> u8 {
    match t {
        FrontierTrust::IsolatedNoise => 0,
        FrontierTrust::Inferred => 1,
        FrontierTrust::Confirmed => 2,
    }
}

/// Extracts deduped `merged_aliases` recorded on a [`FrontierCell`] by semantic curation.
pub fn cell_merged_aliases(cell: &FrontierCell) -> Vec<String> {
    let Some(arr) = cell
        .meta
        .as_ref()
        .and_then(|m| m.get("merged_aliases"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in arr {
        if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
            && !out.iter().any(|existing: &String| existing == s)
        {
            out.push(s.to_owned());
        }
    }
    out
}

fn append_merged_alias(cell: &mut FrontierCell, alias: &str) {
    let trimmed = alias.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&cell.surface_key) {
        return;
    }
    let mut existing = cell_merged_aliases(cell);
    if existing.iter().any(|a| a.eq_ignore_ascii_case(trimmed)) {
        return;
    }
    existing.push(trimmed.to_owned());
    if existing.len() > MAX_MERGED_ALIASES_PER_CELL {
        let drop = existing.len() - MAX_MERGED_ALIASES_PER_CELL;
        existing.drain(0..drop);
    }
    let map = match cell.meta.as_mut() {
        Some(Value::Object(m)) => m,
        _ => {
            cell.meta = Some(Value::Object(Map::new()));
            match cell.meta.as_mut() {
                Some(Value::Object(m)) => m,
                _ => return,
            }
        }
    };
    map.insert(
        "merged_aliases".to_owned(),
        Value::Array(existing.into_iter().map(Value::String).collect()),
    );
}

async fn persist_curation_record(
    store: &dyn BlackboardStore,
    record: &LedgerCurationRecord,
    author: &AgentId,
) -> CoreResult<()> {
    let entry = BlackboardEntry::new(
        curation_storage_key(&record.id),
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(record)?,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(())
}

/// Applies version-guarded `merge_cells` directives, migrating `sub_anchors`, `intent_tags`,
/// `tried_scopes`, `linked_evidence_ids`, and `merged_aliases` into the destination cell and
/// closing the source cell as `HardClosed { evidence_event_id: "merged_into:<dest>" }`.
pub async fn merge_frontier_cells_versioned(
    store: &dyn BlackboardStore,
    merges: &[MergeCellSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if merges.is_empty() {
        return Ok(report);
    }
    let aliases = ArtifactAliasIndex::load(store).await?;

    for spec in merges {
        let from_raw = spec.from_surface.trim();
        let into_raw = spec.into_surface.trim();
        if from_raw.is_empty() || into_raw.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let from_root = resolve_carrier_root(from_raw, &aliases);
        let into_root = resolve_carrier_root(into_raw, &aliases);
        if from_root.canonical_surface.is_empty() || into_root.canonical_surface.is_empty() {
            report.skipped_noop += 1;
            continue;
        }

        let target_dim_filter = spec
            .dimension
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| AnalysisAspect::from_raw(d).0);

        let all_cells = FrontierMatrix::load_all(store).await?;
        let matched_sources: Vec<FrontierCell> = all_cells
            .iter()
            .filter(|c| {
                let surface_match = c.surface_key.eq_ignore_ascii_case(from_raw)
                    || same_carrier_surface(&c.surface_key, from_raw, &aliases);
                if !surface_match {
                    return false;
                }
                if let Some(dim) = target_dim_filter {
                    let c_dim = c
                        .canonical_dimension
                        .unwrap_or_else(|| AnalysisAspect::from_raw(&c.dimension).0);
                    if c_dim != dim {
                        return false;
                    }
                }
                // Never merge a cell into itself.
                !c.surface_key.eq_ignore_ascii_case(&into_root.canonical_surface)
            })
            .cloned()
            .collect();

        if matched_sources.is_empty() {
            report.skipped_noop += 1;
            continue;
        }

        for mut src in matched_sources {
            if matches!(
                src.state,
                FrontierCellState::Verified { .. } | FrontierCellState::InProgress { .. }
            ) {
                report.skipped_protected += 1;
                continue;
            }
            if matches!(src.state, FrontierCellState::HardClosed { .. }) {
                report.skipped_noop += 1;
                continue;
            }
            if src.ledger_version > snapshot_version {
                report.skipped_stale += 1;
                continue;
            }

            let src_aspect = src
                .canonical_dimension
                .unwrap_or_else(|| AnalysisAspect::from_raw(&src.dimension).0);

            // Find an existing destination cell matching `into_root` and `src_aspect`, or create one.
            let latest_cells = FrontierMatrix::load_all(store).await?;
            let existing_dest = latest_cells.into_iter().find(|c| {
                c.cell_key != src.cell_key
                    && !matches!(c.state, FrontierCellState::HardClosed { .. })
                    && same_carrier_surface(&c.surface_key, &into_root.canonical_surface, &aliases)
                    && c.canonical_dimension
                        .unwrap_or_else(|| AnalysisAspect::from_raw(&c.dimension).0)
                        == src_aspect
            });

            let mut dest = match existing_dest {
                Some(d) => d,
                None => {
                    let Some((created, _)) = FrontierMatrix::upsert_canonical_cell(
                        store,
                        &into_root.canonical_surface,
                        src_aspect.as_str(),
                        src.base_priority,
                        src.trust,
                        src.evidence_event_id.as_deref(),
                        src.meta.clone(),
                        &[],
                        WaitCondition::None,
                        author,
                    )
                    .await?
                    else {
                        report.skipped_noop += 1;
                        continue;
                    };
                    created
                }
            };

            if dest.cell_key == src.cell_key {
                report.skipped_noop += 1;
                continue;
            }

            // Migrate structured state from `src` into `dest`.
            let mut migrated_anchors = Vec::new();
            for anchor in src
                .sub_anchors
                .iter()
                .chain(from_root.sub_anchor.iter())
                .chain(into_root.sub_anchor.iter())
            {
                if dest.sub_anchors.insert(anchor.clone()) {
                    migrated_anchors.push(anchor.as_str().to_owned());
                }
            }
            for tag in &src.intent_tags {
                dest.intent_tags.insert(tag.clone());
            }
            for ev_id in &src.linked_evidence_ids {
                dest.linked_evidence_ids.insert(ev_id.clone());
            }
            let mut migrated_scopes = Vec::new();
            for rec in &src.tried_scopes {
                if !dest
                    .tried_scopes
                    .iter()
                    .any(|existing| existing.scope_key == rec.scope_key)
                {
                    dest.tried_scopes.push(rec.clone());
                    migrated_scopes.push(rec.scope_key.clone());
                }
            }
            if dest.priority_tier.is_none() && src.priority_tier.is_some() {
                dest.priority_tier = src.priority_tier;
            }
            if dest.handoff().is_none()
                && let Some(src_handoff) = src.handoff()
            {
                dest.set_handoff(&src_handoff);
            }
            if dest.origin_consultant().is_none()
                && let Some(src_origin) = src.origin_consultant()
            {
                dest.set_origin_consultant(&src_origin);
            }
            if trust_rank(src.effective_trust()) > trust_rank(dest.effective_trust()) {
                dest.trust = src.effective_trust();
                dest.is_decoy_candidate = dest.trust == FrontierTrust::IsolatedNoise;
            }
            append_merged_alias(&mut dest, &src.surface_key);
            if !from_raw.eq_ignore_ascii_case(&src.surface_key) {
                append_merged_alias(&mut dest, from_raw);
            }

            // Reopen a decayed `ScopedTried` destination when merge brings genuinely new anchors.
            let mut reopened_now = false;
            if !migrated_anchors.is_empty()
                && let FrontierCellState::ScopedTried { scopes, .. } = &dest.state
            {
                let mut prior_scopes: BTreeSet<String> = scopes.clone();
                for rec in &dest.tried_scopes {
                    prior_scopes.insert(rec.scope_key.clone());
                }
                let reason = format!("merged_alias:{}", src.surface_key);
                dest.state = FrontierCellState::ReopenCandidate {
                    reason: reason.clone(),
                    prior_scopes,
                };
                dest.reopen_reason = Some(reason);
                dest.zero_gain_streak = 0;
                dest.consecutive_scoped_strikes = 0;
                dest.circuit_broken = false;
                dest.circuit_break_reason = None;
                reopened_now = true;
            }

            let now = Utc::now();
            let applied_version = bump_ledger_version(store, author).await?;
            if reopened_now {
                dest.reopened_at_version = applied_version;
            }
            dest.ledger_version = applied_version;
            dest.updated_at = now;
            FrontierMatrix::write_cell(store, &dest, author).await?;

            let merge_marker = format!("merged_into:{}", dest.surface_key);
            src.state = FrontierCellState::HardClosed {
                evidence_event_id: merge_marker.clone(),
            };
            src.closure_proof = ClosureProofKind::StructuralAbsence;
            src.closure_origin = ClosureOrigin::MergeAlias;
            src.closed_at_version = applied_version;
            src.evidence_event_id = Some(merge_marker);
            src.ledger_version = applied_version;
            src.updated_at = now;
            FrontierMatrix::write_cell(store, &src, author).await?;

            let target_host = extract_target_host(&dest.surface_key)
                .or_else(|| into_root.matched_artifact_host.clone())
                .or_else(|| from_root.matched_artifact_host.clone());
            let hash = fnv1a_hex(
                format!(
                    "merge\0{}\0{}\0{applied_version}",
                    src.cell_key, dest.cell_key
                )
                .as_bytes(),
            );
            let record = LedgerCurationRecord {
                id: format!("cur-merge-v{applied_version}-{}", &hash[..8]),
                kind: CurationKind::MergeCells,
                actor: CurationActor::FrontierSynthesizer,
                snapshot_version,
                applied_version,
                target_surface: Some(dest.surface_key.clone()),
                target_host,
                source_key: format!("{} ({})", src.surface_key, src.dimension),
                destination_key: Some(format!("{} ({})", dest.surface_key, dest.dimension)),
                migrated_sub_anchors: migrated_anchors,
                migrated_tried_scopes: migrated_scopes,
                batch_tag: None,
                evidence_id: None,
                reason: clip_reason(&spec.reason),
                recorded_at: now,
            };
            persist_curation_record(store, &record, author).await?;
            report.records.push(record);
            report.applied += 1;
        }
    }

    Ok(report)
}

/// Applies version-guarded `supersede_evidence` directives, archiving contradicted/duplicate
/// `VerifiedFact` / `InterestingPrimitive` entries while strictly forbidding superseding any
/// `EvidenceKind::Deliverable`.
pub async fn supersede_evidence_versioned(
    store: &dyn BlackboardStore,
    specs: &[SupersedeEvidenceSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }

    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(EVIDENCE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;

    for spec in specs {
        let needle = spec.old_key.trim();
        if needle.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let canon_storage = evidence_storage_key(needle);
        let mut matched = None;
        for entry in &entries {
            if is_entry_stale(entry) {
                continue;
            }
            let Ok(rec) = serde_json::from_value::<EvidenceRecord>(entry.value.clone()) else {
                continue;
            };
            if !rec.status.eq_ignore_ascii_case("active") {
                continue;
            }
            if rec.key == needle
                || rec.id == needle
                || entry.key == needle
                || entry.key == canon_storage
            {
                matched = Some((entry.key.clone(), rec));
                break;
            }
        }

        let Some((storage_key, mut rec)) = matched else {
            report.skipped_noop += 1;
            continue;
        };

        // Hard safety redline: Deliverables can NEVER be superseded or hidden by AI curation.
        if rec.kind == EvidenceKind::Deliverable {
            report.skipped_protected += 1;
            continue;
        }

        if rec.ledger_version > snapshot_version {
            report.skipped_stale += 1;
            continue;
        }

        let now = Utc::now();
        let applied_version = bump_ledger_version(store, author).await?;
        rec.status = "superseded".to_owned();
        rec.ledger_version = applied_version;
        let replaced_by = spec
            .superseded_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut archived_val = serde_json::to_value(&rec)?;
        if let Value::Object(ref mut map) = archived_val {
            map.insert("curated_by".to_owned(), json!(CurationActor::FrontierSynthesizer.as_str()));
            map.insert("curation_reason".to_owned(), json!(clip_reason(&spec.reason)));
            if let Some(ref rep) = replaced_by {
                map.insert("superseded_by".to_owned(), json!(rep));
            }
        }
        let archived_entry = BlackboardEntry::new(
            storage_key,
            BlackboardLayer::Archive,
            BlackboardEntryKind::Fact,
            archived_val,
            author.clone(),
        );
        store.write(archived_entry).await?;

        let hash = fnv1a_hex(format!("supersede\0{}\0{applied_version}", rec.key).as_bytes());
        let record = LedgerCurationRecord {
            id: format!("cur-sup-v{applied_version}-{}", &hash[..8]),
            kind: CurationKind::SupersedeEvidence,
            actor: CurationActor::FrontierSynthesizer,
            snapshot_version,
            applied_version,
            target_surface: rec.target_surface.clone(),
            target_host: rec.target_host.clone(),
            source_key: rec.key.clone(),
            destination_key: replaced_by,
            migrated_sub_anchors: Vec::new(),
            migrated_tried_scopes: Vec::new(),
            batch_tag: None,
            evidence_id: None,
            reason: clip_reason(&spec.reason),
            recorded_at: now,
        };
        persist_curation_record(store, &record, author).await?;
        report.records.push(record);
        report.applied += 1;
    }

    Ok(report)
}

fn extract_normalized_path(surface_key: &str) -> Option<String> {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = match trimmed.split_once(' ') {
        Some((head, rest))
            if !head.is_empty()
                && head.bytes().all(|b| b.is_ascii_uppercase())
                && (rest.trim_start().starts_with('/') || rest.contains("://")) =>
        {
            rest.trim_start()
        }
        _ => trimmed,
    };
    let no_query = body.split(['?', '#']).next().unwrap_or(body);
    let path_part = if let Some((_, after_scheme)) = no_query.split_once("://") {
        match after_scheme.split_once('/') {
            Some((_, tail)) => format!("/{tail}"),
            None => "/".to_owned(),
        }
    } else if no_query.starts_with('/') {
        no_query.to_owned()
    } else {
        return None;
    };
    let clean = path_part.trim_end_matches('/');
    if clean.is_empty() {
        Some("/".to_owned())
    } else {
        Some(clean.to_ascii_lowercase())
    }
}

/// Returns `true` when `child_surface` is on the same host/origin as `parent_surface` and its
/// normalized path strictly starts with `<parent_path>/` (never cascading from bare `"/"`).
fn is_strict_path_descendant(parent_surface: &str, child_surface: &str) -> bool {
    let parent_host = extract_target_host(parent_surface);
    let child_host = extract_target_host(child_surface);
    let same_origin = match (parent_host.as_deref(), child_host.as_deref()) {
        (Some(ph), Some(ch)) => hosts_match(ph, ch),
        (None, None) => true,
        _ => false,
    };
    if !same_origin {
        return false;
    }
    let Some(parent_path) = extract_normalized_path(parent_surface) else {
        return false;
    };
    let Some(child_path) = extract_normalized_path(child_surface) else {
        return false;
    };
    if parent_path == "/" || parent_path.is_empty() {
        return false;
    }
    child_path.len() > parent_path.len()
        && child_path.starts_with(&parent_path)
        && child_path.as_bytes()[parent_path.len()] == b'/'
}

/// Applies Synthesizer `update_artifact_status` directives to mark obsolete or broken shared
/// artifacts as [`ArtifactStatus::Superseded`] or [`ArtifactStatus::Broken`].
pub async fn update_artifact_status_versioned(
    store: &dyn BlackboardStore,
    specs: &[UpdateArtifactStatusSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }
    let now = Utc::now();
    for spec in specs {
        let needle = spec.artifact_ref.trim();
        if needle.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let updated = set_artifact_status_with_author(store, needle, spec.status, Some(author))
            .await?;
        if updated.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        for rec in updated {
            let applied_version = bump_ledger_version(store, author).await?;
            let hash = fnv1a_hex(
                format!(
                    "artifact_status\0{}\0{}\0{applied_version}",
                    rec.artifact_id,
                    spec.status.as_str()
                )
                .as_bytes(),
            );
            let cur_rec = LedgerCurationRecord {
                id: format!("cur-art-v{applied_version}-{}", &hash[..8]),
                kind: CurationKind::UpdateArtifactStatus,
                actor: CurationActor::FrontierSynthesizer,
                snapshot_version,
                applied_version,
                target_surface: None,
                target_host: rec.target_host.clone(),
                source_key: rec.artifact_id,
                destination_key: Some(spec.status.as_str().to_owned()),
                migrated_sub_anchors: Vec::new(),
                migrated_tried_scopes: Vec::new(),
                batch_tag: None,
                evidence_id: None,
                reason: clip_reason(&spec.reason),
                recorded_at: now,
            };
            persist_curation_record(store, &cur_rec, author).await?;
            report.records.push(cur_rec);
            report.applied += 1;
        }
    }
    Ok(report)
}

pub const MAX_SYNTH_TOPOLOGY_EDGES_PER_TICK: usize = 4;

/// Applies version-guarded, per-edge idempotent `topology_edges` directives from the Synthesizer
/// (capped at [`MAX_SYNTH_TOPOLOGY_EDGES_PER_TICK`]). Never overwrites the whole graph or mutates
/// lease-backed edges owned by live [`AssetLeaseRecord`] entries.
pub async fn upsert_topology_edges_versioned(
    store: &dyn BlackboardStore,
    specs: &[UpsertTopologyEdgeSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }
    let existing_svcs = load_service_identities(store).await.unwrap_or_default();
    let now = Utc::now();

    for spec in specs.iter().take(MAX_SYNTH_TOPOLOGY_EDGES_PER_TICK) {
        let to_norm = normalize_entity_ref(&spec.to_entity);
        if to_norm.is_empty() || to_norm == ORIGIN_ENTITY_ID || is_loopback_host(&to_norm) {
            report.skipped_noop += 1;
            continue;
        }
        let from_norm = spec
            .from_entity
            .as_deref()
            .map(normalize_entity_ref)
            .filter(|f| !f.is_empty() && f != &to_norm)
            .unwrap_or_else(|| ORIGIN_ENTITY_ID.to_owned());
        let edge_id = compute_access_edge_id(&from_norm, &to_norm, spec.fidelity, None);
        let key = access_edge_storage_key(&edge_id);
        let desired_status = spec.status.unwrap_or(EdgeStatus::Active);

        // Optimistic version guard on existing edge mutations (prevent stale snapshot overwrite).
        if let Some(existing_entry) = store.read(&key).await?
            && let Ok(existing_edge) = serde_json::from_value::<AccessEdge>(existing_entry.value)
        {
            if existing_edge.lease_id.is_some() {
                report.skipped_protected += 1;
                continue;
            }
            if existing_edge.ledger_version > snapshot_version
                && desired_status != EdgeStatus::Active
            {
                report.skipped_stale += 1;
                continue;
            }
        }

        let constraint_keys: Vec<ShortToken> = spec
            .constraint_keys
            .iter()
            .filter_map(|raw| ShortToken::from_trimmed(raw))
            .take(MAX_EDGE_CONSTRAINTS)
            .collect();
        let saved = upsert_access_edge(
            store,
            AccessEdge {
                edge_id: edge_id.clone(),
                from_entity: from_norm.clone(),
                to_entity: to_norm.clone(),
                fidelity: spec.fidelity,
                lease_id: None,
                bidirectional: spec.bidirectional,
                constraint_keys,
                status: desired_status,
                ledger_version: 0,
                updated_at: now,
            },
            author,
        )
        .await?;

        // Optionally attach non-loopback, non-replacing aliases onto the target ServiceIdentityRecord.
        let clean_aliases: Vec<String> = spec
            .aliases
            .iter()
            .map(|a| normalize_host_key(a))
            .filter(|a| !a.is_empty() && !is_loopback_host(a) && !hosts_match(a, &to_norm))
            .collect();
        if !clean_aliases.is_empty() {
            let mut svc = existing_svcs
                .iter()
                .find(|s| hosts_match(&normalize_host_key(&s.current_endpoint), &to_norm))
                .cloned()
                .unwrap_or_else(|| ServiceIdentityRecord {
                    service_id: format!("svc-{to_norm}"),
                    current_endpoint: to_norm.clone(),
                    previous_endpoints: Vec::new(),
                    mutability: EndpointMutability::Volatile,
                    entity_kind: EntityKind::HostOrService,
                    aliases: Vec::new(),
                    fingerprint: ServiceFingerprint::default(),
                    updated_at: now,
                });
            let mut changed = false;
            for alias in clean_aliases {
                if !svc
                    .aliases
                    .iter()
                    .any(|a| hosts_match(&normalize_host_key(&a.value), &alias))
                {
                    svc.aliases.push(EntityAlias {
                        value: alias,
                        volatile: false,
                    });
                    changed = true;
                }
            }
            if changed {
                svc.updated_at = now;
                let _ = register_service_identity(store, svc, author).await;
            }
        }

        let cur_rec = LedgerCurationRecord {
            id: format!(
                "cur-{}",
                fnv1a_hex(format!("upsert_topology:{edge_id}:{}", saved.ledger_version).as_bytes())
            ),
            kind: CurationKind::UpsertTopology,
            actor: CurationActor::FrontierSynthesizer,
            snapshot_version,
            applied_version: saved.ledger_version,
            target_surface: None,
            target_host: Some(to_norm),
            source_key: from_norm,
            destination_key: Some(edge_id),
            migrated_sub_anchors: Vec::new(),
            migrated_tried_scopes: Vec::new(),
            batch_tag: None,
            evidence_id: None,
            reason: clip_reason(&spec.reason),
            recorded_at: now,
        };
        persist_curation_record(store, &cur_rec, author).await?;
        report.records.push(cur_rec);
        report.applied += 1;
    }
    Ok(report)
}

/// Applies version-guarded non-destructive `reprioritize_cells` directives, updating
/// [`PriorityTier`] on matching frontier cells while protecting `Verified`, `HardClosed`, and
/// `InProgress` cells and rejecting stale updates (`cell.ledger_version > snapshot_version`).
///
/// When soft-demoting to `PriorityTier::Low` or `PriorityTier::Deferred`, strict path descendants
/// (`<parent_path>/...` on the same host/origin) undergo a **guarded prefix cascade** that enforces
/// 3 safety guardrails:
/// 1. Already probed only (`ScopedTried` / `EnvError` or linked `VerifiedFact`; pure `Uncovered`
///    cells are strictly preserved untouched);
/// 2. Breakthrough & active protection (never cascades onto `Verified`, `HardClosed`, `InProgress`,
///    `ReopenCandidate`, cells with `created_at_version >= breakthrough_version`, or cells linked
///    to active `InterestingPrimitive`/`Deliverable` evidence);
/// 3. Soft demotion only (strictly downward tier transitions).
pub async fn reprioritize_frontier_cells_versioned(
    store: &dyn BlackboardStore,
    specs: &[ReprioritizeCellSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }
    let aliases = ArtifactAliasIndex::load(store).await?;
    let active_evidence = load_active_evidence(store).await.unwrap_or_default();
    let active_assets = load_active_assets(store).await.unwrap_or_default();
    let prefix_map = load_prefix_damping_map(store).await.unwrap_or_default();

    for spec in specs {
        let raw_sel = spec.surface.trim();
        if raw_sel.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let canon_sel = canonicalize_surface_key(raw_sel);
        let norm_sel = normalize_surface_identity(raw_sel);
        let allow_prefix = raw_sel.len() >= 4 && norm_sel != "/";
        let is_soft_demotion = matches!(
            spec.priority_tier,
            PriorityTier::Low | PriorityTier::Deferred
        );
        let target_dim_filter = spec
            .dimension
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let cells = FrontierMatrix::load_all(store).await?;
        let scoring_ctx = FrontierScoringContext::build(
            &cells,
            &active_evidence,
            &active_assets,
            &prefix_map,
            snapshot_version,
        );
        let mut matched_any = false;
        let now = Utc::now();

        for mut cell in cells {
            if let Some(dim) = target_dim_filter {
                let exact_dim = cell.dimension.eq_ignore_ascii_case(dim);
                let canon_match = cell.canonical_dimension.is_some_and(|cd| {
                    cd == AnalysisAspect::from_raw(dim).0
                        && cell.dimension.eq_ignore_ascii_case(cd.as_str())
                });
                if !exact_dim && !canon_match {
                    continue;
                }
            }
            let cell_norm = normalize_surface_identity(&cell.surface_key);
            let exact = cell.surface_key == raw_sel
                || cell.surface_key == canon_sel
                || cell_norm == norm_sel
                || same_carrier_surface(&cell.surface_key, raw_sel, &aliases);
            let is_guarded_cascade =
                !exact && is_soft_demotion && is_strict_path_descendant(raw_sel, &cell.surface_key);
            let non_demotion_prefix = !exact
                && !is_soft_demotion
                && allow_prefix
                && (cell.surface_key.starts_with(raw_sel)
                    || cell.surface_key.starts_with(&canon_sel)
                    || cell_norm.starts_with(&norm_sel));
            if !exact && !is_guarded_cascade && !non_demotion_prefix {
                continue;
            }
            matched_any = true;

            if is_guarded_cascade {
                // Guardrail 2: Breakthrough & active protection.
                if matches!(
                    cell.state,
                    FrontierCellState::Verified { .. }
                        | FrontierCellState::HardClosed { .. }
                        | FrontierCellState::InProgress { .. }
                        | FrontierCellState::ReopenCandidate { .. }
                ) {
                    report.skipped_protected += 1;
                    continue;
                }
                if scoring_ctx.breakthrough_version > 0
                    && cell.created_at_version >= scoring_ctx.breakthrough_version
                {
                    report.skipped_protected += 1;
                    continue;
                }
                let has_breakthrough_evidence = cell.linked_evidence_ids.iter().any(|ev_id| {
                    scoring_ctx.lookup_evidence(ev_id).is_some_and(|rec| {
                        matches!(
                            rec.kind,
                            EvidenceKind::InterestingPrimitive | EvidenceKind::Deliverable
                        )
                    })
                });
                if has_breakthrough_evidence {
                    report.skipped_protected += 1;
                    continue;
                }

                // Guardrail 1: Already probed only (pure Uncovered cells strictly preserved).
                let has_verified_fact_link = cell.linked_evidence_ids.iter().any(|ev_id| {
                    scoring_ctx
                        .lookup_evidence(ev_id)
                        .is_some_and(|rec| rec.kind == EvidenceKind::VerifiedFact)
                });
                let already_probed = matches!(
                    cell.state,
                    FrontierCellState::ScopedTried { .. } | FrontierCellState::EnvError { .. }
                ) || has_verified_fact_link;
                if !already_probed {
                    report.skipped_protected += 1;
                    continue;
                }

                // Guardrail 3: Soft demotion only & strictly downward transition.
                let current_tier = cell.priority_tier.unwrap_or(PriorityTier::Normal);
                if current_tier <= spec.priority_tier {
                    report.skipped_noop += 1;
                    continue;
                }
            } else if matches!(
                cell.state,
                FrontierCellState::Verified { .. }
                    | FrontierCellState::HardClosed { .. }
                    | FrontierCellState::InProgress { .. }
            ) {
                report.skipped_protected += 1;
                continue;
            }
            if cell.ledger_version > snapshot_version {
                report.skipped_stale += 1;
                continue;
            }
            let clean_handoff = spec
                .handoff
                .as_ref()
                .map(SliceHandoff::sanitized)
                .filter(|h| !h.is_empty());
            let handoff_changed = clean_handoff.is_some() && cell.handoff() != clean_handoff;
            let promotes_origin = matches!(spec.priority_tier, PriorityTier::High | PriorityTier::Critical)
                && spec.resolved_origin.is_some()
                && cell.origin_consultant() != spec.resolved_origin;
            if cell.priority_tier == Some(spec.priority_tier)
                && !handoff_changed
                && !promotes_origin
            {
                report.skipped_noop += 1;
                continue;
            }

            cell.priority_tier = Some(spec.priority_tier);
            cell.base_priority = spec.priority_tier.base_score();
            if spec.priority_tier == PriorityTier::Deferred {
                cell.active_boosts.clear();
            }
            if let Some(ref h) = clean_handoff {
                cell.set_handoff(h);
            }
            if promotes_origin
                && let Some(ref origin) = spec.resolved_origin
            {
                cell.set_origin_consultant(origin);
            }
            let applied_version = bump_ledger_version(store, author).await?;
            cell.ledger_version = applied_version;
            cell.updated_at = now;
            FrontierMatrix::write_cell(store, &cell, author).await?;

            let hash = fnv1a_hex(
                format!(
                    "reprioritize\0{}\0{}\0{applied_version}",
                    cell.cell_key,
                    spec.priority_tier.as_str()
                )
                .as_bytes(),
            );
            let record = LedgerCurationRecord {
                id: format!("cur-reprio-v{applied_version}-{}", &hash[..8]),
                kind: CurationKind::ReprioritizeCells,
                actor: CurationActor::FrontierSynthesizer,
                snapshot_version,
                applied_version,
                target_surface: Some(cell.surface_key.clone()),
                target_host: extract_target_host(&cell.surface_key),
                source_key: format!("{} ({})", cell.surface_key, cell.dimension),
                destination_key: Some(spec.priority_tier.as_str().to_owned()),
                migrated_sub_anchors: Vec::new(),
                migrated_tried_scopes: Vec::new(),
                batch_tag: None,
                evidence_id: None,
                reason: clip_reason(&spec.reason),
                recorded_at: now,
            };
            persist_curation_record(store, &record, author).await?;
            report.records.push(record);
            report.applied += 1;
        }

        if !matched_any {
            report.skipped_noop += 1;
        }
    }

    Ok(report)
}

/// Persists an audit [`LedgerCurationRecord`] for a cell or protocol-invariant retirement.
#[allow(clippy::too_many_arguments)]
pub async fn record_retirement_curation(
    store: &dyn BlackboardStore,
    kind: CurationKind,
    snapshot_version: u64,
    applied_version: u64,
    source_key: &str,
    target_surface: Option<String>,
    target_host: Option<String>,
    reason: &str,
    author: &AgentId,
) -> CoreResult<LedgerCurationRecord> {
    let now = Utc::now();
    let hash = fnv1a_hex(
        format!("{}\0{source_key}\0{applied_version}", kind.as_str()).as_bytes(),
    );
    let record = LedgerCurationRecord {
        id: format!("cur-{}-v{applied_version}-{}", kind.as_str(), &hash[..8]),
        kind,
        actor: CurationActor::FrontierSynthesizer,
        snapshot_version,
        applied_version,
        target_surface,
        target_host,
        source_key: source_key.trim().to_owned(),
        destination_key: None,
        migrated_sub_anchors: Vec::new(),
        migrated_tried_scopes: Vec::new(),
        batch_tag: None,
        evidence_id: None,
        reason: clip_reason(reason),
        recorded_at: now,
    };
    persist_curation_record(store, &record, author).await?;
    Ok(record)
}

fn normalize_deferred_alt_label(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_opt_tag(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Persists deliberately deferred/rejected sibling branches with deterministic deduplication and
/// bounded retention (`MAX_RETAINED_DEFERRED_ALTERNATIVES`), archiving older overflow records into
/// `BlackboardLayer::Archive` so provenance stays append-only while active recall stays compact.
pub async fn record_deferred_alternatives_versioned(
    store: &dyn BlackboardStore,
    specs: &[DeferredAlternativeSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    record_deferred_alternatives_versioned_with_cap(
        store,
        specs,
        snapshot_version,
        MAX_RETAINED_DEFERRED_ALTERNATIVES,
        author,
    )
    .await
}

/// Variant of [`record_deferred_alternatives_versioned`] allowing a custom active retention cap.
pub async fn record_deferred_alternatives_versioned_with_cap(
    store: &dyn BlackboardStore,
    specs: &[DeferredAlternativeSpec],
    snapshot_version: u64,
    max_retained: usize,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }

    let mut seen_in_batch: BTreeSet<String> = BTreeSet::new();
    for spec in specs {
        let label = normalize_deferred_alt_label(&spec.label);
        if label.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let dedup_key = label.to_ascii_lowercase();
        if !seen_in_batch.insert(dedup_key.clone()) {
            report.skipped_noop += 1;
            continue;
        }

        let reason = clip_reason(&spec.reason);
        let batch_tag = clean_opt_tag(spec.batch_tag.as_deref());
        let evidence_id = clean_opt_tag(spec.evidence_id.as_deref());
        let hash = fnv1a_hex(format!("deferred_alt\0{dedup_key}").as_bytes());
        let id = format!("{DEFERRED_ALT_ID_PREFIX}{}", &hash[..12]);
        let storage_key = curation_storage_key(&id);

        if let Some(existing_entry) = store.read(&storage_key).await?
            && !is_entry_stale(&existing_entry)
            && let Ok(existing) =
                serde_json::from_value::<LedgerCurationRecord>(existing_entry.value)
            && existing.kind == CurationKind::DeferredAlternative
            && existing.source_key == label
            && existing.reason == reason
            && existing.batch_tag == batch_tag
            && existing.evidence_id == evidence_id
        {
            report.skipped_noop += 1;
            continue;
        }

        let now = Utc::now();
        let applied_version = bump_ledger_version(store, author).await?;
        let target_host = extract_target_host(&label);
        let target_surface = (target_host.is_some() || label.starts_with('/') || label.contains("::"))
            .then(|| label.clone());
        let record = LedgerCurationRecord {
            id,
            kind: CurationKind::DeferredAlternative,
            actor: CurationActor::FrontierSynthesizer,
            snapshot_version,
            applied_version,
            target_surface,
            target_host,
            source_key: label,
            destination_key: None,
            migrated_sub_anchors: Vec::new(),
            migrated_tried_scopes: Vec::new(),
            batch_tag,
            evidence_id,
            reason,
            recorded_at: now,
        };
        persist_curation_record(store, &record, author).await?;
        report.records.push(record);
        report.applied += 1;
    }

    // Enforce bounded active retention by archiving oldest overflow entries beyond `cap`.
    let cap = max_retained.max(1);
    let active = load_deferred_alternatives(store, LEDGER_QUERY_TOP_K).await?;
    if active.len() > cap {
        for overflow in &active[cap..] {
            let archived = BlackboardEntry::new(
                curation_storage_key(&overflow.id),
                BlackboardLayer::Archive,
                BlackboardEntryKind::Fact,
                serde_json::to_value(overflow)?,
                author.clone(),
            );
            store.write(archived).await?;
        }
    }

    Ok(report)
}

/// Loads up to `limit` newest active (non-archived) [`CurationKind::DeferredAlternative`] records.
pub async fn load_deferred_alternatives(
    store: &dyn BlackboardStore,
    limit: usize,
) -> CoreResult<Vec<LedgerCurationRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(format!("{CURATION_KEY_PREFIX}{DEFERRED_ALT_ID_PREFIX}")),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<LedgerCurationRecord>(entry.value)
            && rec.kind == CurationKind::DeferredAlternative
        {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        b.applied_version
            .cmp(&a.applied_version)
            .then_with(|| b.recorded_at.cmp(&a.recorded_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    out.truncate(limit);
    Ok(out)
}

/// Formats one concise line representing a deferred sibling branch for `DeepReplan` snapshots.
pub fn format_deferred_alternative_line(rec: &LedgerCurationRecord) -> String {
    let mut meta = vec![format!("v{}", rec.applied_version)];
    if let Some(batch) = rec.batch_tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        meta.push(format!("batch={batch}"));
    }
    if let Some(ev) = rec.evidence_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        meta.push(format!("ev={ev}"));
    }
    format!("{} [{}]: {}", rec.source_key, meta.join(", "), rec.reason)
}

/// Loads all persisted [`LedgerCurationRecord`] entries sorted newest-first.
pub async fn load_curations(store: &dyn BlackboardStore) -> CoreResult<Vec<LedgerCurationRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(CURATION_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<LedgerCurationRecord>(entry.value) {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        b.applied_version
            .cmp(&a.applied_version)
            .then_with(|| b.recorded_at.cmp(&a.recorded_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// Loads up to `limit` newest [`LedgerCurationRecord`] entries relevant to a specific cold worker
/// target (`target_surface` / `target_host`), so workers receive honest, concise attribution for
/// synthesizer edits without cross-host noise.
pub async fn load_curations_for_target(
    store: &dyn BlackboardStore,
    target_surface: &str,
    target_host: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<LedgerCurationRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let all = load_curations(store).await?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let aliases = ArtifactAliasIndex::load(store).await?;
    let norm_host = target_host
        .map(normalize_host_key)
        .filter(|h| !h.is_empty());

    let mut matched = Vec::new();
    for rec in all {
        let relevant = match rec.kind {
            CurationKind::RetireInvariant => true,
            CurationKind::DeferredAlternative => false,
            CurationKind::MergeCells
            | CurationKind::SupersedeEvidence
            | CurationKind::RetireCells
            | CurationKind::ReprioritizeCells
            | CurationKind::ReopenCells
            | CurationKind::UpdateArtifactStatus
            | CurationKind::UpsertTopology => {
                let surf_hit = rec
                    .target_surface
                    .as_deref()
                    .is_some_and(|ts| same_carrier_surface(ts, target_surface, &aliases))
                    || same_carrier_surface(&rec.source_key, target_surface, &aliases);
                let host_hit = norm_host.as_deref().is_some_and(|th| {
                    rec.target_host
                        .as_deref()
                        .is_some_and(|rh| hosts_match(rh, th))
                });
                surf_hit || host_hit
            }
        };
        if relevant {
            matched.push(rec);
            if matched.len() >= limit {
                break;
            }
        }
    }
    Ok(matched)
}

/// Formats a compact one-line human/machine-readable summary for a [`LedgerCurationRecord`].
pub fn format_curation_summary(rec: &LedgerCurationRecord) -> String {
    let arrow = rec
        .destination_key
        .as_deref()
        .map(|d| format!(" -> {d}"))
        .unwrap_or_default();
    let extra = if !rec.migrated_sub_anchors.is_empty() {
        format!(" (+anchors:{})", rec.migrated_sub_anchors.join(","))
    } else {
        String::new()
    };
    format!(
        "{} [by:{} v{}->v{}] {}{}{} ({})",
        rec.kind.as_str(),
        rec.actor.as_str(),
        rec.snapshot_version,
        rec.applied_version,
        rec.source_key,
        arrow,
        extra,
        rec.reason
    )
}

/// Emits a durable `BlackboardMutation` plus a `VerificationResult` (`verifier = "m14_curation"`)
/// whose `diagnostics[0]` holds the full JSON-serialized [`LedgerCurationRecord`] for lossless
/// `events.jsonl` replay and live `--stream-json` observability.
pub async fn emit_m14_curation_event(
    session: &dyn SessionState,
    agent_id: &AgentId,
    record: &LedgerCurationRecord,
) {
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::BlackboardMutation {
                op: BlackboardOp::Write,
                key: curation_storage_key(&record.id),
                layer: BlackboardLayer::Core,
                author: agent_id.clone(),
            },
        ))
        .await;
    let diags = serde_json::to_string(record).into_iter().collect();
    emit_m14_ledger_log(
        session,
        agent_id,
        "m14_curation",
        format_curation_summary(record),
        diags,
    )
    .await;
}

/// Reopens previously closed (`HardClosed` / `ScopedTried` / `EnvError` / circuit-broken) cells
/// under strict anti-oscillation invariants:
/// 1. Optimistic `snapshot_version` guard (`cell.ledger_version <= snapshot_version`).
/// 2. Sealed deliverable cells, `Verified`/`InProgress` cells, and `ClosureOrigin::MergeAlias`
///    cells are never reopened.
/// 3. Hard reopen cap (`cell.reopen_count < MAX_CELL_REOPENS`).
/// 4. Mandatory non-empty `required_new_scope` verified disjoint from prior scopes via
///    `check_duplicate_scope` (no truncation applied to `required_new_scope` or `reason`).
pub async fn reopen_frontier_cells_versioned(
    store: &dyn BlackboardStore,
    specs: &[ReopenCellSpec],
    snapshot_version: u64,
    author: &AgentId,
) -> CoreResult<CurationApplyReport> {
    let mut report = CurationApplyReport::default();
    if specs.is_empty() {
        return Ok(report);
    }
    let aliases = ArtifactAliasIndex::load(store).await?;
    let active_evidence = load_active_evidence(store).await.unwrap_or_default();
    let primitive_ids: BTreeSet<String> = active_evidence
        .into_iter()
        .filter(|e| e.kind == EvidenceKind::InterestingPrimitive)
        .flat_map(|e| [e.id, e.key])
        .collect();

    for spec in specs {
        let raw_sel = spec.surface.trim();
        let req_scope = spec.required_new_scope.trim();
        if raw_sel.is_empty() || req_scope.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let canon_sel = canonicalize_surface_key(raw_sel);
        let norm_sel = normalize_surface_identity(raw_sel);
        let target_dim = spec.dimension.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let cells = FrontierMatrix::load_all(store).await?;
        let mut matched_any = false;
        for mut cell in cells {
            if let Some(dim) = target_dim {
                let exact_dim = cell.dimension.eq_ignore_ascii_case(dim);
                let canon_match = cell.canonical_dimension.is_some_and(|cd| {
                    cd.as_str().eq_ignore_ascii_case(dim)
                        || super::dimensions::ExplorationDimension::from_raw(dim).0 == cd
                });
                if !exact_dim && !canon_match {
                    continue;
                }
            }
            let cell_norm = normalize_surface_identity(&cell.surface_key);
            let exact = cell.surface_key == raw_sel
                || cell.surface_key == canon_sel
                || cell_norm == norm_sel
                || same_carrier_surface(&cell.surface_key, raw_sel, &aliases);
            if !exact {
                continue;
            }
            matched_any = true;
            if cell.ledger_version > snapshot_version {
                report.skipped_stale += 1;
                continue;
            }
            if cell.is_sealed_deliverable()
                || cell.closure_origin == ClosureOrigin::MergeAlias
                || matches!(
                    cell.state,
                    FrontierCellState::Verified { .. }
                        | FrontierCellState::InProgress { .. }
                        | FrontierCellState::Uncovered
                        | FrontierCellState::ReopenCandidate { .. }
                )
            {
                report.skipped_protected += 1;
                continue;
            }
            if cell.reopen_count >= MAX_CELL_REOPENS {
                report.skipped_protected += 1;
                continue;
            }
            let dup = check_duplicate_scope(&cell, req_scope);
            if dup.is_duplicate {
                report.skipped_noop += 1;
                continue;
            }

            let mut prior_scopes: BTreeSet<String> = cell
                .tried_scopes
                .iter()
                .map(|r| r.scope_key.clone())
                .collect();
            if let FrontierCellState::ScopedTried { scopes, .. } = &cell.state {
                prior_scopes.extend(scopes.iter().cloned());
            }

            let reason_clean = spec.reason.trim();
            let reopen_reason = if reason_clean.is_empty() {
                format!("gap:{req_scope}")
            } else {
                format!("gap:{req_scope} ({reason_clean})")
            };
            cell.state = FrontierCellState::ReopenCandidate {
                reason: reopen_reason.clone(),
                prior_scopes,
            };
            cell.reopen_reason = Some(reopen_reason.clone());
            cell.reopen_count = cell.reopen_count.saturating_add(1);
            cell.zero_gain_streak = 0;
            cell.consecutive_scoped_strikes = 0;
            cell.circuit_broken = false;
            cell.circuit_break_reason = None;
            cell.wait_condition = WaitCondition::None;

            let mut has_primitive_link = false;
            for eid in &spec.linked_evidence_ids {
                let t = eid.trim();
                if !t.is_empty() {
                    if primitive_ids.contains(t) {
                        has_primitive_link = true;
                    }
                    cell.linked_evidence_ids.insert(t.to_owned());
                }
            }
            // Speculative gap reopens enter at Normal priority (never inflating to Critical)
            // unless linked to an active InterestingPrimitive.
            if has_primitive_link {
                cell.priority_tier = Some(PriorityTier::High);
            } else if matches!(
                cell.priority_tier,
                None | Some(PriorityTier::Low) | Some(PriorityTier::Deferred)
            ) {
                cell.priority_tier = Some(PriorityTier::Normal);
            }

            // Record the mandatory gap scope in cell.meta["open_unknowns"] without truncation.
            let meta_obj = cell
                .meta
                .get_or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut();
            if let Some(obj) = meta_obj {
                let unknowns = obj
                    .entry("open_unknowns".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(arr) = unknowns.as_array_mut() {
                    let entry = format!("required_new_scope: {req_scope}");
                    if !arr.iter().any(|v| v.as_str() == Some(entry.as_str())) {
                        arr.push(Value::String(entry));
                    }
                }
            }
            if let Some(handoff) = &spec.handoff {
                cell.set_handoff(handoff);
            }
            if let Some(ref origin) = spec.resolved_origin {
                cell.set_origin_consultant(origin);
            }

            let now = Utc::now();
            let applied_version = bump_ledger_version(store, author).await?;
            cell.reopened_at_version = applied_version;
            cell.ledger_version = applied_version;
            cell.updated_at = now;
            FrontierMatrix::write_cell(store, &cell, author).await?;

            let target_host = extract_target_host(&cell.surface_key);
            let hash = fnv1a_hex(
                format!("reopen\0{}\0{}\0{applied_version}", cell.cell_key, req_scope).as_bytes(),
            );
            let record = LedgerCurationRecord {
                id: format!("cur-reopen-{}", &hash[..10]),
                kind: CurationKind::ReopenCells,
                actor: CurationActor::FrontierSynthesizer,
                snapshot_version,
                applied_version,
                source_key: cell.cell_key.clone(),
                destination_key: Some(format!(
                    "reopen:{}/{}",
                    cell.reopen_count, MAX_CELL_REOPENS
                )),
                target_surface: Some(cell.surface_key.clone()),
                target_host,
                reason: reopen_reason,
                migrated_sub_anchors: Vec::new(),
                migrated_tried_scopes: Vec::new(),
                batch_tag: None,
                evidence_id: None,
                recorded_at: now,
            };
            persist_curation_record(store, &record, author).await?;
            report.applied += 1;
            report.records.push(record);
        }
        if !matched_any {
            report.skipped_noop += 1;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use qioqio_core::InMemoryBlackboardStore;

    use super::*;
    use crate::m14_frontier_ledger::dimensions::current_ledger_version;
    use crate::m14_frontier_ledger::ledger::{
        EvidenceWriteInput, ReopenScope, load_active_evidence, record_evidence,
    };
    use crate::m14_frontier_ledger::matrix::{FrontierCellUpdate, FrontierUpdateKind};

    #[tokio::test]
    async fn merge_cells_migrates_anchors_aliases_and_enforces_stale_and_protected_guards() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synthesizer");

        // Destination cell (ScopedTried) and alias source cell (Uncovered with sub_anchor).
        let (dest, _) = FrontierMatrix::upsert_canonical_cell(
            &store,
            "sample_a.dat",
            "computation_and_transform",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-1"),
            None,
            &[],
            WaitCondition::None,
            &author,
        )
        .await
        .unwrap()
        .unwrap();
        let _ = FrontierMatrix::record_cell_result(
            &store,
            None,
            FrontierCellUpdate::new(
                &dest.surface_key,
                &dest.dimension,
                FrontierUpdateKind::ScopedTried,
                "ev-2",
                author.clone(),
            )
            .with_scope("pass_1"),
            3,
        )
        .await
        .unwrap();

        let _ = FrontierMatrix::upsert_canonical_cell(
            &store,
            "alias_copy.dat::table_b",
            "computation_and_transform",
            0.9,
            FrontierTrust::Confirmed,
            Some("ev-3"),
            None,
            &["ev-link-1".to_owned()],
            WaitCondition::None,
            &author,
        )
        .await
        .unwrap();

        // Stale snapshot (v0) must skip without mutating.
        let stale_rep = merge_frontier_cells_versioned(
            &store,
            &[MergeCellSpec {
                from_surface: "alias_copy.dat".to_owned(),
                into_surface: "sample_a.dat".to_owned(),
                dimension: None,
                reason: "same underlying file".to_owned(),
            }],
            0,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(stale_rep.applied, 0);
        assert_eq!(stale_rep.skipped_stale, 1);

        // Fresh snapshot merges cleanly, migrates anchor/alias, and reopens ScopedTried dest.
        let snap = current_ledger_version(&store).await.unwrap();
        let rep = merge_frontier_cells_versioned(
            &store,
            &[MergeCellSpec {
                from_surface: "alias_copy.dat".to_owned(),
                into_surface: "sample_a.dat".to_owned(),
                dimension: None,
                reason: "same underlying file".to_owned(),
            }],
            snap,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(rep.applied, 1);
        assert_eq!(rep.records.len(), 1);
        assert_eq!(rep.records[0].migrated_sub_anchors, vec!["table_b"]);

        let updated_dest = FrontierMatrix::get_cell(
            &store,
            "sample_a.dat",
            "computation_and_transform",
        )
        .await
        .unwrap()
        .unwrap();
        assert!(updated_dest.sub_anchors.iter().any(|a| a.as_str() == "table_b"));
        assert!(updated_dest.linked_evidence_ids.contains("ev-link-1"));
        assert_eq!(cell_merged_aliases(&updated_dest), vec!["alias_copy.dat"]);
        assert!(matches!(
            updated_dest.state,
            FrontierCellState::ReopenCandidate { .. }
        ));

        let closed_src = FrontierMatrix::get_cell(
            &store,
            "alias_copy.dat",
            "computation_and_transform",
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(
            closed_src.state,
            FrontierCellState::HardClosed { .. }
        ));
    }

    #[tokio::test]
    async fn supersede_evidence_archives_facts_but_strictly_protects_deliverables() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synthesizer");

        record_evidence(
            &store,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: "old_hypothesis".to_owned(),
                target_surface: Some("sample_a.dat".to_owned()),
                value: json!("tentative offset 0x10"),
                evidence_event_id: "ev-1".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        record_evidence(
            &store,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::Deliverable,
                key: "final_output".to_owned(),
                target_surface: Some("sample_a.dat".to_owned()),
                value: json!("VERIFIED-OUTPUT-123456"),
                evidence_event_id: "ev-2".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();

        let snap = current_ledger_version(&store).await.unwrap();
        let rep = supersede_evidence_versioned(
            &store,
            &[
                SupersedeEvidenceSpec {
                    old_key: "old_hypothesis".to_owned(),
                    superseded_by: Some("corrected_offset".to_owned()),
                    reason: "disproved by runtime trace".to_owned(),
                },
                SupersedeEvidenceSpec {
                    old_key: "final_output".to_owned(),
                    superseded_by: None,
                    reason: "must be rejected".to_owned(),
                },
            ],
            snap,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(rep.applied, 1);
        assert_eq!(rep.skipped_protected, 1);

        let active = load_active_evidence(&store).await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].key, "final_output");

        let curations = load_curations_for_target(&store, "sample_a.dat", None, 4)
            .await
            .unwrap();
        assert_eq!(curations.len(), 1);
        assert_eq!(curations[0].source_key, "old_hypothesis");
        assert_eq!(curations[0].destination_key.as_deref(), Some("corrected_offset"));

        // Unrelated target does not see sample_a.dat's curation.
        let other = load_curations_for_target(&store, "http://10.0.0.99:8080/api", Some("10.0.0.99:8080"), 4)
            .await
            .unwrap();
        assert!(other.is_empty());
    }

    #[tokio::test]
    async fn guarded_prefix_cascade_demotes_probed_descendants_while_preserving_uncovered_and_breakthroughs() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synthesizer");

        // Seed parent + descendants BEFORE any breakthrough.
        for surf in [
            "http://10.0.0.10:8080/svc",
            "http://10.0.0.10:8080/svc/probed",
            "http://10.0.0.10:8080/svc/flaky",
            "http://10.0.0.10:8080/svc/fact_backed",
            "http://10.0.0.10:8080/svc/unexplored",
            "http://10.0.0.10:8080/svc/prim_linked",
            "http://10.0.0.10:8080/svc/already_deferred",
            "http://10.0.0.10:8080/svc_other/sibling",
            "http://10.0.0.11:8080/svc/probed",
        ] {
            FrontierMatrix::upsert_canonical_cell(
                &store,
                surf,
                "dataflow_and_input",
                1.0,
                FrontierTrust::Confirmed,
                Some("ev-seed"),
                None,
                &[],
                WaitCondition::None,
                &author,
            )
            .await
            .unwrap();
        }

        // 1. Mark /svc/probed as ScopedTried and /svc/flaky as EnvError (plus other-host /svc/probed).
        for (surf, outcome) in [
            ("http://10.0.0.10:8080/svc/probed", FrontierUpdateKind::ScopedTried),
            ("http://10.0.0.10:8080/svc/flaky", FrontierUpdateKind::EnvError),
            ("http://10.0.0.11:8080/svc/probed", FrontierUpdateKind::ScopedTried),
        ] {
            FrontierMatrix::record_cell_result(
                &store,
                None,
                FrontierCellUpdate::new(surf, "dataflow_and_input", outcome, "ev-p", author.clone())
                    .with_scope("pass_1"),
                5,
            )
            .await
            .unwrap();
        }

        // 2. Link a VerifiedFact to /svc/fact_backed (remains Uncovered, but evidence-backed).
        let vf = record_evidence(
            &store,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: "svc_fact_1".to_owned(),
                target_surface: Some("http://10.0.0.10:8080/svc/fact_backed".to_owned()),
                value: json!({"status": 200}),
                evidence_event_id: "ev-vf".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        {
            let mut c = FrontierMatrix::get_cell(
                &store,
                "http://10.0.0.10:8080/svc/fact_backed",
                "dataflow_and_input",
            )
            .await
            .unwrap()
            .unwrap();
            c.linked_evidence_ids.insert(vf.record.id.clone());
            FrontierMatrix::write_cell(&store, &c, &author).await.unwrap();
        }

        // 3. Mark /svc/already_deferred as ScopedTried + PriorityTier::Deferred (already lower than Low).
        {
            FrontierMatrix::record_cell_result(
                &store,
                None,
                FrontierCellUpdate::new(
                    "http://10.0.0.10:8080/svc/already_deferred",
                    "dataflow_and_input",
                    FrontierUpdateKind::ScopedTried,
                    "ev-def",
                    author.clone(),
                )
                .with_scope("pass_1"),
                5,
            )
            .await
            .unwrap();
            let mut c = FrontierMatrix::get_cell(
                &store,
                "http://10.0.0.10:8080/svc/already_deferred",
                "dataflow_and_input",
            )
            .await
            .unwrap()
            .unwrap();
            c.priority_tier = Some(PriorityTier::Deferred);
            FrontierMatrix::write_cell(&store, &c, &author).await.unwrap();
        }

        // 4. Record an InterestingPrimitive breakthrough on another surface (sets breakthrough_version
        //    without reopening /svc/probed) and link it to /svc/prim_linked.
        let prim = record_evidence(
            &store,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::InterestingPrimitive,
                key: "svc_breakthrough".to_owned(),
                target_surface: Some("http://10.0.0.10:8080/auth/breakthrough".to_owned()),
                value: json!({"signal": true}),
                evidence_event_id: "ev-prim".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::Target,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        {
            let mut c = FrontierMatrix::get_cell(
                &store,
                "http://10.0.0.10:8080/svc/prim_linked",
                "dataflow_and_input",
            )
            .await
            .unwrap()
            .unwrap();
            c.state = FrontierCellState::ScopedTried {
                scopes: BTreeSet::from(["pass_1".to_owned()]),
                tried_scopes: Vec::new(),
                expandable: true,
                attempts: 1,
                last_event_id: "ev-p".to_owned(),
            };
            c.linked_evidence_ids.insert(prim.record.id.clone());
            FrontierMatrix::write_cell(&store, &c, &author).await.unwrap();
        }

        // 5. Create a post-breakthrough descendant (/svc/post_break, created_at_version >= breakthrough_version).
        FrontierMatrix::upsert_canonical_cell(
            &store,
            "http://10.0.0.10:8080/svc/post_break",
            "dataflow_and_input",
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-post"),
            None,
            &[],
            WaitCondition::None,
            &author,
        )
        .await
        .unwrap();
        FrontierMatrix::record_cell_result(
            &store,
            None,
            FrontierCellUpdate::new(
                "http://10.0.0.10:8080/svc/post_break",
                "dataflow_and_input",
                FrontierUpdateKind::ScopedTried,
                "ev-post-2",
                author.clone(),
            )
            .with_scope("pass_1"),
            5,
        )
        .await
        .unwrap();

        // Soft-demote parent http://10.0.0.10:8080/svc -> PriorityTier::Low.
        let snap = current_ledger_version(&store).await.unwrap();
        let rep = reprioritize_frontier_cells_versioned(
            &store,
            &[ReprioritizeCellSpec {
                surface: "http://10.0.0.10:8080/svc".to_owned(),
                dimension: None,
                priority_tier: PriorityTier::Low,
                reason: "low-yield subtree".to_owned(),
                handoff: None,
                origin_consultant: None,
                resolved_origin: None,
            }],
            snap,
            &author,
        )
        .await
        .unwrap();

        // Parent + 3 eligible probed descendants (/probed, /flaky, /fact_backed) = 4 applied.
        assert_eq!(rep.applied, 4, "expected parent + 3 eligible probed descendants demoted: {rep:?}");

        let tier_of = |surf: &str| {
            let store = &store;
            let surf = surf.to_owned();
            async move {
                FrontierMatrix::get_cell(store, &surf, "dataflow_and_input")
                    .await
                    .unwrap()
                    .unwrap()
                    .priority_tier
            }
        };

        assert_eq!(tier_of("http://10.0.0.10:8080/svc").await, Some(PriorityTier::Low));
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/probed").await, Some(PriorityTier::Low));
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/flaky").await, Some(PriorityTier::Low));
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/fact_backed").await, Some(PriorityTier::Low));

        // Strictly preserved untouched:
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/unexplored").await, None);
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/prim_linked").await, None);
        assert_eq!(tier_of("http://10.0.0.10:8080/svc/post_break").await, None);
        assert_eq!(
            tier_of("http://10.0.0.10:8080/svc/already_deferred").await,
            Some(PriorityTier::Deferred)
        );
        assert_eq!(tier_of("http://10.0.0.10:8080/svc_other/sibling").await, None);
        assert_eq!(tier_of("http://10.0.0.11:8080/svc/probed").await, None);
    }

    #[tokio::test]
    async fn deferred_alternatives_deduplicate_update_and_enforce_bounded_retention() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("synthesizer");

        // 1. Deduplicates within the same batch (case & whitespace normalized) and persists fields.
        let rep1 = record_deferred_alternatives_versioned(
            &store,
            &[
                DeferredAlternativeSpec {
                    label: "  Branch   Alpha  ".to_owned(),
                    reason: "slower than primary pipeline".to_owned(),
                    batch_tag: Some("wave-1".to_owned()),
                    evidence_id: Some("ev-10".to_owned()),
                },
                DeferredAlternativeSpec {
                    label: "branch alpha".to_owned(),
                    reason: "duplicate in same batch".to_owned(),
                    batch_tag: None,
                    evidence_id: None,
                },
                DeferredAlternativeSpec {
                    label: "   ".to_owned(),
                    reason: "empty label ignored".to_owned(),
                    batch_tag: None,
                    evidence_id: None,
                },
            ],
            1,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(rep1.applied, 1);
        assert_eq!(rep1.skipped_noop, 2);
        assert_eq!(rep1.records[0].kind, CurationKind::DeferredAlternative);
        assert_eq!(rep1.records[0].source_key, "Branch Alpha");
        assert_eq!(rep1.records[0].batch_tag.as_deref(), Some("wave-1"));
        assert_eq!(rep1.records[0].evidence_id.as_deref(), Some("ev-10"));

        // 2. Re-submitting identical record is an idempotent no-op.
        let rep_dup = record_deferred_alternatives_versioned(
            &store,
            &[DeferredAlternativeSpec {
                label: "Branch Alpha".to_owned(),
                reason: "slower than primary pipeline".to_owned(),
                batch_tag: Some("wave-1".to_owned()),
                evidence_id: Some("ev-10".to_owned()),
            }],
            2,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(rep_dup.applied, 0);
        assert_eq!(rep_dup.skipped_noop, 1);

        // 3. Updating reason on same normalized label overwrites in place without creating duplicates.
        let rep_upd = record_deferred_alternatives_versioned(
            &store,
            &[DeferredAlternativeSpec {
                label: "branch   alpha".to_owned(),
                reason: "disproved by schema check".to_owned(),
                batch_tag: Some("wave-2".to_owned()),
                evidence_id: Some("ev-15".to_owned()),
            }],
            3,
            &author,
        )
        .await
        .unwrap();
        assert_eq!(rep_upd.applied, 1);
        let active_after_upd = load_deferred_alternatives(&store, 10).await.unwrap();
        assert_eq!(active_after_upd.len(), 1);
        assert_eq!(active_after_upd[0].reason, "disproved by schema check");
        assert_eq!(active_after_upd[0].batch_tag.as_deref(), Some("wave-2"));
        assert_eq!(active_after_upd[0].evidence_id.as_deref(), Some("ev-15"));
        let line = format_deferred_alternative_line(&active_after_upd[0]);
        assert!(line.contains("batch=wave-2"));
        assert!(line.contains("ev=ev-15"));
        assert!(line.contains("disproved by schema check"));

        // Deferred alternatives do not crowd out worker-scoped ledger_curations slices.
        let worker_curations = load_curations_for_target(&store, "Branch Alpha", None, 4)
            .await
            .unwrap();
        assert!(worker_curations.is_empty());

        // 4. Bounded retention: inserting 30 distinct alternatives retains only the newest 24 active
        //    entries while archiving overflow records in BlackboardLayer::Archive.
        let many: Vec<DeferredAlternativeSpec> = (1..=30)
            .map(|i| DeferredAlternativeSpec {
                label: format!("sibling_branch_{i:02}"),
                reason: format!("deferred reason {i}"),
                batch_tag: Some(format!("b{i}")),
                evidence_id: None,
            })
            .collect();
        let rep_many = record_deferred_alternatives_versioned(&store, &many, 10, &author)
            .await
            .unwrap();
        assert_eq!(rep_many.applied, 30);

        let retained = load_deferred_alternatives(&store, 100).await.unwrap();
        assert_eq!(retained.len(), MAX_RETAINED_DEFERRED_ALTERNATIVES);
        assert_eq!(retained[0].source_key, "sibling_branch_30");
        assert_eq!(retained[retained.len() - 1].source_key, "sibling_branch_07");
        assert!(
            !retained.iter().any(|r| r.source_key == "sibling_branch_01"),
            "oldest overflow deferred alternatives must be archived"
        );
    }
}
