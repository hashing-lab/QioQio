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

use qioqio_desktop::domain::RightDockTab;
use qioqio_desktop::state::{BlackboardActivation, FactCloudTab, PrimaryMode};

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

    // 1. Explorer opened cleanly on Board tab with 4 facts loaded, without duplicate Back button
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::FactCloud);
    ui.assert_visible(cx, "fact-cloud-explorer-root");
    ui.assert_visible(cx, "hdr-page-back");
    ui.assert_absent(cx, "fc-nav-back");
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

#[gpui_kit::test]
fn fact_cloud_right_dock_tab_expand_and_summary_panel_quick_entries(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_f1_id, _f2_id, staged_id) = seed_desktop_fact_store(tmp.path());

    let ui = UiDriver::launch_empty_thread(cx);
    let facts_dir = tmp.path().to_path_buf();
    ui.seed_completed_turn(
        cx,
        "Audit the ASP project for critical vulnerabilities",
        "Audit complete and recorded in blackboard + fact cloud.",
    );

    // Default plain thread: neither Blackboard nor Fact Cloud enabled -> Summary Panel stays quiet.
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_absent(cx, "summary-overview-blackboard");
    ui.assert_absent(cx, "summary-overview-fact-cloud");

    // Enable `code-audit` scenario (activates M14 Frontier Ledger + M15 Fact Cloud).
    ui.store_update(cx, |s| {
        s.fact_cloud.facts_dir_override = Some(facts_dir);
        let tid = s.active_thread_id.clone().expect("active thread");
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
            th.scenario_id = Some("code-audit".to_owned());
        }
    });
    ui.render(cx);

    assert_eq!(
        ui.store_read(
            cx,
            qioqio_desktop::state::DesktopStore::active_blackboard_activation
        ),
        BlackboardActivation::M14Active
    );
    assert!(ui.store_read(
        cx,
        qioqio_desktop::state::DesktopStore::is_fact_cloud_enabled_for_active_thread
    ));
    ui.assert_visible(cx, "summary-overview-blackboard");
    ui.assert_visible(cx, "summary-overview-fact-cloud");

    // 1. Click Summary Panel "Fact Cloud" entry -> opens RightDockTab::FactCloud in Workspace.
    ui.click(cx, "summary-overview-fact-cloud");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(
        ui.store_read(cx, |s| s.right_dock_tab),
        RightDockTab::FactCloud
    );
    ui.assert_visible(cx, "fact-cloud-explorer-root");
    ui.assert_absent(cx, "fc-nav-back");

    // 2. Compact Right Dock supports all 5 tabs & inline full-width detail drawer.
    ui.click(cx, ElementId::Name(format!("fc-card-{staged_id}").into()));
    ui.assert_visible(cx, "fc-detail-drawer");
    ui.click(cx, "fc-drawer-close");
    ui.assert_absent(cx, "fc-detail-drawer");

    ui.click(cx, "fc-tab-Tree");
    ui.assert_visible(cx, "fc-tree-all");
    ui.click(cx, "fc-tab-Graph");
    ui.assert_visible(cx, "fc-graph-viewport");
    ui.click(cx, "fc-tab-Curations");
    assert_eq!(ui.store_read(cx, |s| s.fact_cloud.tab), FactCloudTab::Curations);
    ui.click(cx, "fc-tab-Scorecard");
    ui.assert_visible(cx, "fc-exp-dry-run");
    ui.click(cx, "fc-tab-Board");

    // 3. Expand Right Dock Fact Cloud to full workspace width, then Escape back to split view.
    ui.click(cx, "dock-fc-expand-toggle");
    assert!(ui.store_read(cx, |s| s.fact_cloud_expanded));
    ui.press(cx, "escape");
    assert!(!ui.store_read(cx, |s| s.fact_cloud_expanded));
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(
        ui.store_read(cx, |s| s.right_dock_tab),
        RightDockTab::FactCloud
    );

    // 4. Switch smoothly via Right Dock + menu / store to Blackboard and verify M14 Active status.
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::open_blackboard_panel);
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.right_dock_tab),
        RightDockTab::Blackboard
    );
    ui.assert_visible(cx, "bb-panel-root");
    ui.assert_absent(cx, "bb-enable-m04-btn");
}
