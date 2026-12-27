use std::collections::BTreeMap;

use serde_json::json;

use crate::*;

fn make_evidence(locator: &str, lineage: Option<&str>) -> NewEvidenceInput {
    NewEvidenceInput {
        relation: EvidenceRelation::Supports,
        evidence_kind: EvidenceKind::RuntimeTrace,
        locator: locator.to_owned(),
        content_sha256: None,
        summary: format!("observed at {locator}"),
        upstream_lineage_key: lineage.map(ToOwned::to_owned),
        ext: BTreeMap::new(),
    }
}

fn base_fact(vault: &str, kind: FactKind, title: &str, claim: &str, origin: OriginRef) -> NewFactInput {
    NewFactInput {
        vault: vault.to_owned(),
        visibility: Visibility::Private,
        kind,
        title: title.to_owned(),
        claim: claim.to_owned(),
        excerpt: None,
        surface: String::new(),
        dimension: AnalysisAspect::StructureAndSurface,
        sub_anchors: Vec::new(),
        scope: ScopeSpec::default(),
        testability: Testability::TestableNow,
        requested_status: None,
        lifecycle: None,
        closure_proof: None,
        tested_scope: None,
        untested_gap: None,
        outcome_class: OutcomeClass::TargetBehavior,
        wait_condition: None,
        skill_refs: Vec::new(),
        tags: Vec::new(),
        origin,
        evidence: Vec::new(),
        host_verified_evidence: false,
        source_bundle_id: None,
        ext: BTreeMap::new(),
    }
}

#[test]
fn anti_self_coronation_caps_unverified_agent_writes() {
    let store = FactStore::open_in_memory().unwrap();
    let mut input = base_fact(
        "domain/sys",
        FactKind::Invariant,
        "Refcount invariant",
        "Component retains refcount until explicit close.",
        OriginRef::agent("model-a", "worker", "sess-1", "agent-1"),
    );
    input.requested_status = Some(VerificationStatus::Verified);
    input.evidence.push(make_evidence("trace://s1/e1", Some("lin-1")));
    input.host_verified_evidence = false;

    let (fact, notes) = store.record_fact(input).unwrap();
    assert_eq!(fact.verification_status, VerificationStatus::Observed);
    assert!(notes.iter().any(|n| n.contains("anti-self-coronation")));
}

#[test]
fn anti_false_disproof_enforces_outcome_class_and_untruncated_gap() {
    let store = FactStore::open_in_memory().unwrap();

    // 1. EnvError rejected
    let mut env_err = base_fact(
        "engagement/t1",
        FactKind::NegativeFinding,
        "Timed out check",
        "No match observed.",
        OriginRef::agent("model-a", "worker", "sess-1", "a1"),
    );
    env_err.outcome_class = OutcomeClass::EnvError;
    env_err.tested_scope = Some("subset A".to_owned());
    env_err.untested_gap = Some("subset B".to_owned());
    assert!(matches!(
        store.record_fact(env_err),
        Err(FactError::EpistemicRejected(_))
    ));

    // 2. Missing untested_gap rejected
    let mut missing_gap = base_fact(
        "engagement/t1",
        FactKind::NegativeFinding,
        "Missing gap",
        "No match observed.",
        OriginRef::agent("model-a", "worker", "sess-1", "a1"),
    );
    missing_gap.tested_scope = Some("subset A".to_owned());
    assert!(matches!(
        store.record_fact(missing_gap),
        Err(FactError::EpistemicRejected(_))
    ));

    // 3. Long untested_gap preserved verbatim without truncation, and unsupported ExhaustiveDomain downgraded
    let long_gap = "untested_branch_".repeat(80);
    let mut ok_neg = base_fact(
        "engagement/t1",
        FactKind::NegativeFinding,
        "Bounded negative check",
        "Synchronous path showed no anomaly under tested inputs.",
        OriginRef::agent("model-a", "worker", "sess-1", "a1"),
    );
    ok_neg.closure_proof = Some(ClosureProofKind::ExhaustiveDomain);
    ok_neg.tested_scope = Some("sync path only".to_owned());
    ok_neg.untested_gap = Some(long_gap.clone());

    let (saved, notes) = store.record_fact(ok_neg).unwrap();
    assert_eq!(saved.closure_proof, Some(ClosureProofKind::BoundedSample));
    assert_eq!(saved.untested_gap.as_deref(), Some(long_gap.as_str()));
    assert!(notes.iter().any(|n| n.contains("downgraded closure_proof")));
}

#[test]
fn independent_reproduction_rejects_same_lineage_echo_and_promotes_distinct() {
    let store = FactStore::open_in_memory().unwrap();
    let mut input = base_fact(
        "domain/runtime",
        FactKind::Mechanism,
        "Optimization removes stale check",
        "Redundant guard elimination preserves stale assumption across callback.",
        OriginRef::agent("model-a", "worker", "sess-1", "a1"),
    );
    input.evidence.push(make_evidence("event://sess-1/ev-1", Some("lineage-alpha")));
    input.host_verified_evidence = true;
    input.requested_status = Some(VerificationStatus::Verified);
    let (fact, _) = store.record_fact(input).unwrap();
    assert_eq!(fact.verification_status, VerificationStatus::Verified);

    // Same upstream lineage echo MUST NOT promote
    let echo = store
        .revise_fact(ReviseFactRequest {
            fact_id: fact.id.clone(),
            actor: OriginRef::agent("model-b", "worker", "sess-2", "a2"),
            reason: "re-quoted same run".to_owned(),
            authorized_write_vault: None,
            action: ReviseAction::AddEvidence {
                evidence: make_evidence("copy://sess-1/ev-1", Some("lineage-alpha")),
                host_verified: true,
            },
        })
        .unwrap();
    assert_eq!(echo.fact.verification_status, VerificationStatus::Verified);

    // Distinct session + distinct upstream lineage MUST promote to IndependentlyReproduced
    let indep = store
        .revise_fact(ReviseFactRequest {
            fact_id: fact.id.clone(),
            actor: OriginRef::agent("model-b", "reviewer", "sess-3", "a3"),
            reason: "clean-room independent reproduction".to_owned(),
            authorized_write_vault: None,
            action: ReviseAction::AddEvidence {
                evidence: make_evidence("event://sess-3/ev-9", Some("lineage-beta")),
                host_verified: true,
            },
        })
        .unwrap();
    assert_eq!(
        indep.fact.verification_status,
        VerificationStatus::IndependentlyReproduced
    );
    let detail = store.get_detail(&fact.id, true, true).unwrap();
    assert_eq!(detail.independent_lineages, 2);
}

#[test]
fn newcomer_challenge_marks_contested_then_deterministic_refutes_and_cross_vault_stages() {
    let store = FactStore::open_in_memory().unwrap();
    let mut input = base_fact(
        "domain/core",
        FactKind::Invariant,
        "Parser rejects unbalanced delimiter",
        "Unbalanced delimiters always fail before dispatch.",
        OriginRef::human("researcher-1"),
    );
    input.evidence.push(make_evidence("test://parse/1", Some("lin-1")));
    input.requested_status = Some(VerificationStatus::Verified);
    let (fact, _) = store.record_fact(input).unwrap();
    assert_eq!(fact.verification_status, VerificationStatus::Verified);

    // 1. Cross-vault non-human challenge is redirected into challenger's write vault (Staged)
    let cross = store
        .revise_fact(ReviseFactRequest {
            fact_id: fact.id.clone(),
            actor: OriginRef::agent("model-x", "auditor", "sess-9", "ax"),
            reason: "observed dispatch before rejection in target-a".to_owned(),
            authorized_write_vault: Some("engagement/target-a".to_owned()),
            action: ReviseAction::Challenge {
                evidence: make_evidence("event://sess-9/ev-4", Some("lin-9")),
                host_verified: false,
                same_scope_override: false,
                challenger_write_vault: Some("engagement/target-a".to_owned()),
            },
        })
        .unwrap();
    assert!(cross.cross_vault_staged);
    assert!(cross.created_fact_id.is_some());
    assert!(cross.created_edge_id.is_some());
    // Original domain/core fact untouched
    let untouched = store.get_fact(&fact.id).unwrap();
    assert_eq!(untouched.dispute_state, DisputeState::None);

    // 2. Authorized unverified challenge marks Contested without erasing verified claim
    let contested = store
        .revise_fact(ReviseFactRequest {
            fact_id: fact.id.clone(),
            actor: OriginRef::agent("model-x", "auditor", "sess-10", "ax"),
            reason: "counterexample candidate".to_owned(),
            authorized_write_vault: Some("domain/core".to_owned()),
            action: ReviseAction::Challenge {
                evidence: make_evidence("event://sess-10/ev-2", Some("lin-10")),
                host_verified: false,
                same_scope_override: false,
                challenger_write_vault: None,
            },
        })
        .unwrap();
    assert_eq!(contested.fact.dispute_state, DisputeState::Contested);
    assert_eq!(contested.fact.verification_status, VerificationStatus::Verified);

    // 3. Deterministic same-scope challenge refutes and increments contributor rejects
    let refuted = store
        .revise_fact(ReviseFactRequest {
            fact_id: fact.id.clone(),
            actor: OriginRef::human("researcher-2"),
            reason: "deterministic counterexample covers identical scope".to_owned(),
            authorized_write_vault: None,
            action: ReviseAction::Challenge {
                evidence: make_evidence("repro://parse/counter-1", Some("lin-11")),
                host_verified: true,
                same_scope_override: true,
                challenger_write_vault: None,
            },
        })
        .unwrap();
    assert_eq!(refuted.fact.verification_status, VerificationStatus::Refuted);
    assert_eq!(refuted.fact.dispute_state, DisputeState::Resolved);
    let board = store.contributor_scorecard().unwrap();
    let orig_stat = board
        .iter()
        .find(|s| s.origin_key == "human:researcher-1")
        .unwrap();
    assert_eq!(orig_stat.contradicted_rejects, 1);
}

#[test]
fn bilingual_contentless_fts_vacuum_scope_drift_and_column_separation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = FactStore::open_dir(tmp.path()).unwrap();

    let mut f1 = base_fact(
        "domain/sys",
        FactKind::Invariant,
        "对象引用计数在端口断开前保持非零",
        "映射视图在显式解除前持续持有引用计数泄漏风险与生命周期约束。",
        OriginRef::human("alice"),
    );
    f1.surface = "sys::kernel::ViewSection".to_owned();
    f1.sub_anchors = vec!["CreateSectionView".to_owned(), "DeleteSectionView".to_owned()];
    f1.scope = ScopeSpec {
        subject: "os-kernel".to_owned(),
        component: "ipc/view".to_owned(),
        version_range: "23H2..24H2".to_owned(),
        environment: "x64".to_owned(),
        preconditions: vec![],
        attributes: BTreeMap::new(),
    };
    f1.evidence.push(make_evidence("trace://1", Some("l1")));
    f1.requested_status = Some(VerificationStatus::Verified);
    let (saved_f1, _) = store.record_fact(f1).unwrap();

    let mut f2 = base_fact(
        "domain/sys",
        FactKind::NegativeFinding,
        "同步单路径未触发引用计数异常",
        "标准单线程调用未触发引用计数异常。",
        OriginRef::human("alice"),
    );
    f2.surface = "sys::kernel::ViewSection".to_owned();
    f2.scope = ScopeSpec {
        subject: "os-kernel".to_owned(),
        component: "ipc/view".to_owned(),
        version_range: "24H2".to_owned(),
        ..Default::default()
    };
    f2.tested_scope = Some("single-threaded sync path".to_owned());
    f2.untested_gap = Some("concurrent rundown race path".to_owned());
    f2.evidence.push(make_evidence("trace://2", Some("l2")));
    store.record_fact(f2).unwrap();

    // Run VACUUM to confirm explicit `facts.seq` keeps Contentless FTS5 rowids intact!
    store.vacuum().unwrap();

    // Chinese substring bigram query + version drift check (target 26H1 vs 23H2..24H2)
    let resp = store
        .search(&FactQuery {
            query: "引用计数".to_owned(),
            vaults: vec!["domain/sys".to_owned()],
            subject: Some("os-kernel".to_owned()),
            target_version: Some("26H1".to_owned()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();

    assert_eq!(resp.query_status, QueryStatus::Found);
    assert_eq!(resp.verified_and_active.len(), 1);
    assert_eq!(resp.bounded_negative_findings.len(), 1);
    let hit = &resp.verified_and_active[0];
    assert_eq!(hit.fact.id, saved_f1.id);
    assert!(hit.scope_warning.as_deref().unwrap_or("").contains("SCOPE DRIFT"));
    assert!((hit.score_breakdown.multiplicative.scope_drift_factor - 0.65).abs() < 1e-6);
    assert!(resp.bounded_negative_findings[0]
        .guardrail
        .as_deref()
        .unwrap_or("")
        .contains("NON-AUTHORITY"));

    // Rebuild FTS5 losslessly and re-query symbol anchor
    let rebuilt = store.rebuild_fts().unwrap();
    assert_eq!(rebuilt, 2);
    let sym_resp = store
        .search(&FactQuery {
            query: "CreateSectionView".to_owned(),
            vaults: vec!["domain/sys".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sym_resp.query_status, QueryStatus::Found);
    assert_eq!(sym_resp.verified_and_active.len(), 1);

    // NoMatch query returns explicit NoMatch (never empty Found)
    let empty = store
        .search(&FactQuery {
            query: "nonexistent_symbol_xyz".to_owned(),
            vaults: vec!["domain/sys".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(empty.query_status, QueryStatus::NoMatch);
}

#[test]
fn graph_traversal_groups_and_prerequisites_and_alias_expands_search() {
    let store = FactStore::open_in_memory().unwrap();
    let origin = OriginRef::human("bob");

    let (a, _) = store
        .record_fact(base_fact("domain/eng", FactKind::Mechanism, "Info leak primitive", "Reads address.", origin.clone()))
        .unwrap();
    let (b, _) = store
        .record_fact(base_fact("domain/eng", FactKind::Mechanism, "Bounds write primitive", "Writes OOB.", origin.clone()))
        .unwrap();
    let mut c_in = base_fact("domain/eng", FactKind::Mechanism, "Arbitrary RW", "Full RW achieved.", origin.clone());
    c_in.surface = "engine::v2::HeapEngine".to_owned();
    let (c, _) = store.record_fact(c_in).unwrap();

    // Composite AND-group: (A AND B) -> C
    for from_id in [&a.id, &b.id] {
        store
            .add_edge(NewEdgeInput {
                vault: "domain/eng".to_owned(),
                from_kind: NodeKind::Fact,
                from_id: from_id.clone(),
                to_kind: NodeKind::Fact,
                to_id: c.id.clone(),
                relation_kind: RelationKind::Enables,
                fidelity: EdgeFidelity::Direct,
                group_key: Some("chain_rw_v1".to_owned()),
                evidence_id: None,
                constraint_keys: vec!["cfg_off".to_owned()],
                status: EdgeStatus::Active,
                note: "both required".to_owned(),
                properties: BTreeMap::from([("weight".to_owned(), json!(0.9))]),
                origin_key: origin.origin_key.clone(),
            })
            .unwrap();
    }

    let g = store.traverse_graph(&c.id, &[], 2, &[]).unwrap();
    assert_eq!(g.nodes.len(), 3);
    assert_eq!(g.edges.len(), 2);
    assert_eq!(g.and_groups.len(), 1);
    assert_eq!(g.and_groups[0].group_key, "chain_rw_v1");
    assert_eq!(g.and_groups[0].from_ids.len(), 2);

    // Alias overlay: old prefix `engine::v1` -> `engine::v2`
    store
        .upsert_alias(NewAliasInput {
            vault: "domain/eng".to_owned(),
            supersedes_prefix: "engine::v1".to_owned(),
            active_prefix: "engine::v2".to_owned(),
            entity_kind: "subsystem".to_owned(),
            mutability: EntityMutability::Stable,
            fingerprint: BTreeMap::new(),
            reason: "renamed in v2".to_owned(),
        })
        .unwrap();

    let aliased = store
        .search(&FactQuery {
            query: "engine::v1".to_owned(),
            vaults: vec!["domain/eng".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(aliased.query_status, QueryStatus::Found);
    assert!(
        aliased
            .hypotheses
            .iter()
            .chain(aliased.verified_and_active.iter())
            .any(|h| h.fact.id == c.id)
    );
}

#[test]
fn open_custom_enums_and_ext_json_roundtrip_losslessly() {
    let store = FactStore::open_in_memory().unwrap();
    let mut input = base_fact(
        "domain/lab",
        FactKind::Custom("experiment_result".to_owned()),
        "Custom kind trial",
        "Preserves unknown future enum variants and ext metadata.",
        OriginRef::human("carol"),
    );
    input.ext.insert("future_metric".to_owned(), json!({"p99_ms": 6.5}));
    let (saved, _) = store.record_fact(input).unwrap();
    let loaded = store.get_fact(&saved.id).unwrap();
    assert_eq!(loaded.kind, FactKind::Custom("experiment_result".to_owned()));
    assert_eq!(loaded.ext.get("future_metric"), Some(&json!({"p99_ms": 6.5})));
}

#[test]
fn relaxed_bm25_multi_word_query_recalls_partial_matches_ranks_exact_first_and_trims_single_word_noise()
{
    let store = FactStore::open_in_memory().unwrap();
    let origin = OriginRef::human("tester");

    // Fact 1: matches 4 terms of the long query (alpha, protocol, checksum, cache)
    let mut f_target = base_fact(
        "domain/net",
        FactKind::Mechanism,
        "Alpha protocol strict checksum cache behavior",
        "Strict Alpha servers verify DER checksums and omit optional cache timestamps.",
        origin.clone(),
    );
    f_target.requested_status = Some(VerificationStatus::Verified);
    f_target.surface = "alpha::checksum".to_owned();
    let (saved_target, _) = store.record_fact(f_target).unwrap();

    // Fact 2: matches ALL terms of a 2-word query ("alpha parser")
    let mut f_exact = base_fact(
        "domain/net",
        FactKind::Mechanism,
        "Alpha parser frame boundary",
        "Alpha parser rejects oversized header frames.",
        origin.clone(),
    );
    f_exact.requested_status = Some(VerificationStatus::Verified);
    f_exact.surface = "alpha::parser".to_owned();
    let (saved_exact, _) = store.record_fact(f_exact).unwrap();

    // Fact 3: unrelated fact matching only a single generic word ("client")
    let mut f_noise = base_fact(
        "domain/net",
        FactKind::Mechanism,
        "Generic HTTP client retry header",
        "Standard client honors Retry-After delay headers.",
        origin,
    );
    f_noise.requested_status = Some(VerificationStatus::Verified);
    let (saved_noise, _) = store.record_fact(f_noise).unwrap();

    // 1) Long 6-word query where 2 words ("interop", "mit") are absent from all facts:
    //    must STILL recall `saved_target` (4/6 terms) via relaxed BM25 and drop 1-term `saved_noise`.
    let long_resp = store
        .search(&FactQuery {
            query: "Alpha client interop protocol mit checksum cache".to_owned(),
            vaults: vec!["domain/net".to_owned()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(long_resp.query_status, QueryStatus::Found);
    let ids: Vec<&str> = long_resp
        .verified_and_active
        .iter()
        .map(|h| h.fact.id.as_str())
        .collect();
    assert_eq!(ids.first().copied(), Some(saved_target.id.as_str()));
    assert!(
        !ids.contains(&saved_noise.id.as_str()),
        "single-term incidental hit should be pruned when multi-term hits exist: {ids:?}"
    );

    // 2) Two-word query ("alpha parser"): exact all-term AND match (`saved_exact`) MUST outrank
    //    partial 1/2 match (`saved_target`).
    let two_resp = store
        .search(&FactQuery {
            query: "alpha parser".to_owned(),
            vaults: vec!["domain/net".to_owned()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(two_resp.query_status, QueryStatus::Found);
    assert!(two_resp.verified_and_active.len() >= 2);
    assert_eq!(two_resp.verified_and_active[0].fact.id, saved_exact.id);
    assert!(
        two_resp.verified_and_active[0].score_breakdown.final_score
            > two_resp.verified_and_active[1].score_breakdown.final_score,
        "exact all-term AND match must strictly outrank partial OR match"
    );
}
