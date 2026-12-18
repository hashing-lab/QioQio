//! Strictly read-only harvester from an `M14` `blackboard.db` (SQLite `SQLITE_OPEN_READ_ONLY`).
//!
//! Maps intra-session M14 records into domain-agnostic cross-session facts:
//! - Active `frontier/evidence/*` -> `Mechanism` / `Observation` (deterministic deliverables
//!   graduate to `Active + Verified`; others enter `Staged + Observed` for review).
//! - Active `frontier/invariant/*` -> `Invariant` (`Staged` by default unless `activate_invariants`).
//! - `frontier/brief/*` `disproved_boundaries` -> `NegativeFinding` (`BoundedSample`, preserving
//!   `tested_scope` and untruncated `untested_gap`).
//! - `frontier/reachability/*` -> `RelationEdge` (`Reaches`).
//! - `frontier/alias_overlay/*` -> `EntityAlias`.
//! - `frontier/meta/council_scoreboard` -> incremental `contributor_stats`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dto::{NewAliasInput, NewEdgeInput, NewEvidenceInput, NewFactInput};
use crate::error::{FactError, FactResult};
use crate::model::{
    AnalysisAspect, ClosureProofKind, EdgeFidelity, EdgeStatus, EntityMutability, EvidenceKind,
    EvidenceRelation, FactKind, LifecycleState, NodeKind, OriginRef, OutcomeClass, RelationKind,
    ScopeSpec, Testability, VerificationStatus, Visibility,
};
use crate::store::FactStore;
use crate::store::scorecard::{StatBump, bump_contributor_stat};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct M14HarvestOptions {
    pub target_vault: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub version_range: String,
    #[serde(default)]
    pub visibility: Visibility,
    /// When true, harvested invariants enter `Active` directly instead of `Staged` review queue.
    #[serde(default)]
    pub activate_invariants: bool,
    /// Optional provenance label (e.g. session ID or run folder name).
    #[serde(default)]
    pub session_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct M14HarvestReport {
    pub source_db: String,
    pub target_vault: String,
    pub evidence_facts_harvested: usize,
    pub invariants_harvested: usize,
    pub negative_boundaries_harvested: usize,
    pub edges_harvested: usize,
    pub aliases_harvested: usize,
    pub council_seats_synced: usize,
    pub skipped_retired_or_empty: usize,
}

/// Harvests structured findings from an `M14` `blackboard.db` strictly read-only.
pub fn harvest_from_m14_blackboard(
    store: &FactStore,
    m14_db_path: &Path,
    opts: &M14HarvestOptions,
) -> FactResult<M14HarvestReport> {
    if !m14_db_path.is_file() {
        return Err(FactError::NotFound(m14_db_path.display().to_string()));
    }
    if opts.target_vault.trim().is_empty() {
        return Err(FactError::Validation(
            "target_vault must not be empty".to_owned(),
        ));
    }

    let ro = Connection::open_with_flags(
        m14_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = ro.busy_timeout(std::time::Duration::from_millis(500));

    let mut stmt = ro.prepare(
        "SELECT key, value_json, author, updated_at FROM bb_entries
         WHERE key LIKE 'frontier/%' ORDER BY key ASC",
    )?;
    let rows: Vec<(String, String, String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut report = M14HarvestReport {
        source_db: m14_db_path.display().to_string(),
        target_vault: opts.target_vault.clone(),
        ..Default::default()
    };
    let source_tag = format!("m14:{}", m14_db_path.display());
    let base_scope = ScopeSpec {
        subject: opts.subject.clone(),
        component: opts.component.clone(),
        version_range: opts.version_range.clone(),
        environment: String::new(),
        preconditions: Vec::new(),
        attributes: BTreeMap::new(),
    };

    for (key, val_raw, author, _updated_at) in rows {
        let Ok(obj) = serde_json::from_str::<Value>(&val_raw) else {
            report.skipped_retired_or_empty += 1;
            continue;
        };
        let Some(map) = obj.as_object() else {
            report.skipped_retired_or_empty += 1;
            continue;
        };

        if key.starts_with("frontier/evidence/") {
            if is_retired_entry(map) {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let summary = first_str(map, &["summary", "claim", "detail", "content"]).unwrap_or("");
            if summary.is_empty() {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let ev_kind_raw = first_str(map, &["kind", "evidence_kind"]).unwrap_or("observation");
            let is_det_verified = matches!(
                ev_kind_raw.to_ascii_lowercase().as_str(),
                "verified_deliverable" | "externally_verified_deliverable"
            );
            let fact_kind = match ev_kind_raw.to_ascii_lowercase().as_str() {
                "interesting_primitive" | "verified_deliverable" | "externally_verified_deliverable" => {
                    FactKind::Mechanism
                }
                _ => FactKind::Observation,
            };
            let surface = first_str(map, &["surface", "surface_key", "carrier_key"])
                .unwrap_or("")
                .to_owned();
            let ev_id = first_str(map, &["evidence_event_id", "event_id"]).unwrap_or(&key);
            let locator = match first_str(map, &["spill_path"]) {
                Some(sp) if !sp.is_empty() => format!("m14://{ev_id}#{sp}"),
                _ => format!("m14://{ev_id}"),
            };
            let title: String = summary.chars().take(96).collect();
            let origin = origin_from_author(&author, &opts.session_label);
            let input = NewFactInput {
                vault: opts.target_vault.clone(),
                visibility: opts.visibility,
                kind: fact_kind,
                title,
                claim: summary.to_owned(),
                excerpt: None,
                surface,
                dimension: AnalysisAspect::StructureAndSurface,
                sub_anchors: Vec::new(),
                scope: base_scope.clone(),
                testability: Testability::TestableNow,
                requested_status: Some(if is_det_verified {
                    VerificationStatus::Verified
                } else {
                    VerificationStatus::Observed
                }),
                lifecycle: Some(if is_det_verified {
                    LifecycleState::Active
                } else {
                    LifecycleState::Staged
                }),
                closure_proof: None,
                tested_scope: None,
                untested_gap: None,
                outcome_class: OutcomeClass::TargetBehavior,
                wait_condition: None,
                skill_refs: Vec::new(),
                tags: vec!["harvested_m14".to_owned(), ev_kind_raw.to_owned()],
                origin,
                evidence: vec![NewEvidenceInput {
                    relation: EvidenceRelation::Supports,
                    evidence_kind: if is_det_verified {
                        EvidenceKind::DeterministicCheck
                    } else {
                        EvidenceKind::RuntimeTrace
                    },
                    locator,
                    content_sha256: None,
                    summary: format!("Harvested from M14 key {key}"),
                    upstream_lineage_key: Some(format!("m14:{}:{}", opts.session_label, ev_id)),
                    ext: BTreeMap::new(),
                }],
                host_verified_evidence: is_det_verified,
                source_bundle_id: Some(source_tag.clone()),
                ext: BTreeMap::new(),
            };
            if store.record_fact(input).is_ok() {
                report.evidence_facts_harvested += 1;
            }
        } else if key.starts_with("frontier/invariant/") {
            if is_retired_entry(map) {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let rule = first_str(map, &["rule", "claim"]).unwrap_or("");
            if rule.is_empty() {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let inv_key = first_str(map, &["key"]).unwrap_or(&key);
            let input = NewFactInput {
                vault: opts.target_vault.clone(),
                visibility: opts.visibility,
                kind: FactKind::Invariant,
                title: format!("Invariant: {inv_key}"),
                claim: rule.to_owned(),
                excerpt: None,
                surface: first_str(map, &["scope", "surface"]).unwrap_or(inv_key).to_owned(),
                dimension: AnalysisAspect::StateAndIdentity,
                sub_anchors: vec![inv_key.to_owned()],
                scope: base_scope.clone(),
                testability: Testability::TestableNow,
                requested_status: Some(VerificationStatus::Observed),
                lifecycle: Some(if opts.activate_invariants {
                    LifecycleState::Active
                } else {
                    LifecycleState::Staged
                }),
                closure_proof: None,
                tested_scope: None,
                untested_gap: None,
                outcome_class: OutcomeClass::TargetBehavior,
                wait_condition: None,
                skill_refs: Vec::new(),
                tags: vec!["harvested_m14".to_owned(), "invariant".to_owned()],
                origin: origin_from_author(&author, &opts.session_label),
                evidence: vec![NewEvidenceInput {
                    relation: EvidenceRelation::Supports,
                    evidence_kind: EvidenceKind::RuntimeTrace,
                    locator: format!("m14://{key}"),
                    content_sha256: None,
                    summary: format!("Harvested active M14 invariant '{inv_key}'"),
                    upstream_lineage_key: Some(format!("m14:{}:{}", opts.session_label, key)),
                    ext: BTreeMap::new(),
                }],
                host_verified_evidence: false,
                source_bundle_id: Some(source_tag.clone()),
                ext: BTreeMap::new(),
            };
            if store.record_fact(input).is_ok() {
                report.invariants_harvested += 1;
            }
        } else if key.starts_with("frontier/brief/") {
            let surface = first_str(map, &["carrier_key", "carrier", "surface"])
                .unwrap_or("")
                .to_owned();
            if let Some(boundaries) = map.get("disproved_boundaries").and_then(|v| v.as_array()) {
                for (idx, item) in boundaries.iter().enumerate() {
                    let (claim, tested, gap) = extract_disproved_boundary(item);
                    if claim.is_empty() {
                        continue;
                    }
                    let title: String = claim.chars().take(96).collect();
                    let input = NewFactInput {
                        vault: opts.target_vault.clone(),
                        visibility: opts.visibility,
                        kind: FactKind::NegativeFinding,
                        title,
                        claim,
                        excerpt: None,
                        surface: surface.clone(),
                        dimension: AnalysisAspect::StructureAndSurface,
                        sub_anchors: Vec::new(),
                        scope: base_scope.clone(),
                        testability: Testability::TestableNow,
                        requested_status: Some(VerificationStatus::Observed),
                        lifecycle: Some(LifecycleState::Staged),
                        closure_proof: Some(ClosureProofKind::BoundedSample),
                        tested_scope: Some(tested),
                        untested_gap: Some(gap),
                        outcome_class: OutcomeClass::TargetBehavior,
                        wait_condition: None,
                        skill_refs: Vec::new(),
                        tags: vec!["harvested_m14".to_owned(), "bounded_boundary".to_owned()],
                        origin: origin_from_author(&author, &opts.session_label),
                        evidence: vec![NewEvidenceInput {
                            relation: EvidenceRelation::Supports,
                            evidence_kind: EvidenceKind::RuntimeTrace,
                            locator: format!("m14://{key}#boundary-{idx}"),
                            content_sha256: None,
                            summary: "Harvested bounded disproved boundary from M14 CarrierBrief"
                                .to_owned(),
                            upstream_lineage_key: Some(format!(
                                "m14:{}:{}:{}",
                                opts.session_label, key, idx
                            )),
                            ext: BTreeMap::new(),
                        }],
                        host_verified_evidence: false,
                        source_bundle_id: Some(source_tag.clone()),
                        ext: BTreeMap::new(),
                    };
                    if store.record_fact(input).is_ok() {
                        report.negative_boundaries_harvested += 1;
                    }
                }
            }
        } else if key.starts_with("frontier/reachability/") {
            let status = first_str(map, &["status"]).unwrap_or("active");
            let to_entity = first_str(map, &["to_entity"]).unwrap_or("");
            if to_entity.is_empty() || status.eq_ignore_ascii_case("retired") {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let from_entity = first_str(map, &["from_entity"]).unwrap_or("__origin__");
            let fidelity = EdgeFidelity::parse_str(
                first_str(map, &["fidelity"]).unwrap_or("stateless_forward"),
            );
            let constraint_keys: Vec<String> = map
                .get("constraint_keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let edge_in = NewEdgeInput {
                vault: opts.target_vault.clone(),
                from_kind: NodeKind::Entity,
                from_id: from_entity.to_owned(),
                to_kind: NodeKind::Entity,
                to_id: to_entity.to_owned(),
                relation_kind: RelationKind::Reaches,
                fidelity,
                group_key: None,
                evidence_id: None,
                constraint_keys,
                status: EdgeStatus::parse_str(status),
                note: first_str(map, &["lease_id"]).unwrap_or("").to_owned(),
                properties: BTreeMap::new(),
                origin_key: origin_from_author(&author, &opts.session_label).origin_key,
            };
            if store.add_edge(edge_in).is_ok() {
                report.edges_harvested += 1;
            }
        } else if key.starts_with("frontier/alias_overlay/") {
            let sup = first_str(map, &["supersedes_prefix"]).unwrap_or("");
            let act = first_str(map, &["active_prefix"]).unwrap_or("");
            if sup.is_empty() || act.is_empty() {
                report.skipped_retired_or_empty += 1;
                continue;
            }
            let al_in = NewAliasInput {
                vault: opts.target_vault.clone(),
                supersedes_prefix: sup.to_owned(),
                active_prefix: act.to_owned(),
                entity_kind: "surface_prefix".to_owned(),
                mutability: EntityMutability::Stable,
                fingerprint: BTreeMap::new(),
                reason: first_str(map, &["reason"]).unwrap_or("").to_owned(),
            };
            if store.upsert_alias(al_in).is_ok() {
                report.aliases_harvested += 1;
            }
        } else if key == "frontier/meta/council_scoreboard"
            && let Some(seats) = map.get("seats").and_then(|v| v.as_object())
        {
            let now = Utc::now().to_rfc3339();
            let conn = store.lock_conn()?;
            for (sk, sv) in seats {
                let Some(sm) = sv.as_object() else { continue };
                let origin = OriginRef {
                    origin_key: sk.clone(),
                    model: first_str(sm, &["model"]).unwrap_or("").to_owned(),
                    role: first_str(sm, &["role"]).unwrap_or("").to_owned(),
                    session_id: opts.session_label.clone(),
                    agent_id: first_str(sm, &["seat_id"]).unwrap_or("").to_owned(),
                    is_human: false,
                };
                let bump = StatBump {
                    reuse_hits: get_i64(sm, "executed_slices"),
                    downstream_yield: get_i64(sm, "yield_slices"),
                    breakthroughs: get_i64(sm, "breakthrough_slices"),
                    contradicted_rejects: get_i64(sm, "rejected_contradicts_evidence"),
                    misdirection_events: get_i64(sm, "misdirection_slices"),
                    ..Default::default()
                };
                if bump_contributor_stat(&conn, &origin, bump, &now).is_ok() {
                    report.council_seats_synced += 1;
                }
            }
        }
    }

    Ok(report)
}

fn is_retired_entry(map: &serde_json::Map<String, Value>) -> bool {
    if map.get("retired").and_then(Value::as_bool).unwrap_or(false) {
        return true;
    }
    matches!(
        map.get("status")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("retired" | "superseded")
    )
}

fn first_str<'a>(map: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = map.get(*k).and_then(Value::as_str).map(str::trim)
            && !s.is_empty()
        {
            return Some(s);
        }
    }
    None
}

fn get_i64(map: &serde_json::Map<String, Value>, key: &str) -> i64 {
    map.get(key).and_then(Value::as_i64).unwrap_or(0).max(0)
}

fn origin_from_author(author: &str, session_label: &str) -> OriginRef {
    let clean = author.trim();
    if clean.is_empty() {
        OriginRef::agent("m14", "harvest", session_label, "m14_harvester")
    } else {
        OriginRef::agent(clean, "m14", session_label, clean)
    }
}

fn extract_disproved_boundary(item: &Value) -> (String, String, String) {
    if let Some(s) = item.as_str() {
        let clean = s.trim();
        return (
            clean.to_owned(),
            "legacy M14 CarrierBrief disproved boundary (unstructured)".to_owned(),
            "untested_gap not specified in legacy boundary string; re-audit before assuming completeness"
                .to_owned(),
        );
    }
    if let Some(obj) = item.as_object() {
        let claim = first_str(obj, &["summary", "statement", "boundary", "text"])
            .unwrap_or("")
            .to_owned();
        let tested = first_str(obj, &["tested_scope", "tested"])
            .unwrap_or("scoped M14 probe")
            .to_owned();
        let gap = first_str(obj, &["untested_gap", "gap"])
            .unwrap_or("untested_gap omitted by worker; treat as bounded sample")
            .to_owned();
        return (claim, tested, gap);
    }
    (String::new(), String::new(), String::new())
}
