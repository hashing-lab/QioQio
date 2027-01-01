//! Fail-closed, provenance-preserving, conflict-safe OpenFact Pack importer.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::dto::NewEdgeInput;
use crate::epistemic::sha256_hex;
use crate::error::{FactError, FactResult};
use crate::model::{
    CurationEvent, CurationKind, DisputeState, EdgeFidelity, EdgeStatus, EntityAlias, EvidenceRef,
    FactKind, FactRecord, NodeKind, RelationEdge, RelationKind, VerificationStatus,
};
use crate::store::FactStore;
use crate::store::schema::{
    FACT_SELECT_COLS, PACK_SCHEMA_VERSION, load_fact_by_id, map_fact_row, upsert_fts_row,
};
use crate::store::write::{bump_ledger_version, insert_curation_row, insert_edge_tx};
use crate::surface::extract_surface_root;

use super::export::{
    FILE_ALIASES, FILE_CURATIONS, FILE_EDGES, FILE_EVIDENCE, FILE_FACTS, FILE_MANIFEST,
    FILE_SUMMARY, PackManifest,
};
use super::tar_gz::read_tar_gz;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportOptions {
    /// Optional vault override for all imported records (preserves original vault when `None`).
    pub target_vault: Option<String>,
    /// Dry-run validation (checks manifest & SHA-256 without mutating the database).
    pub dry_run: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub bundle_id: String,
    pub pack_schema_version: String,
    pub facts_inserted: usize,
    pub facts_updated: usize,
    pub facts_skipped_identical: usize,
    pub conflicts_marked_contested: usize,
    pub evidence_inserted: usize,
    pub edges_inserted: usize,
    pub aliases_inserted: usize,
    pub curations_inserted: usize,
    pub dry_run: bool,
}

/// Imports an OpenFact Pack (directory OR `.ofpack.tar.gz`) with strict integrity verification
/// and non-destructive conflict handling (overlapping opposing claims become `Contested`).
pub fn import_pack(
    store: &FactStore,
    pack_path: &Path,
    opts: &ImportOptions,
) -> FactResult<ImportReport> {
    let files = load_pack_files(pack_path)?;
    let manifest_bytes = files
        .get(FILE_MANIFEST)
        .ok_or_else(|| FactError::PackIntegrity(format!("missing {FILE_MANIFEST}")))?;
    let manifest: PackManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| FactError::PackIntegrity(format!("invalid {FILE_MANIFEST}: {e}")))?;

    check_pack_version(&manifest.pack_schema_version)?;

    // Fail-closed SHA-256 verification: every present payload file (except manifest itself and
    // optional non-payload human-readable `SUMMARY.md`) must be declared in
    // `manifest.sha256_checksums` and match its digest. If `SUMMARY.md` IS declared in
    // `sha256_checksums`, the digest loop below still verifies it strictly.
    for filename in files.keys() {
        if filename == FILE_MANIFEST || filename == FILE_SUMMARY {
            continue;
        }
        if !manifest.sha256_checksums.contains_key(filename) {
            return Err(FactError::PackIntegrity(format!(
                "archive payload file '{filename}' is missing from manifest sha256_checksums"
            )));
        }
    }
    for (filename, expected_sha) in &manifest.sha256_checksums {
        let actual_bytes = files.get(filename).ok_or_else(|| {
            FactError::PackIntegrity(format!("manifest references missing file '{filename}'"))
        })?;
        let actual_sha = sha256_hex(actual_bytes);
        if &actual_sha != expected_sha {
            return Err(FactError::PackIntegrity(format!(
                "SHA-256 mismatch for '{filename}': expected {expected_sha}, got {actual_sha}"
            )));
        }
    }

    let facts: Vec<FactRecord> = parse_jsonl(files.get(FILE_FACTS))?;
    let evidence: Vec<EvidenceRef> = parse_jsonl(files.get(FILE_EVIDENCE))?;
    let edges: Vec<RelationEdge> = parse_jsonl(files.get(FILE_EDGES))?;
    let aliases: Vec<EntityAlias> = parse_jsonl(files.get(FILE_ALIASES))?;
    let curations: Vec<CurationEvent> = parse_jsonl(files.get(FILE_CURATIONS))?;

    let mut report = ImportReport {
        bundle_id: manifest.bundle_id.clone(),
        pack_schema_version: manifest.pack_schema_version.clone(),
        dry_run: opts.dry_run,
        ..Default::default()
    };

    if opts.dry_run {
        report.facts_inserted = facts.len();
        report.evidence_inserted = evidence.len();
        report.edges_inserted = edges.len();
        report.aliases_inserted = aliases.len();
        report.curations_inserted = curations.len();
        return Ok(report);
    }

    let now = Utc::now().to_rfc3339();
    let mut conn = store.lock_conn()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut id_remap: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut deferred_merged_into: Vec<(String, String)> = Vec::new();

    for mut fact in facts {
        let orig_id = fact.id.clone();
        let orig_merged = fact.merged_into.take();
        if let Some(tv) = opts.target_vault.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            fact.vault = tv.to_owned();
        }
        fact.source_bundle_id = Some(manifest.bundle_id.clone());
        if fact.surface_root.is_empty() && !fact.surface.is_empty() {
            fact.surface_root = extract_surface_root(&fact.surface);
        }

        if let Some(existing) = load_fact_by_id(&tx, &fact.id)? {
            if existing.content_sha256 == fact.content_sha256 && existing.revision >= fact.revision
            {
                report.facts_skipped_identical += 1;
                continue;
            }
            if existing.verification_status.is_verified_tier()
                && existing.source_bundle_id.is_none()
                && existing.claim != fact.claim
            {
                // Never silently clobber a locally verified fact with an external bundle's revision.
                let cloned_id = Uuid::new_v4().to_string();
                let mut rival = fact.clone();
                rival.id = cloned_id.clone();
                rival.dispute_state = DisputeState::Contested;
                insert_imported_fact(&tx, &rival)?;
                id_remap.insert(orig_id, cloned_id.clone());
                if let Some(m) = orig_merged {
                    deferred_merged_into.push((cloned_id, m));
                }
                mark_pair_contested(
                    &tx,
                    &existing,
                    &rival,
                    &manifest.bundle_id,
                    "external bundle modified locally verified fact",
                    &now,
                )?;
                report.facts_inserted += 1;
                report.conflicts_marked_contested += 1;
                continue;
            }
            // Safe newer revision update for an existing imported/non-conflicting fact.
            update_imported_fact(&tx, &existing, &fact)?;
            if let Some(m) = orig_merged {
                deferred_merged_into.push((fact.id.clone(), m));
            }
            report.facts_updated += 1;
        } else {
            // Check for overlapping opposing claim on same (surface, dimension, subject, component).
            let conflicts = find_overlapping_opposing_facts(&tx, &fact)?;
            if !conflicts.is_empty() {
                fact.dispute_state = DisputeState::Contested;
            }
            insert_imported_fact(&tx, &fact)?;
            if let Some(m) = orig_merged {
                deferred_merged_into.push((fact.id.clone(), m));
            }
            report.facts_inserted += 1;

            for local in &conflicts {
                mark_pair_contested(
                    &tx,
                    local,
                    &fact,
                    &manifest.bundle_id,
                    "imported fact opposes existing claim on overlapping scope",
                    &now,
                )?;
                report.conflicts_marked_contested += 1;
            }

            let _ = insert_curation_row(
                &tx,
                &fact.vault,
                Some(&fact.id),
                CurationKind::Import,
                None,
                Some(fact.revision),
                &format!("import:{}", manifest.bundle_id),
                "imported from OpenFact Pack",
                json!({"bundle_id": manifest.bundle_id, "conflicts": conflicts.len()}),
                &now,
            )?;
        }
    }

    for (fact_id, merged_target) in deferred_merged_into {
        let resolved_target = id_remap
            .get(&merged_target)
            .map(String::as_str)
            .unwrap_or(merged_target.as_str());
        if load_fact_by_id(&tx, resolved_target)?.is_some() {
            tx.execute(
                "UPDATE facts SET merged_into = ?1 WHERE id = ?2",
                params![resolved_target, fact_id],
            )?;
        }
    }

    for mut ev in evidence {
        if let Some(mapped) = id_remap.get(&ev.fact_id) {
            ev.fact_id = mapped.clone();
        }
        if load_fact_by_id(&tx, &ev.fact_id)?.is_none() {
            continue;
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO evidence_refs(
                id, fact_id, relation, evidence_kind, locator, content_sha256, summary,
                upstream_lineage_key, origin_key, origin_json, retired, ext_json, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                ev.id,
                ev.fact_id,
                ev.relation.as_str(),
                ev.evidence_kind.as_str(),
                ev.locator,
                ev.content_sha256,
                ev.summary,
                ev.upstream_lineage_key,
                ev.origin.origin_key,
                serde_json::to_string(&ev.origin)?,
                i64::from(ev.retired),
                serde_json::to_string(&ev.ext)?,
                ev.recorded_at,
            ],
        )?;
        report.evidence_inserted += changed;
    }

    for mut edge in edges {
        if let Some(mapped) = id_remap.get(&edge.from_id) {
            edge.from_id = mapped.clone();
        }
        if let Some(mapped) = id_remap.get(&edge.to_id) {
            edge.to_id = mapped.clone();
        }
        if let Some(tv) = opts.target_vault.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            edge.vault = tv.to_owned();
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO relation_edges(
                id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
                group_key, evidence_id, constraint_keys_json, status, note, properties_json,
                origin_key, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                edge.id,
                edge.vault,
                edge.from_kind.as_str(),
                edge.from_id,
                edge.to_kind.as_str(),
                edge.to_id,
                edge.relation_kind.as_str(),
                edge.fidelity.as_str(),
                edge.group_key,
                edge.evidence_id,
                serde_json::to_string(&edge.constraint_keys)?,
                edge.status.as_str(),
                edge.note,
                serde_json::to_string(&edge.properties)?,
                edge.origin_key,
                edge.created_at,
                edge.updated_at,
            ],
        )?;
        report.edges_inserted += changed;
    }

    for mut al in aliases {
        if let Some(tv) = opts.target_vault.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            al.vault = tv.to_owned();
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO entity_aliases(
                id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
                fingerprint_json, reason, ledger_version, ext_json, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                al.id,
                al.vault,
                al.supersedes_prefix,
                al.active_prefix,
                al.entity_kind,
                al.mutability.as_str(),
                serde_json::to_string(&al.fingerprint)?,
                al.reason,
                al.ledger_version as i64,
                serde_json::to_string(&al.ext)?,
                al.updated_at,
            ],
        )?;
        report.aliases_inserted += changed;
    }

    for mut cur in curations {
        if let Some(tv) = opts.target_vault.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cur.vault = tv.to_owned();
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO curation_log(
                id, vault, fact_id, kind, from_rev, to_rev, actor, reason, diff_json, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                cur.id,
                cur.vault,
                cur.fact_id,
                cur.kind.as_str(),
                cur.from_rev.map(|v| v as i64),
                cur.to_rev.map(|v| v as i64),
                cur.actor,
                cur.reason,
                serde_json::to_string(&cur.diff)?,
                cur.recorded_at,
            ],
        )?;
        report.curations_inserted += changed;
    }

    bump_ledger_version(&tx)?;
    tx.commit()?;
    Ok(report)
}

fn load_pack_files(pack_path: &Path) -> FactResult<BTreeMap<String, Vec<u8>>> {
    if pack_path.is_dir() {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(pack_path)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(name) = entry.file_name().to_str()
            {
                out.insert(name.to_owned(), std::fs::read(entry.path())?);
            }
        }
        Ok(out)
    } else if pack_path.is_file() {
        read_tar_gz(pack_path)
    } else {
        Err(FactError::NotFound(pack_path.display().to_string()))
    }
}

fn check_pack_version(ver: &str) -> FactResult<()> {
    let supported_major = PACK_SCHEMA_VERSION.split('.').next().unwrap_or("1");
    let got_major = ver.trim().split('.').next().unwrap_or("");
    if got_major != supported_major {
        return Err(FactError::PackIntegrity(format!(
            "incompatible pack_schema_version '{ver}' (supported major: {supported_major}.x)"
        )));
    }
    Ok(())
}

fn parse_jsonl<T: for<'de> Deserialize<'de>>(bytes: Option<&Vec<u8>>) -> FactResult<Vec<T>> {
    let Some(raw) = bytes else {
        return Ok(Vec::new());
    };
    let text = std::str::from_utf8(raw)
        .map_err(|e| FactError::PackIntegrity(format!("non-UTF-8 JSONL payload: {e}")))?;
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item: T = serde_json::from_str(trimmed).map_err(|e| {
            FactError::PackIntegrity(format!("invalid JSONL on line {}: {e}", idx + 1))
        })?;
        out.push(item);
    }
    Ok(out)
}

fn insert_imported_fact(conn: &Connection, fact: &FactRecord) -> FactResult<()> {
    conn.execute(
        "INSERT INTO facts(
            id, vault, visibility, kind, title, claim, excerpt,
            surface, surface_root, dimension, sub_anchors_json,
            scope_subject, scope_component, scope_version_range, scope_environment, scope_json,
            testability, verification_status, dispute_state, lifecycle,
            closure_proof, tested_scope, untested_gap, wait_condition, merged_into,
            skill_refs_json, tags_json, origin_key, origin_json, source_bundle_id,
            revision, content_sha256, reuse_count, positive_yield_cnt, misdirection_cnt,
            last_used_at, ext_json, created_at, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20,
            ?21, ?22, ?23, ?24, ?25,
            ?26, ?27, ?28, ?29, ?30,
            ?31, ?32, ?33, ?34, ?35,
            ?36, ?37, ?38, ?39
        )",
        params![
            fact.id,
            fact.vault,
            fact.visibility.as_str(),
            fact.kind.as_str(),
            fact.title,
            fact.claim,
            fact.excerpt,
            fact.surface,
            fact.surface_root,
            fact.dimension.as_str(),
            serde_json::to_string(&fact.sub_anchors)?,
            fact.scope.subject,
            fact.scope.component,
            fact.scope.version_range,
            fact.scope.environment,
            serde_json::to_string(&fact.scope)?,
            fact.testability.as_str(),
            fact.verification_status.as_str(),
            fact.dispute_state.as_str(),
            fact.lifecycle.as_str(),
            fact.closure_proof.map(crate::model::ClosureProofKind::as_str),
            fact.tested_scope,
            fact.untested_gap,
            fact.wait_condition,
            fact.merged_into,
            serde_json::to_string(&fact.skill_refs)?,
            serde_json::to_string(&fact.tags)?,
            fact.origin.origin_key,
            serde_json::to_string(&fact.origin)?,
            fact.source_bundle_id,
            fact.revision as i64,
            fact.content_sha256,
            fact.reuse_count as i64,
            fact.positive_yield_cnt as i64,
            fact.misdirection_cnt as i64,
            fact.last_used_at,
            serde_json::to_string(&fact.ext)?,
            fact.created_at,
            fact.updated_at,
        ],
    )?;
    if let Some(inserted) = load_fact_by_id(conn, &fact.id)? {
        upsert_fts_row(conn, &inserted)?;
    }
    Ok(())
}

fn update_imported_fact(
    conn: &Connection,
    existing: &FactRecord,
    incoming: &FactRecord,
) -> FactResult<()> {
    // Never downgrade a locally achieved IndependentlyReproduced tier on import.
    let status = if existing.verification_status == VerificationStatus::IndependentlyReproduced
        && incoming.verification_status != VerificationStatus::Refuted
    {
        VerificationStatus::IndependentlyReproduced
    } else {
        incoming.verification_status
    };
    conn.execute(
        "UPDATE facts SET title=?1, claim=?2, excerpt=?3, scope_subject=?4, scope_component=?5,
         scope_version_range=?6, scope_environment=?7, scope_json=?8, verification_status=?9,
         dispute_state=?10, lifecycle=?11, untested_gap=?12, revision=?13, content_sha256=?14,
         ext_json=?15, updated_at=?16 WHERE id=?17",
        params![
            incoming.title,
            incoming.claim,
            incoming.excerpt,
            incoming.scope.subject,
            incoming.scope.component,
            incoming.scope.version_range,
            incoming.scope.environment,
            serde_json::to_string(&incoming.scope)?,
            status.as_str(),
            incoming.dispute_state.as_str(),
            incoming.lifecycle.as_str(),
            incoming.untested_gap,
            incoming.revision.max(existing.revision) as i64,
            incoming.content_sha256,
            serde_json::to_string(&incoming.ext)?,
            incoming.updated_at,
            existing.id,
        ],
    )?;
    if let Some(updated) = load_fact_by_id(conn, &existing.id)? {
        upsert_fts_row(conn, &updated)?;
    }
    Ok(())
}

fn find_overlapping_opposing_facts(
    conn: &Connection,
    incoming: &FactRecord,
) -> FactResult<Vec<FactRecord>> {
    if incoming.surface.trim().is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {FACT_SELECT_COLS} FROM facts
         WHERE LOWER(surface) = LOWER(?1)
           AND dimension = ?2
           AND LOWER(scope_subject) = LOWER(?3)
           AND lifecycle = 'active'
           AND verification_status NOT IN ('refuted', 'superseded')"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![
                incoming.surface.trim(),
                incoming.dimension.as_str(),
                incoming.scope.subject.trim()
            ],
            map_fact_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(rows
        .into_iter()
        .filter(|local| is_opposing_kind(&local.kind, &incoming.kind))
        .collect())
}

fn is_opposing_kind(a: &FactKind, b: &FactKind) -> bool {
    let positive = |k: &FactKind| matches!(k, FactKind::Invariant | FactKind::Mechanism);
    (positive(a) && *b == FactKind::NegativeFinding)
        || (positive(b) && *a == FactKind::NegativeFinding)
}

fn mark_pair_contested(
    conn: &Connection,
    local: &FactRecord,
    imported: &FactRecord,
    bundle_id: &str,
    reason: &str,
    now: &str,
) -> FactResult<()> {
    conn.execute(
        "UPDATE facts SET dispute_state = 'contested', updated_at = ?1 WHERE id = ?2",
        params![now, local.id],
    )?;
    let _ = insert_edge_tx(
        conn,
        NewEdgeInput {
            vault: imported.vault.clone(),
            from_kind: NodeKind::Fact,
            from_id: imported.id.clone(),
            to_kind: NodeKind::Fact,
            to_id: local.id.clone(),
            relation_kind: RelationKind::Contradicts,
            fidelity: EdgeFidelity::Direct,
            group_key: None,
            evidence_id: None,
            constraint_keys: Vec::new(),
            status: EdgeStatus::Active,
            note: format!("{reason} (bundle: {bundle_id})"),
            properties: Default::default(),
            origin_key: format!("import:{bundle_id}"),
        },
        now,
    )?;
    let _ = insert_curation_row(
        conn,
        &local.vault,
        Some(&local.id),
        CurationKind::Dispute,
        Some(local.revision),
        Some(local.revision),
        &format!("import:{bundle_id}"),
        reason,
        json!({"conflicting_fact_id": imported.id, "bundle_id": bundle_id}),
        now,
    )?;
    Ok(())
}
