//! Headless GPUI UI interaction & layout tests for the pure-Rust native
//! `M15 OpenFact Local Fact Cloud Explorer` (`PrimaryMode::FactCloud`).

mod ui_harness;

use std::collections::BTreeMap;

use gpui_kit::{ElementId, TestAppContext};
use qioqio_facts::{
    AnalysisAspect, ClosureProofKind, EdgeFidelity, EdgeStatus, FactKind, FactStore,
    LifecycleState, NewEdgeInput, NewFactInput, NodeKind, OriginRef, OutcomeClass, RelationKind,
    ScopeSpec, Testability, VerificationStatus, Visibility,
};

use qioqio_desktop::state::{FactCloudTab, PrimaryMode};

use ui_harness::UiDriver;

fn seed_desktop_fact_store(dir: &std::path::Path) -> (String, String, String) {
    let store = FactStore::open_dir(dir).expect("open fact store");
    let mk = |vault: &str,
              vis: Visibility,
              kind: FactKind,
              title: &str,
              claim: &str,
              surface: &str,
              lifecycle: LifecycleState,
              verified: bool| NewFactInput {
        vault: vault.to_owned(),
        visibility: vis,
        kind: kind.clone(),
        title: title.to_owned(),
        claim: claim.to_owned(),
        excerpt: None,
        surface: surface.to_owned(),
        dimension: AnalysisAspect::ComputationAndTransform,
        sub_anchors: vec![],
        scope: ScopeSpec {
            subject: "chromium-v8".to_owned(),
            component: "turbofan".to_owned(),
            version_range: "M130..M132".to_owned(),
            environment: "linux-x64".to_owned(),
            preconditions: vec![],
            attributes: BTreeMap::new(),
        },
        testability: Testability::TestableNow,
        requested_status: verified.then_some(VerificationStatus::Verified),
        lifecycle: Some(lifecycle),
        closure_proof: (kind == FactKind::NegativeFinding)
            .then_some(ClosureProofKind::BoundedSample),
        tested_scope: (kind == FactKind::NegativeFinding)
            .then(|| "Synchronous calls only".to_owned()),
        untested_gap: (kind == FactKind::NegativeFinding)
            .then(|| "Re-entrant callback path".to_owned()),
        outcome_class: OutcomeClass::TargetBehavior,
        wait_condition: None,
        skill_refs: vec![],
        tags: vec!["v8".to_owned()],
        origin: OriginRef::human("tester"),
        evidence: vec![],
        host_verified_evidence: verified,
        source_bundle_id: None,
        ext: BTreeMap::new(),
    };

    let (f1, _) = store
        .record_fact(mk(
            "domain/browser",
            Visibility::Shareable,
            FactKind::Mechanism,
            "TurboFan CheckMaps eliminated",
            "Drops CheckMaps in /home/alice/v8.js with sk-proj-secret1234567890abcdef.",
            "v8/compiler/CheckMaps",
            LifecycleState::Active,
            true,
        ))
        .unwrap();
    let (f2, _) = store
        .record_fact(mk(
            "domain/browser",
            Visibility::Shareable,
            FactKind::Mechanism,
            "OOB float array length primitive",
            "Controlled float array length overwrite.",
            "v8/exploit/oob-length",
            LifecycleState::Active,
            true,
        ))
        .unwrap();
    let (f_staged, _) = store
        .record_fact(mk(
            "engagement/bench",
            Visibility::Private,
            FactKind::Observation,
            "Staged benchmark candidate",
            "Observed boundary behavior awaiting approval.",
            "bench/run1/handler",
            LifecycleState::Staged,
            false,
        ))
        .unwrap();
    let _ = store
        .record_fact(mk(
            "domain/os",
            Visibility::Shareable,
            FactKind::NegativeFinding,
            "Sync syscall rejects negative offset",
            "Direct sync path rejects negative offset.",
            "win32k/NtUserSetWindowLongPtr",
            LifecycleState::Active,
            true,
        ))
        .unwrap();

    store
        .add_edge(NewEdgeInput {
            vault: "domain/browser".to_owned(),
            from_kind: NodeKind::Fact,
            from_id: f1.id.clone(),
            to_kind: NodeKind::Fact,
            to_id: f2.id.clone(),
            relation_kind: RelationKind::Enables,
            fidelity: EdgeFidelity::Direct,
            group_key: Some("oob-chain-1".to_owned()),
            evidence_id: None,
            constraint_keys: vec![],
            status: EdgeStatus::Active,
            note: "enables oob".to_owned(),
            properties: BTreeMap::new(),
            origin_key: "tester".to_owned(),
        })
        .unwrap();

    (f1.id, f2.id, f_staged.id)
}

#[gpui_kit::test]
fn native_gpui_fact_cloud_explorer_5_tabs_graph_curation_export_and_chat_handoff(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (f1_id, f2_id, staged_id) = seed_desktop_fact_store(tmp.path());

    let ui = UiDriver::launch_empty_thread(cx);
    let facts_dir = tmp.path().to_path_buf();
    ui.store_update(cx, |s| {
        s.fact_cloud.facts_dir_override = Some(facts_dir);
        s.open_fact_cloud_explorer(0.0);
    });
    ui.render(cx);

    // 1. Explorer opened cleanly on Board tab with 4 facts loaded
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::FactCloud);
    ui.assert_visible(cx, "fact-cloud-explorer-root");
    ui.assert_visible(cx, "fc-col-verified");
    ui.assert_visible(cx, "fc-col-staged");
    ui.assert_visible(cx, "fc-col-negatives");
    assert_eq!(
        ui.store_read(cx, |s| s
            .fact_cloud
            .snapshot
            .as_ref()
            .map(|sn| sn.stats.total_facts)
            .unwrap_or(0)),
        4
    );

    // 2. Switch across all 5 native tabs: Tree -> Graph -> Curations -> Scorecard
    ui.click(cx, "fc-tab-Tree");
    ui.assert_visible(cx, "fc-tree-all");

    ui.click(cx, "fc-tab-Graph");
    ui.assert_visible(cx, "fc-graph-viewport");
    ui.assert_visible(cx, ElementId::Name(format!("fc-graph-node-{f1_id}").into()));
    ui.assert_visible(cx, ElementId::Name(format!("fc-graph-node-{f2_id}").into()));

    // Zoom + Reset layout + causal chain highlight
    ui.click(cx, "fc-graph-zoom-in");
    assert!(ui.store_read(cx, |s| s.fact_cloud.graph_zoom) > 1.0);
    ui.click(cx, "fc-graph-reset");
    assert!((ui.store_read(cx, |s| s.fact_cloud.graph_zoom) - 1.0).abs() < 0.01);
    let chain = ui.store_read(cx, |s| s.fact_cloud.causal_chain_nodes(&f1_id));
    assert!(chain.contains(&f2_id));

    ui.click(cx, "fc-tab-Curations");
    assert_eq!(ui.store_read(cx, |s| s.fact_cloud.tab), FactCloudTab::Curations);

    ui.click(cx, "fc-tab-Scorecard");
    ui.click(cx, "fc-exp-dry-run");
    let (exp_facts, red_secrets, red_paths) = ui.store_read(cx, |s| {
        let rep = s.fact_cloud.dry_run_report.as_ref().expect("dry run report");
        (
            rep.manifest.record_counts.facts,
            rep.manifest.redaction_report.secrets_redacted,
            rep.manifest.redaction_report.local_paths_redacted,
        )
    });
    assert_eq!(exp_facts, 3);
    assert!(red_secrets >= 1);
    assert!(red_paths >= 1);

    // 3. Open Detail Drawer on Staged fact -> Approve & Verify -> Insert into Chat
    ui.click(cx, "fc-tab-Board");
    ui.click(cx, ElementId::Name(format!("fc-card-{staged_id}").into()));
    ui.assert_visible(cx, "fc-detail-drawer");
    ui.click(cx, "fc-drawer-approve");

    let store = FactStore::open_dir(tmp.path()).unwrap();
    let approved = store.get_fact(&staged_id).unwrap();
    assert_eq!(approved.lifecycle, LifecycleState::Active);
    assert_eq!(approved.verification_status, VerificationStatus::Verified);

    ui.click(cx, "fc-drawer-insert-chat");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
}
