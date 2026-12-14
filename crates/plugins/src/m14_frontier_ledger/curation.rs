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

use super::carrier::{
    ArtifactAliasIndex, resolve_carrier_root, same_carrier_surface,
};
use super::dimensions::{
    AnalysisAspect, WaitCondition, bump_ledger_version, extract_target_host, hosts_match,
    normalize_host_key,
};
use super::governance::is_entry_stale;
use super::ledger::{
    EVIDENCE_KEY_PREFIX, EvidenceKind, EvidenceRecord, emit_m14_ledger_log, evidence_storage_key,
};
use super::matrix::{FrontierCell, FrontierCellState, FrontierMatrix, FrontierTrust};
use super::policy::{PriorityTier, canonicalize_surface_key, normalize_surface_identity};

pub const CURATION_KEY_PREFIX: &str = "frontier/curation/";
pub const MAX_CURATION_REASON_CHARS: usize = 120;
pub const DEFAULT_SLICE_CURATION_LIMIT: usize = 4;
pub const MAX_MERGED_ALIASES_PER_CELL: usize = 16;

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
}

impl CurationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MergeCells => "merge_cells",
            Self::SupersedeEvidence => "supersede_evidence",
            Self::RetireCells => "retire_cells",
            Self::RetireInvariant => "retire_invariant",
            Self::ReprioritizeCells => "reprioritize_cells",
        }
    }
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
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(MAX_CURATION_REASON_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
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
            reason: clip_reason(&spec.reason),
            recorded_at: now,
        };
        persist_curation_record(store, &record, author).await?;
        report.records.push(record);
        report.applied += 1;
    }

    Ok(report)
}

/// Applies version-guarded non-destructive `reprioritize_cells` directives, updating
/// [`PriorityTier`] on matching frontier cells while protecting `Verified`, `HardClosed`, and
/// `InProgress` cells and rejecting stale updates (`cell.ledger_version > snapshot_version`).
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

    for spec in specs {
        let raw_sel = spec.surface.trim();
        if raw_sel.is_empty() {
            report.skipped_noop += 1;
            continue;
        }
        let canon_sel = canonicalize_surface_key(raw_sel);
        let norm_sel = normalize_surface_identity(raw_sel);
        let allow_prefix = raw_sel.len() >= 4 && norm_sel != "/";
        let target_dim_filter = spec
            .dimension
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let cells = FrontierMatrix::load_all(store).await?;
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
            let prefix = allow_prefix
                && (cell.surface_key.starts_with(raw_sel)
                    || cell.surface_key.starts_with(&canon_sel)
                    || cell_norm.starts_with(&norm_sel));
            if !exact && !prefix {
                continue;
            }
            matched_any = true;

            if matches!(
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
            if cell.priority_tier == Some(spec.priority_tier) {
                report.skipped_noop += 1;
                continue;
            }

            cell.priority_tier = Some(spec.priority_tier);
            cell.base_priority = spec.priority_tier.base_score();
            if spec.priority_tier == PriorityTier::Deferred {
                cell.active_boosts.clear();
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
        reason: clip_reason(reason),
        recorded_at: now,
    };
    persist_curation_record(store, &record, author).await?;
    Ok(record)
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
            CurationKind::MergeCells
            | CurationKind::SupersedeEvidence
            | CurationKind::RetireCells
            | CurationKind::ReprioritizeCells => {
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
}
