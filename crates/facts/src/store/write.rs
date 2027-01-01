//! Transactional write, revision, challenge, promotion, edge, and feedback operations.

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::dto::{FeedbackOutcome, NewAliasInput, NewEdgeInput, NewEvidenceInput, NewFactInput};
use crate::epistemic::{compute_content_sha256, enforce_record_gates};
use crate::error::{FactError, FactResult};
use crate::model::{
    CurationEvent, CurationKind, DisputeState, EntityAlias, EvidenceRef, FactRecord, OriginRef,
    RelationEdge, VerificationStatus,
};
use crate::surface::extract_surface_root;

use super::schema::{load_fact_by_id, upsert_fts_row};
use super::scorecard::{StatBump, bump_contributor_stat};

pub(crate) fn bump_ledger_version(conn: &Connection) -> FactResult<u64> {
    let current: u64 = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'ledger_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let next = current + 1;
    conn.execute(
        "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('ledger_version', ?1)",
        params![next.to_string()],
    )?;
    Ok(next)
}

pub(crate) fn record_fact(
    conn: &mut Connection,
    input: NewFactInput,
) -> FactResult<(FactRecord, Vec<String>)> {
    let gated = enforce_record_gates(&input)?;
    let now = Utc::now().to_rfc3339();
    let id = Uuid::new_v4().to_string();
    let vault = input.vault.trim().to_owned();
    let surface = input.surface.trim().to_owned();
    let surface_root = extract_surface_root(&surface);
    let sha = compute_content_sha256(
        &vault,
        &input.kind,
        input.title.trim(),
        input.claim.trim(),
        input.excerpt.as_deref(),
        &surface,
        &input.scope,
        input.tested_scope.as_deref(),
        input.untested_gap.as_deref(),
    );

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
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
            ?21, ?22, ?23, ?24, NULL,
            ?25, ?26, ?27, ?28, ?29,
            1, ?30, 0, 0, 0,
            NULL, ?31, ?32, ?32
        )",
        params![
            id,
            vault,
            input.visibility.as_str(),
            input.kind.as_str(),
            input.title.trim(),
            input.claim.trim(),
            input.excerpt,
            surface,
            surface_root,
            input.dimension.as_str(),
            serde_json::to_string(&input.sub_anchors)?,
            input.scope.subject.trim(),
            input.scope.component.trim(),
            input.scope.version_range.trim(),
            input.scope.environment.trim(),
            serde_json::to_string(&input.scope)?,
            input.testability.as_str(),
            gated.verification_status.as_str(),
            DisputeState::None.as_str(),
            gated.lifecycle.as_str(),
            gated.closure_proof.map(crate::model::ClosureProofKind::as_str),
            input.tested_scope,
            input.untested_gap,
            input.wait_condition,
            serde_json::to_string(&input.skill_refs)?,
            serde_json::to_string(&input.tags)?,
            input.origin.origin_key,
            serde_json::to_string(&input.origin)?,
            input.source_bundle_id,
            sha,
            serde_json::to_string(&input.ext)?,
            now,
        ],
    )?;

    for ev in &input.evidence {
        insert_evidence_row(&tx, &id, ev, &input.origin, &now)?;
    }

    let fact = load_fact_by_id(&tx, &id)?
        .ok_or_else(|| FactError::Storage("inserted fact missing inside tx".to_owned()))?;
    upsert_fts_row(&tx, &fact)?;

    let _ = insert_curation_row(
        &tx,
        &fact.vault,
        Some(&fact.id),
        CurationKind::Create,
        None,
        Some(1),
        &fact.origin.origin_key,
        "initial record",
        json!({
            "kind": fact.kind.as_str(),
            "verification_status": fact.verification_status.as_str(),
            "lifecycle": fact.lifecycle.as_str(),
            "notes": gated.notes,
        }),
        &now,
    )?;

    bump_contributor_stat(
        &tx,
        &fact.origin,
        StatBump {
            facts_created: 1,
            verified_count: i64::from(fact.verification_status == VerificationStatus::Verified),
            reproduced_count: i64::from(
                fact.verification_status == VerificationStatus::IndependentlyReproduced,
            ),
            ..Default::default()
        },
        &now,
    )?;
    bump_ledger_version(&tx)?;
    tx.commit()?;
    Ok((fact, gated.notes))
}

pub(crate) fn insert_evidence_row(
    conn: &Connection,
    fact_id: &str,
    ev: &NewEvidenceInput,
    origin: &OriginRef,
    now: &str,
) -> FactResult<EvidenceRef> {
    if ev.locator.trim().is_empty() {
        return Err(FactError::Validation(
            "evidence locator must not be empty".to_owned(),
        ));
    }
    let ev_id = Uuid::new_v4().to_string();
    let lineage = ev
        .upstream_lineage_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if !origin.session_id.trim().is_empty() {
                format!("session:{}:{}", origin.session_id.trim(), ev.locator.trim())
            } else {
                format!("origin:{}:{}", origin.origin_key.trim(), ev.locator.trim())
            }
        });
    conn.execute(
        "INSERT INTO evidence_refs(
            id, fact_id, relation, evidence_kind, locator, content_sha256, summary,
            upstream_lineage_key, origin_key, origin_json, retired, ext_json, recorded_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?12)",
        params![
            ev_id,
            fact_id,
            ev.relation.as_str(),
            ev.evidence_kind.as_str(),
            ev.locator.trim(),
            ev.content_sha256,
            ev.summary.trim(),
            lineage,
            origin.origin_key,
            serde_json::to_string(origin)?,
            serde_json::to_string(&ev.ext)?,
            now,
        ],
    )?;
    Ok(EvidenceRef {
        id: ev_id,
        fact_id: fact_id.to_owned(),
        relation: ev.relation,
        evidence_kind: ev.evidence_kind.clone(),
        locator: ev.locator.trim().to_owned(),
        content_sha256: ev.content_sha256.clone(),
        summary: ev.summary.trim().to_owned(),
        upstream_lineage_key: lineage,
        origin: origin.clone(),
        retired: false,
        ext: ev.ext.clone(),
        recorded_at: now.to_owned(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_curation_row(
    conn: &Connection,
    vault: &str,
    fact_id: Option<&str>,
    kind: CurationKind,
    from_rev: Option<u64>,
    to_rev: Option<u64>,
    actor: &str,
    reason: &str,
    diff: Value,
    now: &str,
) -> FactResult<CurationEvent> {
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO curation_log(
            id, vault, fact_id, kind, from_rev, to_rev, actor, reason, diff_json, recorded_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            vault,
            fact_id,
            kind.as_str(),
            from_rev.map(|v| v as i64),
            to_rev.map(|v| v as i64),
            actor,
            reason,
            serde_json::to_string(&diff)?,
            now,
        ],
    )?;
    Ok(CurationEvent {
        id,
        vault: vault.to_owned(),
        fact_id: fact_id.map(ToOwned::to_owned),
        kind,
        from_rev,
        to_rev,
        actor: actor.to_owned(),
        reason: reason.to_owned(),
        diff,
        recorded_at: now.to_owned(),
    })
}

pub(crate) fn add_edge(conn: &mut Connection, input: NewEdgeInput) -> FactResult<RelationEdge> {
    let now = Utc::now().to_rfc3339();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let edge = insert_edge_tx(&tx, input, &now)?;
    bump_ledger_version(&tx)?;
    tx.commit()?;
    Ok(edge)
}

pub(crate) fn insert_edge_tx(
    conn: &Connection,
    input: NewEdgeInput,
    now: &str,
) -> FactResult<RelationEdge> {
    if input.from_id.trim().is_empty() || input.to_id.trim().is_empty() {
        return Err(FactError::Validation(
            "edge from_id and to_id must not be empty".to_owned(),
        ));
    }
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO relation_edges(
            id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
            group_key, evidence_id, constraint_keys_json, status, note, properties_json,
            origin_key, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
        params![
            id,
            input.vault.trim(),
            input.from_kind.as_str(),
            input.from_id.trim(),
            input.to_kind.as_str(),
            input.to_id.trim(),
            input.relation_kind.as_str(),
            input.fidelity.as_str(),
            input.group_key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            input.evidence_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            serde_json::to_string(&input.constraint_keys)?,
            input.status.as_str(),
            input.note.trim(),
            serde_json::to_string(&input.properties)?,
            input.origin_key.trim(),
            now,
        ],
    )?;
    Ok(RelationEdge {
        id,
        vault: input.vault.trim().to_owned(),
        from_kind: input.from_kind,
        from_id: input.from_id.trim().to_owned(),
        to_kind: input.to_kind,
        to_id: input.to_id.trim().to_owned(),
        relation_kind: input.relation_kind,
        fidelity: input.fidelity,
        group_key: input
            .group_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        evidence_id: input
            .evidence_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        constraint_keys: input.constraint_keys,
        status: input.status,
        note: input.note.trim().to_owned(),
        properties: input.properties,
        origin_key: input.origin_key.trim().to_owned(),
        created_at: now.to_owned(),
        updated_at: now.to_owned(),
    })
}

pub(crate) fn upsert_alias(conn: &mut Connection, input: NewAliasInput) -> FactResult<EntityAlias> {
    if input.supersedes_prefix.trim().is_empty() || input.active_prefix.trim().is_empty() {
        return Err(FactError::Validation(
            "alias supersedes_prefix and active_prefix must not be empty".to_owned(),
        ));
    }
    let now = Utc::now().to_rfc3339();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let lv = bump_ledger_version(&tx)?;
    let existing_id: Option<String> = tx
        .query_row(
            "SELECT id FROM entity_aliases WHERE vault = ?1 AND supersedes_prefix = ?2 AND active_prefix = ?3",
            params![input.vault.trim(), input.supersedes_prefix.trim(), input.active_prefix.trim()],
            |r| r.get(0),
        )
        .optional()?;
    let id = existing_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    tx.execute(
        "INSERT OR REPLACE INTO entity_aliases(
            id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
            fingerprint_json, reason, ledger_version, ext_json, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '{}', ?10)",
        params![
            id,
            input.vault.trim(),
            input.supersedes_prefix.trim(),
            input.active_prefix.trim(),
            input.entity_kind.trim(),
            input.mutability.as_str(),
            serde_json::to_string(&input.fingerprint)?,
            input.reason.trim(),
            lv as i64,
            now,
        ],
    )?;
    tx.commit()?;
    Ok(EntityAlias {
        id,
        vault: input.vault.trim().to_owned(),
        supersedes_prefix: input.supersedes_prefix.trim().to_owned(),
        active_prefix: input.active_prefix.trim().to_owned(),
        entity_kind: input.entity_kind.trim().to_owned(),
        mutability: input.mutability,
        fingerprint: input.fingerprint,
        reason: input.reason.trim().to_owned(),
        ledger_version: lv,
        ext: Default::default(),
        updated_at: now,
    })
}

pub(crate) fn record_feedback(
    conn: &mut Connection,
    fact_id: &str,
    outcome: FeedbackOutcome,
    actor: &str,
    note: &str,
) -> FactResult<FactRecord> {
    let existing = load_fact_by_id(conn, fact_id)?
        .ok_or_else(|| FactError::NotFound(fact_id.to_owned()))?;
    let now = Utc::now().to_rfc3339();
    let (pos_delta, mis_delta, bump) = match outcome {
        FeedbackOutcome::HelpfulYield => (
            1i64,
            0i64,
            StatBump {
                reuse_hits: 1,
                downstream_yield: 1,
                ..Default::default()
            },
        ),
        FeedbackOutcome::Breakthrough => (
            2i64,
            0i64,
            StatBump {
                reuse_hits: 1,
                downstream_yield: 1,
                breakthroughs: 1,
                ..Default::default()
            },
        ),
        FeedbackOutcome::ScopeDrift => (
            0i64,
            0i64,
            StatBump {
                reuse_hits: 1,
                ..Default::default()
            },
        ),
        FeedbackOutcome::Misdirection => (
            0i64,
            1i64,
            StatBump {
                reuse_hits: 1,
                misdirection_events: 1,
                ..Default::default()
            },
        ),
    };

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE facts SET reuse_count = reuse_count + 1,
         positive_yield_cnt = positive_yield_cnt + ?1,
         misdirection_cnt = misdirection_cnt + ?2,
         last_used_at = ?3
         WHERE id = ?4",
        params![pos_delta, mis_delta, now, existing.id],
    )?;
    bump_contributor_stat(&tx, &existing.origin, bump, &now)?;
    let _ = insert_curation_row(
        &tx,
        &existing.vault,
        Some(&existing.id),
        CurationKind::Feedback,
        Some(existing.revision),
        Some(existing.revision),
        actor,
        if note.trim().is_empty() {
            "downstream feedback"
        } else {
            note.trim()
        },
        json!({"outcome": outcome}),
        &now,
    )?;
    tx.commit()?;
    load_fact_by_id(conn, &existing.id)?.ok_or_else(|| FactError::NotFound(existing.id))
}
