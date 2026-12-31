//! Headless GPUI UI interaction & layout tests for the `M04 State Blackboard` visualization dock.
//!
//! Run with:
//! ```bash
//! cargo test -p qioqio-desktop --test ui_blackboard
//! ```

mod ui_harness;

use chrono::Utc;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardStore,
    IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    ATTEMPT_KEY_PREFIX, AttemptRecord, AttemptStatus, DELIVERABLE_KEY_PREFIX, DeliverableRecord,
    DeliverableStatus, EvidenceGrade, InputScope, SqliteWalStore,
};
use qioqio_plugins::m14_frontier_ledger::{
    AssetLeaseRecord, AssetStatus, FrontierCell, FrontierCellState, FrontierTrust,
    PrefixDampingRecord, asset_lease_storage_key, frontier_cell_key, prefix_damping_storage_key,
};
use serde_json::json;

use qioqio_desktop::domain::{
    RightDockTab, TimelineItem, ToolKind, ToolStatus, TurnSegment, WorkLogEntry,
};
use qioqio_desktop::state::{BlackboardSubTab, HarnessUiDelta};

use ui_harness::UiDriver;

fn seed_rich_sqlite_blackboard(
    rt: &tokio::runtime::Runtime,
    session_dir: &std::path::Path,
) -> String {
    std::fs::create_dir_all(session_dir).expect("create session dir");

    // Seed a real EventEnvelope in events.jsonl so evidence_event_id jump highlights an actual Event Tree node.
    let mut env = qioqio_core::EventEnvelope::new(
        None,
        AgentId::from_string("auditor-2"),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::ToolResult {
            call_id: qioqio_core::ToolCallId::from_string("call-99"),
            tool_name: "bash_pty".to_owned(),
            output: qioqio_core::ToolOutput::ok("1 passed in 0.42s (poc_export_idor.py)"),
            duration_ms: 420,
        },
    );
    env.id = qioqio_core::EventId::from_string("ev-verify-99");
    let ev_id = env.id.as_str().to_owned();
    let events_jsonl = format!("{}\n", serde_json::to_string(&env).expect("serialize env"));
    std::fs::write(session_dir.join("events.jsonl"), events_jsonl).expect("write events.jsonl");

    let db_path = session_dir.join("blackboard.sqlite");
    let store = SqliteWalStore::open(&db_path).expect("open sqlite blackboard");
    let now = Utc::now();

    rt.block_on(async {
        store
            .write(BlackboardEntry::new(
                "fact/tenant_scope_missing",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!({
                    "summary": "POST /api/export trusts client X-Tenant-Id header",
                    "endpoint": "POST /api/export",
                    "severity": "high"
                }),
                AgentId::from_string("auditor-1"),
            ))
            .await
            .unwrap();

        store
            .write(BlackboardEntry::new(
                "working/auth_hypothesis",
                BlackboardLayer::Working,
                BlackboardEntryKind::Hint,
                json!("Check if role_b bearer token accesses tenant_a archive exports"),
                AgentId::from_string("planner"),
            ))
            .await
            .unwrap();

        store
            .claim_intent(IntentClaim::new(
                "surface/export-idor",
                AgentId::from_string("worker-exploit"),
                180,
                Some("Verifying cross-tenant export PoC".to_owned()),
            ))
            .await
            .unwrap();

        let attempt = AttemptRecord {
            id: "att-export-idor".to_owned(),
            target: "POST /api/export".to_owned(),
            vector: "auth:role_b".to_owned(),
            input_scope: InputScope::from_items(&["tenant_a", "tenant_b"], "cross-tenant export"),
            grade: EvidenceGrade::ScopedTried,
            status: AttemptStatus::ReopenCandidate,
            evidence_event_id: ev_id.to_owned(),
            command_snapshot: Some("pytest -q tests/poc_export_idor.py".to_owned()),
            exit_code: Some(0),
            from_facts: vec!["fact/tenant_scope_missing".to_owned()],
            note: Some("Reopened with newly discovered tenant header bypass".to_owned()),
            reopened_by_fact: Some("fact/tenant_scope_missing".to_owned()),
            author: AgentId::from_string("auditor-2"),
            created_at: now,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                format!("{ATTEMPT_KEY_PREFIX}{}", attempt.id),
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&attempt).unwrap(),
                AgentId::from_string("auditor-2"),
            ))
            .await
            .unwrap();

        let deliv = DeliverableRecord {
            id: "deliv-idor-poc".to_owned(),
            name: "Cross-tenant Export PoC".to_owned(),
            kind: "poc".to_owned(),
            value: "tests/poc_export_idor.py".to_owned(),
            value_hash: "aabbccdd".to_owned(),
            evidence_event_id: Some(ev_id.to_owned()),
            from_facts: vec!["fact/tenant_scope_missing".to_owned()],
            status: DeliverableStatus::Verified,
            verifier: Some("pytest".to_owned()),
            verification_detail: Some("1 passed".to_owned()),
            author: AgentId::from_string("auditor-2"),
            recorded_at: now,
            verified_at: Some(now),
        };
        store
            .write(BlackboardEntry::new(
                format!("{DELIVERABLE_KEY_PREFIX}{}", deliv.id),
                BlackboardLayer::Core,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&deliv).unwrap(),
                AgentId::from_string("auditor-2"),
            ))
            .await
            .unwrap();

        let cells = [
            FrontierCell {
                cell_key: frontier_cell_key("POST /api/export", "auth:role_b"),
                surface_key: "POST /api/export".to_owned(),
                dimension: "auth:role_b".to_owned(),
                path_prefix: "/api".to_owned(),
                state: FrontierCellState::Verified {
                    evidence_event_id: ev_id.to_owned(),
                },
                base_priority: 1.0,
                is_decoy_candidate: false,
                trust: FrontierTrust::Confirmed,
                consecutive_scoped_strikes: 0,
                zero_gain_streak: 0,
                circuit_broken: false,
                circuit_break_reason: None,
                last_fact_version: Some(1),
                evidence_event_id: None,
                meta: None,
                tried_scopes: Vec::new(),
                reopen_reason: None,
                canonical_dimension: None,
                intent_tags: Default::default(),
                sub_anchors: Default::default(),
                linked_evidence_ids: Default::default(),
                wait_condition: Default::default(),
                priority_tier: None,
                active_boosts: Vec::new(),
                created_at_version: 0,
                reopened_at_version: 0,
                reopen_count: 0,
                closure_proof: Default::default(),
                closure_origin: Default::default(),
                closed_at_version: 0,
                last_priority_breakdown: None,
                ledger_version: 0,
                updated_at: now,
            },
            FrontierCell {
                cell_key: frontier_cell_key("POST /api/export", "injection"),
                surface_key: "POST /api/export".to_owned(),
                dimension: "injection".to_owned(),
                path_prefix: "/api".to_owned(),
                state: FrontierCellState::ScopedTried {
                    scopes: ["sql", "ssti"].into_iter().map(str::to_owned).collect(),
                    tried_scopes: Vec::new(),
                    expandable: true,
                    attempts: 3,
                    last_event_id: ev_id.to_owned(),
                },
                base_priority: 0.85,
                is_decoy_candidate: false,
                trust: FrontierTrust::Confirmed,
                consecutive_scoped_strikes: 3,
                zero_gain_streak: 3,
                circuit_broken: true,
                circuit_break_reason: Some("3 consecutive scoped strikes without new fact".to_owned()),
                last_fact_version: Some(1),
                evidence_event_id: None,
                meta: None,
                tried_scopes: Vec::new(),
                reopen_reason: None,
                canonical_dimension: None,
                intent_tags: Default::default(),
                sub_anchors: Default::default(),
                linked_evidence_ids: Default::default(),
                wait_condition: Default::default(),
                priority_tier: None,
                active_boosts: Vec::new(),
                created_at_version: 0,
                reopened_at_version: 0,
                reopen_count: 0,
                closure_proof: Default::default(),
                closure_origin: Default::default(),
                closed_at_version: 0,
                last_priority_breakdown: None,
                ledger_version: 0,
                updated_at: now,
            },
            FrontierCell {
                cell_key: frontier_cell_key("GET /api/audit", "auth:role_b"),
                surface_key: "GET /api/audit".to_owned(),
                dimension: "auth:role_b".to_owned(),
                path_prefix: "/api".to_owned(),
                state: FrontierCellState::ReopenCandidate {
                    reason: "New tenant_scope_missing fact".to_owned(),
                    prior_scopes: ["basic"].into_iter().map(str::to_owned).collect(),
                },
                base_priority: 0.95,
                is_decoy_candidate: false,
                trust: FrontierTrust::Confirmed,
                consecutive_scoped_strikes: 1,
                zero_gain_streak: 0,
                circuit_broken: false,
                circuit_break_reason: None,
                last_fact_version: Some(1),
                evidence_event_id: None,
                meta: None,
                tried_scopes: Vec::new(),
                reopen_reason: None,
                canonical_dimension: None,
                intent_tags: Default::default(),
                sub_anchors: Default::default(),
                linked_evidence_ids: Default::default(),
                wait_condition: Default::default(),
                priority_tier: None,
                active_boosts: Vec::new(),
                created_at_version: 0,
                reopened_at_version: 0,
                reopen_count: 0,
                closure_proof: Default::default(),
                closure_origin: Default::default(),
                closed_at_version: 0,
                last_priority_breakdown: None,
                ledger_version: 0,
                updated_at: now,
            },
        ];
        for cell in cells {
            store
                .write(BlackboardEntry::new(
                    cell.cell_key.clone(),
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Finding,
                    serde_json::to_value(&cell).unwrap(),
                    AgentId::from_string("orchestrator"),
                ))
                .await
                .unwrap();
        }

        let asset = AssetLeaseRecord {
            id: "tok-role-b".to_owned(),
            kind: "token".to_owned(),
            lease_kind: None,
            handle: "bearer_role_b_***".to_owned(),
            target: Some("POST /api/export".to_owned()),
            status: AssetStatus::Stale,
            pid: None,
            local_listen_addr: None,
            evidence_event_id: Some(ev_id.to_owned()),
            superseded_by: None,
            invalidated_reason: Some("401 Unauthorized after key rotation".to_owned()),
            expires_at: None,
            refresh_artifact_id: None,
            verify_cmd: None,
            last_verified_at: None,
            notes: None,
            ledger_version: 0,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                asset_lease_storage_key(&asset.id),
                BlackboardLayer::Archive,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&asset).unwrap(),
                AgentId::from_string("m04"),
            ))
            .await
            .unwrap();

        let damping = PrefixDampingRecord {
            path_prefix: "/static/assets".to_owned(),
            last_skeleton_hash: Some("dead1234".to_owned()),
            consecutive_identical_count: 6,
            damped: true,
            weight_multiplier: 0.1,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                prefix_damping_storage_key(&damping.path_prefix),
                BlackboardLayer::Working,
                BlackboardEntryKind::Hint,
                serde_json::to_value(&damping).unwrap(),
                AgentId::from_string("m04"),
            ))
            .await
            .unwrap();
    });

    ev_id.to_owned()
}

#[gpui_kit::test]
fn ui_blackboard_empty_state_enables_m04_and_crud_persists_real_jsonl(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Open Blackboard dock tab on empty thread with M04 off by default -> empty CTA visible
    ui.store_update(cx, |s| {
        s.open_blackboard_panel();
    });
    ui.render(cx);
    ui.assert_visible(cx, "bb-panel-root");
    ui.assert_visible(cx, "bb-empty-hero");
    ui.assert_visible(cx, "bb-enable-m04-btn");
    assert!(!ui.store_read(
        cx,
        qioqio_desktop::state::DesktopStore::is_m04_blackboard_enabled_for_active_thread
    ));

    // 2. Click one-click "Enable M04 in Session" button -> activates M04 immediately
    ui.click(cx, "bb-enable-m04-btn");
    assert!(ui.store_read(
        cx,
        qioqio_desktop::state::DesktopStore::is_m04_blackboard_enabled_for_active_thread
    ));
    ui.assert_absent(cx, "bb-enable-m04-btn");

    // 3. Open inline composer, select Core layer, fill key & JSON value, save
    ui.click(cx, "bb-new-entry-btn");
    ui.assert_visible(cx, "bb-entry-composer");
    ui.click(cx, "bb-draft-layer-Core");

    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let key_in = shell.read(cx).blackboard_key_input();
        let val_in = shell.read(cx).blackboard_value_input();
        key_in.update(cx, |i, cx| i.set_value("auth/jwt_policy", window, cx));
        val_in.update(cx, |i, cx| {
            i.set_value(r#"{"summary":"RS256 verified","leeway_secs":30}"#, window, cx)
        });
        window.render_frame(cx);
    })
    .expect("fill blackboard composer inputs");

    ui.click(cx, "bb-composer-save");
    ui.assert_absent(cx, "bb-entry-composer");
    ui.assert_visible(cx, "bb-entry-card-auth/jwt_policy");
    // Newly saved entry is auto-expanded -> action buttons visible
    ui.assert_visible(cx, "bb-move-auth/jwt_policy");
    ui.assert_visible(cx, "bb-del-auth/jwt_policy");

    // 4. Archive entry (Core -> Archive), then delete it cleanly
    ui.click(cx, "bb-move-auth/jwt_policy");
    let layer_after_move = ui.store_read(cx, |s| {
        s.active_blackboard_snapshot()
            .entries
            .into_iter()
            .find(|e| e.key == "auth/jwt_policy")
            .map(|e| e.layer)
    });
    assert_eq!(layer_after_move, Some(BlackboardLayer::Archive));

    ui.click(cx, "bb-del-auth/jwt_policy");
    ui.click(cx, "bb-del-confirm");
    ui.assert_absent(cx, "bb-entry-card-auth/jwt_policy");
    assert!(ui.store_read(cx, |s| s.active_blackboard_snapshot().entries.is_empty()));
}

#[gpui_kit::test]
fn ui_blackboard_sqlite_views_expand_release_lock_and_jump_to_event(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    let (rt, session_dir) = ui.store_read(cx, |s| {
        (
            s.runtime.clone(),
            s.active_thread_session_dir().expect("active thread session dir"),
        )
    });
    let ev_id = seed_rich_sqlite_blackboard(&rt, &session_dir);

    ui.store_update(cx, |s| {
        s.open_blackboard_panel();
    });
    ui.render(cx);

    // 1. State view shows Active Intent Locks banner + clean user entries (internal keys folded)
    ui.assert_visible(cx, "bb-intent-locks-banner");
    ui.assert_visible(cx, "bb-entry-card-fact/tenant_scope_missing");
    ui.assert_visible(cx, "bb-toggle-internal-keys");

    // Release active lock directly from UI -> banner disappears
    ui.click(cx, "bb-release-lock-surface/export-idor");
    ui.assert_absent(cx, "bb-intent-locks-banner");

    // 2. Toggle Wide Expanded Review Mode and dismiss with Escape
    ui.click(cx, "dock-bb-expand-toggle");
    assert!(ui.store_read(cx, |s| s.blackboard_expanded));
    ui.press(cx, "escape");
    assert!(!ui.store_read(cx, |s| s.blackboard_expanded));

    // 3. Switch to Matrix (Frontier) view -> matrix + cell inspector visible
    ui.click(cx, "bb-subtab-Frontier");
    assert_eq!(
        ui.store_read(cx, |s| s.blackboard_ui.sub_tab),
        BlackboardSubTab::Frontier
    );
    ui.assert_visible(cx, "bb-frontier-view");
    ui.assert_visible(cx, "bb-frontier-cell-inspector");

    // 4. Switch to DAG (Lineage) view -> nodes visible & HTML export succeeds
    ui.click(cx, "bb-subtab-Lineage");
    ui.assert_visible(cx, "bb-lineage-view");
    let exported = ui.store_update(cx, |s| s.export_blackboard_dag_and_open(false));
    let html_path = exported.expect("export dag html");
    assert!(html_path.is_file());

    // 5. Switch to Ledger view -> click Evidence jump -> switches to Event Tree & focuses ev_id
    ui.click(cx, "bb-subtab-Ledger");
    ui.assert_visible(cx, "bb-deliv-deliv-idor-poc");
    ui.click(cx, "bb-deliv-ev-deliv-idor-poc");
    assert_eq!(
        ui.store_read(cx, |s| s.right_dock_tab),
        RightDockTab::SessionTree
    );
    assert_eq!(
        ui.store_read(cx, |s| s.focused_event_id.clone()).as_deref(),
        Some(ev_id.as_str())
    );
    ui.assert_visible(cx, "dock-ev-card-ev-verify-99");
    ui.assert_visible(cx, "tree-jump-blackboard");
}

#[gpui_kit::test]
fn ui_blackboard_live_mutation_unread_badge_and_chat_tool_jump(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().expect("active tid"));

    // 1. Live mutation arrives while viewing Files tab -> unread counter increments
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.save_blackboard_entry(
            "fact/live_key",
            "live value",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
        );
        s.apply_harness_delta(HarnessUiDelta::BlackboardMutated {
            thread_id: tid.clone(),
            op: BlackboardOp::Write,
            key: "fact/live_key".to_owned(),
            layer: BlackboardLayer::Core,
            author: "worker-1".to_owned(),
        });
    });
    ui.render(cx);
    assert_eq!(ui.store_read(cx, |s| s.blackboard_ui.unread_mutations), 1);

    // 2. Clicking Blackboard tab clears unread count & shows live key
    ui.open_dock_tab(cx, "blackboard");
    assert_eq!(ui.store_read(cx, |s| s.blackboard_ui.unread_mutations), 0);
    ui.assert_visible(cx, "bb-entry-card-fact/live_key");

    // 3. Inject an expanded ToolKind::Blackboard work-log entry in chat & click "Open in Blackboard"
    ui.store_update(cx, |s| {
        s.right_dock_open = false;
        let entry = WorkLogEntry {
            id: "bb-call-1".to_owned(),
            kind: ToolKind::Blackboard,
            title: "bb_write".to_owned(),
            target: "fact/live_key".to_owned(),
            status: ToolStatus::Success,
            duration_ms: 42,
            summary: "Wrote Core fact".to_owned(),
            detail_output: r#"{"key":"fact/live_key","version":1}"#.to_owned(),
            expanded: true,
            diff_stats: None,
            delegated_agent: None,
        };
        s.timelines.entry(tid.clone()).or_default().push(
            TimelineItem::AssistantTurn {
                id: "turn-bb-1".to_owned(),
                model_id: "claude-sonnet-4-5".to_owned(),
                agent_backend: None,
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![entry],
                work_log_collapsed: false,
                markdown: "Recorded verified fact into Shared Blackboard.".to_owned(),
                segments: vec![
                    TurnSegment::ToolGroup {
                        id: "grp-bb".to_owned(),
                        entry_ids: vec!["bb-call-1".to_owned()],
                        collapsed: false,
                    },
                    TurnSegment::Markdown {
                        id: "md-bb-1".to_owned(),
                        text: "Recorded verified fact into Shared Blackboard.".to_owned(),
                    },
                ],
                is_streaming: false,
                duration_ms: 420,
                tokens_in: 120,
                tokens_out: 48,
                cached_tokens: 0,
                cost_usd: 0.0,
            },
        );
    });
    ui.render(cx);

    ui.assert_visible(cx, "wl-open-bb-bb-call-1");
    ui.click(cx, "wl-open-bb-bb-call-1");
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(
        ui.store_read(cx, |s| s.right_dock_tab),
        RightDockTab::Blackboard
    );
    assert_eq!(
        ui.store_read(cx, |s| s.blackboard_ui.highlighted_key.clone())
            .as_deref(),
        Some("fact/live_key")
    );
}

#[gpui_kit::test]
fn ui_blackboard_m14_scenario_and_populated_store_report_active(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Thread with `code-audit` scenario uses M14 Frontier Ledger (mutually exclusive with M04).
    //    Blackboard MUST report M14Active and NEVER show the conflicting "Enable M04" button.
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
            th.scenario_id = Some("code-audit".to_owned());
        }
        s.open_blackboard_panel();
    });
    ui.render(cx);

    assert_eq!(
        ui.store_read(
            cx,
            qioqio_desktop::state::DesktopStore::active_blackboard_activation
        ),
        qioqio_desktop::state::BlackboardActivation::M14Active
    );
    assert!(ui.store_read(
        cx,
        qioqio_desktop::state::DesktopStore::is_m04_blackboard_enabled_for_active_thread
    ));
    ui.assert_visible(cx, "bb-panel-root");
    ui.assert_absent(cx, "bb-enable-m04-btn");

    // 2. Plain thread (no M04/M14 enabled) whose session dir already has populated blackboard.jsonl
    //    (e.g. written via ACP MCP) MUST report StoreActive and show Summary Panel entry.
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
            th.scenario_id = None;
        }
        assert!(s.save_blackboard_entry(
            "audit:finding-1",
            r#"{"severity":"Critical","title":"Auth bypass"}"#,
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
        ));
    });
    ui.seed_completed_turn(cx, "Inspect findings", "Findings saved to blackboard.");
    ui.store_update(cx, |s| s.right_dock_open = false);
    ui.render(cx);

    assert_eq!(
        ui.store_read(
            cx,
            qioqio_desktop::state::DesktopStore::active_blackboard_activation
        ),
        qioqio_desktop::state::BlackboardActivation::StoreActive
    );
    ui.assert_visible(cx, "summary-overview-blackboard");
}
