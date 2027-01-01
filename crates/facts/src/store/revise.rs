//! Structured fact revision, evidence addition, challenge/dispute, verification, refutation,
//! supersession, promotion, and cross-vault challenge firewall.

use chrono::Utc;
use rusqlite::{Connection, params};
use serde_json::json;

use crate::dto::{
    NewEdgeInput, NewEvidenceInput, NewFactInput, ReviseAction, ReviseFactOutcome,
    ReviseFactRequest,
};
use crate::epistemic::{
    ChallengeDisposition, compute_content_sha256, count_independent_lineages,
    evaluate_challenge_transition,
};
use crate::error::{FactError, FactResult};
use crate::model::{
    CurationKind, DisputeState, EdgeFidelity, EdgeStatus, EvidenceRelation, FactKind, FactRecord,
    LifecycleState, NodeKind, OriginRef, OutcomeClass, RelationKind, VerificationStatus,
    Visibility,
};

use super::schema::{load_evidence_for_fact, load_fact_by_id, upsert_fts_row};
use super::scorecard::{StatBump, bump_contributor_stat};
use super::write::{
    bump_ledger_version, insert_curation_row, insert_edge_tx, insert_evidence_row, record_fact,
};

pub(crate) fn revise_fact(
    conn: &mut Connection,
    req: ReviseFactRequest,
) -> FactResult<ReviseFactOutcome> {
    if req.reason.trim().is_empty() {
        return Err(FactError::Validation(
            "revision reason must not be empty".to_owned(),
        ));
    }
    let existing = load_fact_by_id(conn, &req.fact_id)?
        .ok_or_else(|| FactError::NotFound(req.fact_id.clone()))?;

    let cross_vault = req
        .authorized_write_vault
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .is_some_and(|w| w != existing.vault);

    // Cross-vault firewall: non-human callers cannot directly mutate facts outside their write_vault.
    // Challenges are redirected into a staged cross-vault counter-fact + Contradicts edge.
    if cross_vault && !req.actor.is_human {
        return match req.action {
            ReviseAction::Challenge {
                evidence,
                challenger_write_vault,
                ..
            } => {
                let target_write = challenger_write_vault
                    .or(req.authorized_write_vault.clone())
                    .unwrap_or_else(|| "staged".to_owned());
                stage_cross_vault_challenge(
                    conn,
                    &existing,
                    &req.actor,
                    &req.reason,
                    evidence,
                    &target_write,
                )
            }
            _ => Err(FactError::PermissionDenied(format!(
                "caller authorized for vault '{}' cannot directly mutate fact '{}' in vault '{}'; submit a challenge or promote via human review",
                req.authorized_write_vault.as_deref().unwrap_or(""),
                existing.id,
                existing.vault
            ))),
        };
    }

    let now = Utc::now().to_rfc3339();
    let old_rev = existing.revision;
    let new_rev = old_rev + 1;
    let mut notes = Vec::new();
    let mut created_edge_id = None;

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (curation_kind, diff_val) = match req.action {
        ReviseAction::UpdateClaim {
            new_claim,
            new_title,
            new_scope,
            new_untested_gap,
        } => {
            if new_claim.trim().is_empty() {
                return Err(FactError::Validation(
                    "new_claim must not be empty".to_owned(),
                ));
            }
            let title = new_title.unwrap_or_else(|| existing.title.clone());
            let scope = new_scope.unwrap_or_else(|| existing.scope.clone());
            let gap = new_untested_gap.or_else(|| existing.untested_gap.clone());
            let sha = compute_content_sha256(
                &existing.vault,
                &existing.kind,
                title.trim(),
                new_claim.trim(),
                existing.excerpt.as_deref(),
                &existing.surface,
                &scope,
                existing.tested_scope.as_deref(),
                gap.as_deref(),
            );
            tx.execute(
                "UPDATE facts SET title=?1, claim=?2, scope_subject=?3, scope_component=?4,
                 scope_version_range=?5, scope_environment=?6, scope_json=?7, untested_gap=?8,
                 revision=?9, content_sha256=?10, updated_at=?11 WHERE id=?12",
                params![
                    title.trim(),
                    new_claim.trim(),
                    scope.subject.trim(),
                    scope.component.trim(),
                    scope.version_range.trim(),
                    scope.environment.trim(),
                    serde_json::to_string(&scope)?,
                    gap,
                    new_rev as i64,
                    sha,
                    now,
                    existing.id,
                ],
            )?;
            (
                CurationKind::Revise,
                json!({"old_claim": existing.claim, "new_claim": new_claim.trim()}),
            )
        }
        ReviseAction::AddEvidence {
            evidence,
            host_verified,
        } => {
            let inserted = insert_evidence_row(&tx, &existing.id, &evidence, &req.actor, &now)?;
            let all_ev = load_evidence_for_fact(&tx, &existing.id)?;
            let lineages = count_independent_lineages(&all_ev);
            let mut next_status = existing.verification_status;
            let mut kind = CurationKind::Revise;

            if evidence.relation == EvidenceRelation::Supports {
                if lineages >= 2 && existing.verification_status != VerificationStatus::Refuted {
                    next_status = VerificationStatus::IndependentlyReproduced;
                    kind = CurationKind::Reproduce;
                    notes.push(format!(
                        "promoted to independently_reproduced ({lineages} distinct lineages)"
                    ));
                } else if (host_verified || req.actor.is_human)
                    && matches!(
                        existing.verification_status,
                        VerificationStatus::Hypothesis | VerificationStatus::Observed
                    )
                {
                    next_status = VerificationStatus::Verified;
                    kind = CurationKind::Verify;
                }
            }

            tx.execute(
                "UPDATE facts SET verification_status=?1, revision=?2, updated_at=?3 WHERE id=?4",
                params![next_status.as_str(), new_rev as i64, now, existing.id],
            )?;

            if next_status == VerificationStatus::IndependentlyReproduced
                && existing.verification_status != VerificationStatus::IndependentlyReproduced
            {
                bump_contributor_stat(
                    &tx,
                    &existing.origin,
                    StatBump {
                        reproduced_count: 1,
                        ..Default::default()
                    },
                    &now,
                )?;
            }

            (
                kind,
                json!({
                    "evidence_id": inserted.id,
                    "independent_lineages": lineages,
                    "status": next_status.as_str(),
                }),
            )
        }
        ReviseAction::Challenge {
            mut evidence,
            host_verified,
            same_scope_override,
            ..
        } => {
            evidence.relation = EvidenceRelation::Refutes;
            let inserted = insert_evidence_row(&tx, &existing.id, &evidence, &req.actor, &now)?;
            let disposition = evaluate_challenge_transition(
                existing.verification_status,
                req.actor.is_human,
                host_verified,
                same_scope_override,
            );
            match disposition {
                ChallengeDisposition::MarkContested => {
                    tx.execute(
                        "UPDATE facts SET dispute_state=?1, revision=?2, updated_at=?3 WHERE id=?4",
                        params![
                            DisputeState::Contested.as_str(),
                            new_rev as i64,
                            now,
                            existing.id
                        ],
                    )?;
                    notes.push(
                        "marked fact contested; prior claim and counter-evidence coexist"
                            .to_owned(),
                    );
                    (
                        CurationKind::Challenge,
                        json!({"evidence_id": inserted.id, "dispute_state": "contested"}),
                    )
                }
                ChallengeDisposition::RefuteExisting => {
                    tx.execute(
                        "UPDATE facts SET verification_status=?1, dispute_state=?2, revision=?3, updated_at=?4 WHERE id=?5",
                        params![
                            VerificationStatus::Refuted.as_str(),
                            DisputeState::Resolved.as_str(),
                            new_rev as i64,
                            now,
                            existing.id,
                        ],
                    )?;
                    bump_contributor_stat(
                        &tx,
                        &existing.origin,
                        StatBump {
                            contradicted_rejects: 1,
                            ..Default::default()
                        },
                        &now,
                    )?;
                    notes.push(
                        "refuted fact based on deterministic/human same-scope counter-evidence"
                            .to_owned(),
                    );
                    (
                        CurationKind::Refute,
                        json!({"evidence_id": inserted.id, "verification_status": "refuted"}),
                    )
                }
            }
        }
        ReviseAction::Verify { evidence } => {
            if let Some(ev) = evidence {
                let _ = insert_evidence_row(&tx, &existing.id, &ev, &req.actor, &now)?;
            }
            let next_status = if existing.verification_status
                == VerificationStatus::IndependentlyReproduced
            {
                VerificationStatus::IndependentlyReproduced
            } else {
                VerificationStatus::Verified
            };
            tx.execute(
                "UPDATE facts SET verification_status=?1, lifecycle=?2, revision=?3, updated_at=?4 WHERE id=?5",
                params![
                    next_status.as_str(),
                    LifecycleState::Active.as_str(),
                    new_rev as i64,
                    now,
                    existing.id
                ],
            )?;
            if !existing.verification_status.is_verified_tier() {
                bump_contributor_stat(
                    &tx,
                    &existing.origin,
                    StatBump {
                        verified_count: 1,
                        ..Default::default()
                    },
                    &now,
                )?;
            }
            (CurationKind::Verify, json!({"status": next_status.as_str()}))
        }
        ReviseAction::Refute { evidence } => {
            if let Some(mut ev) = evidence {
                ev.relation = EvidenceRelation::Refutes;
                let _ = insert_evidence_row(&tx, &existing.id, &ev, &req.actor, &now)?;
            }
            tx.execute(
                "UPDATE facts SET verification_status=?1, dispute_state=?2, revision=?3, updated_at=?4 WHERE id=?5",
                params![
                    VerificationStatus::Refuted.as_str(),
                    DisputeState::Resolved.as_str(),
                    new_rev as i64,
                    now,
                    existing.id
                ],
            )?;
            bump_contributor_stat(
                &tx,
                &existing.origin,
                StatBump {
                    contradicted_rejects: 1,
                    ..Default::default()
                },
                &now,
            )?;
            (CurationKind::Refute, json!({"status": "refuted"}))
        }
        ReviseAction::Retract => {
            tx.execute(
                "UPDATE facts SET lifecycle=?1, revision=?2, updated_at=?3 WHERE id=?4",
                params![
                    LifecycleState::Archived.as_str(),
                    new_rev as i64,
                    now,
                    existing.id
                ],
            )?;
            (CurationKind::Retract, json!({"lifecycle": "archived"}))
        }
        ReviseAction::Supersede {
            replacement_fact_id,
        } => {
            let Some(replacement) = load_fact_by_id(&tx, &replacement_fact_id)? else {
                return Err(FactError::NotFound(replacement_fact_id));
            };
            let canonical_repl_id = replacement.id;
            tx.execute(
                "UPDATE facts SET verification_status=?1, merged_into=?2, revision=?3, updated_at=?4 WHERE id=?5",
                params![
                    VerificationStatus::Superseded.as_str(),
                    canonical_repl_id,
                    new_rev as i64,
                    now,
                    existing.id
                ],
            )?;
            let edge = insert_edge_tx(
                &tx,
                NewEdgeInput {
                    vault: existing.vault.clone(),
                    from_kind: NodeKind::Fact,
                    from_id: canonical_repl_id.clone(),
                    to_kind: NodeKind::Fact,
                    to_id: existing.id.clone(),
                    relation_kind: RelationKind::Supersedes,
                    fidelity: EdgeFidelity::Direct,
                    group_key: None,
                    evidence_id: None,
                    constraint_keys: Vec::new(),
                    status: EdgeStatus::Active,
                    note: req.reason.clone(),
                    properties: Default::default(),
                    origin_key: req.actor.origin_key.clone(),
                },
                &now,
            )?;
            created_edge_id = Some(edge.id);
            (
                CurationKind::Supersede,
                json!({"replacement_fact_id": canonical_repl_id}),
            )
        }
        ReviseAction::Promote {
            target_vault,
            visibility,
        } => {
            let tv = target_vault.trim();
            if tv.is_empty() {
                return Err(FactError::Validation(
                    "target_vault must not be empty".to_owned(),
                ));
            }
            let next_vis = visibility.unwrap_or(existing.visibility);
            let next_hash = crate::epistemic::compute_content_sha256(
                tv,
                &existing.kind,
                &existing.title,
                &existing.claim,
                existing.excerpt.as_deref(),
                &existing.surface,
                &existing.scope,
                existing.tested_scope.as_deref(),
                existing.untested_gap.as_deref(),
            );
            tx.execute(
                "UPDATE facts SET vault=?1, visibility=?2, lifecycle=?3, revision=?4, content_sha256=?5, updated_at=?6 WHERE id=?7",
                params![
                    tv,
                    next_vis.as_str(),
                    LifecycleState::Active.as_str(),
                    new_rev as i64,
                    next_hash,
                    now,
                    existing.id
                ],
            )?;
            tx.execute(
                "UPDATE relation_edges SET vault=?1, updated_at=?2 WHERE (from_id=?3 OR to_id=?3) AND vault=?4",
                params![tv, now, existing.id, existing.vault],
            )?;
            (
                CurationKind::Promote,
                json!({"from_vault": existing.vault, "to_vault": tv, "visibility": next_vis.as_str()}),
            )
        }
        ReviseAction::ApproveStaged { mark_verified } => {
            let next_status = if mark_verified && !existing.verification_status.is_verified_tier() {
                VerificationStatus::Verified
            } else {
                existing.verification_status
            };
            tx.execute(
                "UPDATE facts SET lifecycle=?1, verification_status=?2, revision=?3, updated_at=?4 WHERE id=?5",
                params![
                    LifecycleState::Active.as_str(),
                    next_status.as_str(),
                    new_rev as i64,
                    now,
                    existing.id
                ],
            )?;
            (
                CurationKind::Reopen,
                json!({"lifecycle": "active", "verification_status": next_status.as_str()}),
            )
        }
        ReviseAction::LinkEdge {
            to_id,
            to_kind,
            relation_kind,
            fidelity,
            group_key,
            note,
        } => {
            let edge = insert_edge_tx(
                &tx,
                NewEdgeInput {
                    vault: existing.vault.clone(),
                    from_kind: NodeKind::Fact,
                    from_id: existing.id.clone(),
                    to_kind,
                    to_id: to_id.clone(),
                    relation_kind: relation_kind.clone(),
                    fidelity,
                    group_key,
                    evidence_id: None,
                    constraint_keys: Vec::new(),
                    status: EdgeStatus::Active,
                    note,
                    properties: Default::default(),
                    origin_key: req.actor.origin_key.clone(),
                },
                &now,
            )?;
            created_edge_id = Some(edge.id.clone());
            tx.execute(
                "UPDATE facts SET revision=?1, updated_at=?2 WHERE id=?3",
                params![new_rev as i64, now, existing.id],
            )?;
            (
                CurationKind::Revise,
                json!({"linked_edge_id": edge.id, "to_id": to_id, "relation_kind": relation_kind.as_str()}),
            )
        }
    };

    let updated = load_fact_by_id(&tx, &existing.id)?
        .ok_or_else(|| FactError::NotFound(existing.id.clone()))?;
    upsert_fts_row(&tx, &updated)?;

    let event = insert_curation_row(
        &tx,
        &updated.vault,
        Some(&updated.id),
        curation_kind,
        Some(old_rev),
        Some(updated.revision),
        &req.actor.origin_key,
        req.reason.trim(),
        diff_val,
        &now,
    )?;
    bump_ledger_version(&tx)?;
    tx.commit()?;

    Ok(ReviseFactOutcome {
        fact: updated,
        event,
        created_fact_id: None,
        created_edge_id,
        cross_vault_staged: false,
        notes,
    })
}

fn stage_cross_vault_challenge(
    conn: &mut Connection,
    target: &FactRecord,
    actor: &OriginRef,
    reason: &str,
    mut evidence: NewEvidenceInput,
    write_vault: &str,
) -> FactResult<ReviseFactOutcome> {
    let now = Utc::now().to_rfc3339();
    evidence.relation = EvidenceRelation::Refutes;
    let counter_input = NewFactInput {
        vault: write_vault.to_owned(),
        visibility: Visibility::Private,
        kind: FactKind::Hypothesis,
        title: format!("Cross-vault challenge to '{}'", target.title),
        claim: format!(
            "Counter-evidence challenge against fact {} ({}): {}",
            target.id, target.vault, reason
        ),
        excerpt: None,
        surface: target.surface.clone(),
        dimension: target.dimension,
        sub_anchors: target.sub_anchors.clone(),
        scope: target.scope.clone(),
        testability: target.testability,
        requested_status: Some(VerificationStatus::Observed),
        lifecycle: Some(LifecycleState::Staged),
        closure_proof: None,
        tested_scope: None,
        untested_gap: None,
        outcome_class: OutcomeClass::TargetBehavior,
        wait_condition: None,
        skill_refs: Vec::new(),
        tags: vec!["cross_vault_challenge".to_owned()],
        origin: actor.clone(),
        evidence: vec![evidence],
        host_verified_evidence: false,
        source_bundle_id: None,
        ext: Default::default(),
    };
    let (counter_fact, mut notes) = record_fact(conn, counter_input)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let edge = insert_edge_tx(
        &tx,
        NewEdgeInput {
            vault: write_vault.to_owned(),
            from_kind: NodeKind::Fact,
            from_id: counter_fact.id.clone(),
            to_kind: NodeKind::Fact,
            to_id: target.id.clone(),
            relation_kind: RelationKind::Contradicts,
            fidelity: EdgeFidelity::Direct,
            group_key: None,
            evidence_id: None,
            constraint_keys: Vec::new(),
            status: EdgeStatus::Active,
            note: reason.to_owned(),
            properties: Default::default(),
            origin_key: actor.origin_key.clone(),
        },
        &now,
    )?;
    let event = insert_curation_row(
        &tx,
        write_vault,
        Some(&counter_fact.id),
        CurationKind::Challenge,
        None,
        Some(1),
        &actor.origin_key,
        reason,
        json!({"target_fact_id": target.id, "target_vault": target.vault, "edge_id": edge.id}),
        &now,
    )?;
    bump_ledger_version(&tx)?;
    tx.commit()?;

    notes.push(format!(
        "cross-vault firewall preserved target fact '{}' in '{}'; staged challenge '{}' in '{}'",
        target.id, target.vault, counter_fact.id, write_vault
    ));
    Ok(ReviseFactOutcome {
        fact: target.clone(),
        event,
        created_fact_id: Some(counter_fact.id),
        created_edge_id: Some(edge.id),
        cross_vault_staged: true,
        notes,
    })
}
