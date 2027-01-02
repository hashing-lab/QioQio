//! Headless GPUI UI & state verification suite for M2-Desktop:
//! - `zero-day-audit` scenario picker & metadata (EN/ZH)
//! - `summary_panel` Mission Queue auto-hide, unit rows (`E#N`, `resource_lock`, `vantage`, findings),
//!   status counts, budget meter, Pause/Resume/Steer/Extend/Inspect dispatch, Cloud `untrusted` badge,
//!   and Quick Jumps (`Assets`, `Fact Cloud`)
//! - Critical alerts respecting `MAX_VISIBLE_TOASTS = 2`

mod ui_harness;

use gpui_kit::TestAppContext;
use qioqio_daemon::protocol::{
    ClientFrame, CloudWorkerTaskSummary, MissionStatus, MissionSummarySnapshot,
    MissionUnitSummary, ServerFrame, UnitStatus,
};
use qioqio_desktop::domain::{
    CANONICAL_DESKTOP_SCENARIOS, normalize_desktop_scenario_id, scenario_description,
    scenario_display_label, scenario_short_badge,
};
use qioqio_desktop::i18n::Locale;
use qioqio_desktop::state::{HarnessUiDelta, PrimaryMode, translate_server_frame};
use qioqio_desktop::ui::toast::{MAX_VISIBLE_TOASTS, select_visible_toasts};

use ui_harness::UiDriver;

fn sample_mission_snapshot(
    mission_status: MissionStatus,
    tokens_used: u64,
    token_budget: u64,
) -> MissionSummarySnapshot {
    MissionSummarySnapshot {
        mission_id: Some("mis-0day-1".to_owned()),
        title: "Zero-Day Audit Campaign".to_owned(),
        status: Some(mission_status),
        active_slots: 1,
        max_slots: 2,
        queued_count: 1,
        stalled_count: 1,
        completed_count: 0,
        total_tokens_used: tokens_used,
        mission_token_budget: token_budget,
        wall_secs_used: 120,
        mission_wall_budget_secs: 600,
        units: vec![
            MissionUnitSummary {
                unit_id: "u-auth".to_owned(),
                title: "Auth Router Audit".to_owned(),
                status: UnitStatus::Running,
                epoch: 2,
                resource_lock: Some("target://repo/auth".to_owned()),
                vantage: Some("unauth".to_owned()),
                verified_findings: 1,
                candidate_findings: 3,
                tokens_used: 20_000,
                wall_secs_used: 80,
                session_id: Some("sess-auth-e2".to_owned()),
            },
            MissionUnitSummary {
                unit_id: "u-rpc".to_owned(),
                title: "IPC Handler Audit".to_owned(),
                status: UnitStatus::Paused,
                epoch: 1,
                resource_lock: None,
                vantage: Some("admin".to_owned()),
                verified_findings: 0,
                candidate_findings: 2,
                tokens_used: 10_000,
                wall_secs_used: 40,
                session_id: None,
            },
        ],
        cloud_tasks: vec![CloudWorkerTaskSummary {
            task_id: "cw-task-42".to_owned(),
            kind: "deep_surface_scan".to_owned(),
            status: "completed".to_owned(),
            worker_id: Some("worker-1".to_owned()),
            provenance: Some("untrusted".to_owned()),
            artifact_count: 2,
            enqueued_mission_id: Some("mis-0day-1".to_owned()),
        }],
        updated_at_ms: 1_700_000_000_000,
    }
}

#[gpui_kit::test]
fn ui_zero_day_audit_scenario_picker_lists_and_selects_cleanly(cx: &mut TestAppContext) {
    assert!(CANONICAL_DESKTOP_SCENARIOS.contains(&"zero-day-audit"));
    assert_eq!(normalize_desktop_scenario_id("zero-day"), "zero-day-audit");
    assert_eq!(normalize_desktop_scenario_id("0day"), "zero-day-audit");
    assert_eq!(
        scenario_display_label("zero-day-audit", Locale::EnUs),
        "Zero-Day Audit"
    );
    assert_eq!(
        scenario_display_label("zero-day-audit", Locale::ZhCn),
        "零日审计"
    );
    assert_eq!(scenario_short_badge("zero-day-audit", Locale::EnUs), "0day");
    assert_eq!(scenario_short_badge("zero-day-audit", Locale::ZhCn), "零日");
    assert!(!scenario_description("zero-day-audit", Locale::EnUs).is_empty());
    assert!(!scenario_description("zero-day-audit", Locale::ZhCn).is_empty());

    let ui = UiDriver::launch_empty_thread(cx);
    ui.seed_completed_turn(
        cx,
        "Run systematic zero-day audit",
        "Ready to start surface coverage.",
    );
    ui.render(cx);

    // Scenario picker lists "zero-day-audit" cleanly.
    ui.click(cx, "summary-scenario-row");
    ui.assert_visible(cx, "ctx-item-sum-scenario-zero-day-audit");

    // Selecting "zero-day-audit" on the active thread updates summary projection & pill cleanly.
    ui.store_update(cx, |s| {
        s.set_active_thread_scenario("zero-day-audit");
    });
    ui.render(cx);

    let snap = ui.store_read(cx, |s| s.active_thread_summary().expect("summary snapshot"));
    assert_eq!(snap.scenario_id, "zero-day-audit");
}

#[gpui_kit::test]
fn ui_mission_queue_auto_hides_when_inactive_and_renders_full_controls_when_populated(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.seed_completed_turn(cx, "Start audit", "Audit initialized.");
    ui.render(cx);

    // 1. Auto-hide when active_mission_snapshot is None and cloud_tasks is empty.
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_absent(cx, "summary-sec-mission-queue");

    // 2. Translate ServerFrame::MissionSummarySnapshot and apply to DesktopStore.
    let wire_snap = sample_mission_snapshot(MissionStatus::Running, 30_000, 100_000);
    let deltas = translate_server_frame(
        ServerFrame::MissionSummarySnapshot(wire_snap),
        "thr-1",
        "turn-1",
    );
    assert_eq!(deltas.len(), 1);
    assert!(matches!(deltas[0], HarnessUiDelta::MissionSnapshotUpdated { .. }));

    ui.store_update(cx, |s| {
        for d in deltas {
            s.apply_harness_delta(d);
        }
    });
    ui.render(cx);

    // 3. Mission Queue section, status counts, budget meter, unit rows, badges & cloud sub-block render.
    ui.assert_visible(cx, "summary-sec-mission-queue");
    ui.assert_visible(cx, "mission-budget-meter");
    ui.assert_visible(cx, "mission-status-counts");
    ui.assert_visible(cx, "mission-unit-row-u-auth");
    ui.assert_visible(cx, "mission-unit-epoch-u-auth");
    ui.assert_visible(cx, "mission-unit-lock-u-auth");
    ui.assert_visible(cx, "mission-unit-vantage-u-auth");
    ui.assert_visible(cx, "mission-unit-pause-u-auth");
    ui.assert_visible(cx, "mission-unit-steer-u-auth");
    ui.assert_visible(cx, "mission-unit-inspect-u-auth");
    ui.assert_visible(cx, "mission-unit-row-u-rpc");
    ui.assert_visible(cx, "mission-unit-resume-u-rpc");
    ui.assert_visible(cx, "mission-cloud-tasks");
    ui.assert_visible(cx, "mission-cloud-task-cw-task-42");
    ui.assert_visible(cx, "mission-cloud-untrusted-cw-task-42");
    ui.assert_visible(cx, "mission-cloud-artifacts-cw-task-42");
    ui.assert_visible(cx, "mission-jump-assets");
    ui.assert_visible(cx, "mission-jump-fact-cloud");

    // 4. Pause & Resume dispatch exact ClientFrame::MissionControl payloads.
    ui.click(cx, "mission-unit-pause-u-auth");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: Some("u-auth".to_owned()),
            action: "pause".to_owned(),
            release_lock: false,
            message: None,
            additional_tokens: None,
            additional_wall_secs: None,
        })
    );

    ui.click(cx, "mission-unit-resume-u-rpc");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: Some("u-rpc".to_owned()),
            action: "resume".to_owned(),
            release_lock: false,
            message: None,
            additional_tokens: None,
            additional_wall_secs: None,
        })
    );

    // 5. Steer opens inline input & dispatches steer ClientFrame::MissionControl.
    ui.click(cx, "mission-unit-steer-u-auth");
    ui.assert_visible(cx, "mission-steer-input");
    ui.input(cx, "Focus on token parser");
    ui.click(cx, "mission-steer-send");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: Some("u-auth".to_owned()),
            action: "steer".to_owned(),
            release_lock: false,
            message: Some("Focus on token parser".to_owned()),
            additional_tokens: None,
            additional_wall_secs: None,
        })
    );

    // 6. Quick Jumps navigate to Assets and Fact Cloud explorers cleanly.
    ui.click(cx, "mission-jump-assets");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Assets
    );

    ui.store_update(cx, |s| {
        s.close_assets_explorer();
    });
    ui.render(cx);

    ui.click(cx, "mission-jump-fact-cloud");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::FactCloud
    );

    ui.store_update(cx, |s| {
        s.close_fact_cloud_explorer();
    });
    ui.render(cx);

    // 7. Inspect focuses unit's session thread cleanly.
    ui.click(cx, "mission-unit-inspect-u-auth");
    let active_title = ui.store_read(cx, |s| {
        s.active_thread().map(|t| t.title.clone()).unwrap_or_default()
    });
    assert_eq!(active_title, "Live · sess-auth-e2");
}

#[gpui_kit::test]
fn ui_mission_cloud_only_snapshot_and_max_visible_toasts_alerts(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.seed_completed_turn(cx, "Check cloud worker", "Monitoring tasks.");
    ui.render(cx);

    // Standalone cloud_tasks-only snapshot (mission_id = None, units = []).
    let cloud_only = MissionSummarySnapshot {
        mission_id: None,
        title: String::new(),
        status: None,
        active_slots: 0,
        max_slots: 0,
        queued_count: 0,
        stalled_count: 0,
        completed_count: 0,
        total_tokens_used: 0,
        mission_token_budget: 0,
        wall_secs_used: 0,
        mission_wall_budget_secs: 0,
        units: Vec::new(),
        cloud_tasks: vec![CloudWorkerTaskSummary {
            task_id: "cw-solo-9".to_owned(),
            kind: "repo_recon".to_owned(),
            status: "completed".to_owned(),
            worker_id: None,
            provenance: Some("untrusted".to_owned()),
            artifact_count: 1,
            enqueued_mission_id: None,
        }],
        updated_at_ms: 1_700_000_000_100,
    };

    ui.store_update(cx, |s| {
        s.clear_toasts();
        for d in translate_server_frame(
            ServerFrame::MissionSummarySnapshot(cloud_only),
            "thr-1",
            "turn-1",
        ) {
            s.apply_harness_delta(d);
        }
    });
    ui.render(cx);

    ui.assert_visible(cx, "summary-sec-mission-queue");
    ui.assert_absent(cx, "mission-budget-meter");
    ui.assert_visible(cx, "mission-cloud-task-cw-solo-9");
    ui.assert_visible(cx, "mission-cloud-untrusted-cw-solo-9");

    // Critical alerts: budget exhausted unit + mission paused on budget cap + untrusted cloud task.
    let mut alert_snap = sample_mission_snapshot(MissionStatus::Paused, 100_000, 100_000);
    alert_snap.units[0].status = UnitStatus::BudgetExhausted;

    ui.store_update(cx, |s| {
        s.clear_toasts();
        for d in translate_server_frame(
            ServerFrame::MissionSummarySnapshot(alert_snap),
            "thr-1",
            "turn-1",
        ) {
            s.apply_harness_delta(d);
        }
    });
    ui.render(cx);

    // Budget meter shows Extend button when paused on budget cap.
    ui.assert_visible(cx, "mission-extend-budget");
    ui.click(cx, "mission-extend-budget");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: None,
            action: "extend_budget".to_owned(),
            release_lock: false,
            message: None,
            additional_tokens: Some(50_000),
            additional_wall_secs: Some(600),
        })
    );

    // Verify MAX_VISIBLE_TOASTS = 2 caps rendered toasts while keeping critical alerts visible.
    let toasts = ui.store_read(cx, |s| s.toasts.clone());
    assert!(toasts.len() >= 3, "expected 3 alert toasts, got {}", toasts.len());
    let (visible, hidden) = select_visible_toasts(&toasts, MAX_VISIBLE_TOASTS);
    assert_eq!(MAX_VISIBLE_TOASTS, 2);
    assert_eq!(visible.len(), 2);
    assert!(hidden >= 1);
    ui.assert_visible(cx, "toast-stack");
    ui.assert_visible(cx, "toast-overflow-badge");
}

#[gpui_kit::test]
fn trusted_cloud_task_and_terminal_unit_controls_and_budget_unit_button(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
        s.config.summary_sections.mission_queue = true;
        s.summary_expand.mission_queue_collapsed = false;
        s.summary_expand.mission_queue_expanded = true;
        s.clear_toasts();
        let mut snap = sample_mission_snapshot(MissionStatus::Running, 10_000, 100_000);
        snap.units[0].status = UnitStatus::BudgetExhausted;
        snap.units[1].status = UnitStatus::Succeeded;
        snap.cloud_tasks = vec![CloudWorkerTaskSummary {
            task_id: "cw-trusted-1".into(),
            kind: "remote_build".into(),
            status: "completed".into(),
            worker_id: Some("worker-trusted".into()),
            provenance: Some("trusted".into()),
            artifact_count: 1,
            enqueued_mission_id: Some("mis-0day-1".into()),
        }];
        for d in translate_server_frame(
            ServerFrame::MissionSummarySnapshot(snap),
            "thr-1",
            "turn-1",
        ) {
            s.apply_harness_delta(d);
        }
    });
    ui.render(cx);

    // Trusted cloud task must NOT emit an untrusted alert toast.
    assert!(ui.store_read(cx, |s| {
        !s.toasts
            .iter()
            .any(|t| t.title.to_ascii_lowercase().contains("untrusted"))
    }));

    // Terminal unit hides Steer & Cancel buttons; BudgetExhausted unit exposes unit-level +Budget & Cancel.
    ui.assert_absent(cx, "mission-unit-steer-u-rpc");
    ui.assert_absent(cx, "mission-unit-cancel-u-rpc");
    ui.assert_visible(cx, "mission-unit-budget-u-auth");
    ui.assert_visible(cx, "mission-unit-cancel-u-auth");

    // Clicking unit-level +Budget targets unit_id = Some("u-auth").
    ui.click(cx, "mission-unit-budget-u-auth");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: Some("u-auth".to_owned()),
            action: "extend_budget".to_owned(),
            release_lock: false,
            message: None,
            additional_tokens: Some(50_000),
            additional_wall_secs: Some(600),
        })
    );

    // Clicking Cancel on u-auth emits cancel frame with unit_id = Some("u-auth").
    ui.click(cx, "mission-unit-cancel-u-auth");
    assert_eq!(
        ui.store_read(cx, |s| s.last_mission_control_frame.clone()),
        Some(ClientFrame::MissionControl {
            mission_id: "mis-0day-1".to_owned(),
            unit_id: Some("u-auth".to_owned()),
            action: "cancel".to_owned(),
            release_lock: true,
            message: None,
            additional_tokens: None,
            additional_wall_secs: None,
        })
    );
}
