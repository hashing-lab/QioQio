//! Headless GPUI UI audit & regression suite for the floating Summary Panel & Schedule system.
//!
//! Covers:
//! 1. Empty new thread hides BOTH Summary Card and Compact Pill (`is_empty_thread`).
//! 2. Non-empty thread hides empty sections (no empty placeholder rows) and renders zero scrollbars.
//! 3. Three-state transitions (`Expanded -> Pill -> Hidden -> Expanded`), section toggles, and `desktop.toml` persistence.
//! 4. Anti-occlusion geometry: right-aligned user bubbles never collide with the `296px` card on `1360x900`,
//!    and opening Right Dock (`Diff`) auto-folds the card to a compact pill without cramping messages.
//! 5. Multi-item collapse/expand (`sum-*-expand-toggle`), whole-section fold/unfold (`summary-sec-*-toggle`),
//!    accordion mutual-exclusion (prevents vertical overflow without scroll), and live `PlanUpdated` / SQLite persistence.
//! 6. `ScheduleModal` CRUD via `···` menu, `/schedule` / `/task` / `/milestone` slash commands, and busy-thread safe queueing.

mod ui_harness;

use chrono::Utc;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, ElementId, TestAppContext, px, size};

use qioqio_desktop::domain::{
    MilestoneSource, MilestoneStatus, PresetId, RightDockTab, ScheduleRunStatus, ScheduleTrigger,
    ScheduleWorkMode, ScheduledTask, SessionStatus, SummaryPanelMode, TaskSource, TaskStepStatus,
    ThreadMilestone, ThreadTaskItem, TimelineItem,
};
use qioqio_desktop::infra::config::DesktopConfig;
use qioqio_desktop::state::{LiveTurnEvent, SummaryQuickAddTarget};

use ui_harness::UiDriver;

/// Empty new thread MUST show neither the expanded summary card nor the compact pill.
/// A plain message does not fabricate a change count, file list, or activity section.
#[gpui_kit::test]
fn ui_summary_panel_absent_on_empty_thread_and_hides_empty_sections(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    ui.assert_absent(cx, "thread-summary-card");
    ui.assert_absent(cx, "thread-summary-pill");
    ui.assert_absent(cx, "summary-branch-row");
    ui.assert_visible(cx, "cmp-workspace-shelf");
    ui.assert_visible(cx, "hdr-toggle-summary");

    // A plain turn shows session identity but no empty review or activity sections.
    ui.seed_completed_turn(
        cx,
        "Audit the authentication middleware and add regression tests",
        "Inspected auth.rs and prepared the test plan.",
    );
    ui.render(cx);

    ui.assert_absent(cx, "cmp-workspace-shelf");
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "summary-branch-row");
    ui.assert_absent(cx, "summary-diff-row");
    ui.assert_absent(cx, "summary-overview-files");
    ui.assert_absent(cx, "summary-overview-terminal");
    ui.assert_absent(cx, "summary-sec-artifacts");
    ui.assert_absent(cx, "summary-sec-background");
    ui.assert_absent(cx, "summary-sec-subagents");
    ui.assert_absent(cx, "summary-sec-task");
    ui.assert_absent(cx, "summary-sec-schedule");
    ui.assert_absent(cx, "summary-sec-next");
    ui.assert_absent(cx, "summary-sec-milestones");

    // Quick-add from `...` menu reveals the Next Steps section immediately for first-item entry.
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-menu-add-task");
    ui.click(cx, "ctx-item-sum-menu-add-task");
    ui.assert_visible(cx, "summary-sec-next");
    assert_eq!(
        ui.store_read(cx, |s| s.summary_expand.quick_add_target),
        Some(SummaryQuickAddTarget::Task)
    );
}

#[gpui_kit::test]
fn ui_summary_overview_uses_scoped_records_and_only_shows_more_when_needed(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{ToolKind, ToolStatus, WorkLogEntry};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.seed_completed_turn(cx, "Prepare release notes", "Draft is ready.");
    ui.store_update(cx, |s| {
        let owner = s.active_thread_id.clone().unwrap();
        s.workspace_files_source = Some((owner.clone(), "/work/summary".into()));
        s.workspace_files = vec!["docs/notes.md".into(), "docs/failed.md".into()];
        let timeline = s.timelines.get_mut(&owner).unwrap();
        let log = timeline.iter_mut().find_map(|item| match item {
            TimelineItem::AssistantTurn { work_log, .. } => Some(work_log),
            _ => None,
        }).unwrap();
        log.extend([
            ("worker-1", ToolKind::SubAgent, ToolStatus::Success, "Check headings"),
            ("worker-2", ToolKind::SubAgent, ToolStatus::Running, "Check links"),
            ("worker-3", ToolKind::SubAgent, ToolStatus::Success, "Review wording"),
            ("written", ToolKind::Write, ToolStatus::Success, "/work/summary/docs/notes.md"),
            ("failed", ToolKind::Write, ToolStatus::Failed, "docs/failed.md"),
            ("unknown", ToolKind::Write, ToolStatus::Success, "docs/missing.md"),
        ].into_iter().map(|(id, kind, status, target)| WorkLogEntry {
            id: id.into(), kind, status, target: target.into(), title: id.into(),
            duration_ms: 0, summary: String::new(), detail_output: String::new(),
            expanded: false, diff_stats: None, delegated_agent: None,
        }));
        s.upsert_local_schedule(ScheduledTask {
            id: "summary-running-schedule".into(), project_id: String::new(),
            project_root: None, thread_id: Some(owner), session_dir: None,
            title: "Prepare memo".into(), prompt: "Prepare the memo".into(),
            trigger: ScheduleTrigger::Once { run_at_ms: 10 }, work_mode: ScheduleWorkMode::Act,
            enabled: true, tz_offset_secs: 0, next_run_at_ms: None, last_run_at_ms: Some(10),
            active_run_id: Some("running-1".into()), last_status: ScheduleRunStatus::Running,
            last_error: None, run_count: 1, max_runs: None, model: None, provider: None,
            profile: None, executor: None, max_retries: 0, retry_count: 0,
            retry_backoff_secs: None, webhook_url: None, created_at_ms: 1,
            updated_at_ms: 10,
        });
    });
    ui.assert_visible(cx, "summary-overview-files");
    ui.assert_visible(cx, "summary-overview-plugins");
    ui.assert_absent(cx, "summary-overview-terminal");
    ui.assert_visible(cx, "summary-sec-subagents");
    ui.assert_visible(cx, "summary-subagents-all");
    ui.assert_visible(cx, "summary-sec-background");
    ui.assert_visible(cx, "summary-background-summary-running-schedule");
    ui.assert_absent(cx, "summary-sec-schedule");
    ui.assert_visible(cx, "summary-sec-artifacts");
    ui.assert_visible(cx, "summary-artifacts-docs/notes.md");
    ui.assert_absent(cx, "summary-artifacts-docs/failed.md");
    ui.assert_absent(cx, "summary-artifacts-docs/missing.md");
    ui.assert_absent(cx, "summary-artifacts-all");

    ui.click(cx, "summary-subagents-all");
    ui.assert_visible(cx, "summary-subagents-list");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "summary-subagents-list");
    ui.store_update(cx, |s| {
        s.workspace_files_source.as_mut().unwrap().0 = "another-session".into();
        s.scheduled_tasks[0].last_status = ScheduleRunStatus::Succeeded;
    });
    ui.assert_absent(cx, "summary-overview-files");
    ui.assert_absent(cx, "summary-sec-artifacts");
    ui.assert_absent(cx, "summary-sec-background");
    ui.assert_visible(cx, "summary-sec-schedule");
}

/// Verifies 3-state transitions (`Expanded -> Pill -> Expanded -> Hidden -> Expanded`),
/// `...` context menu section toggles, and silent `desktop.toml` persistence.
#[gpui_kit::test]
fn ui_summary_panel_three_state_transitions_and_toml_persistence(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        s.add_milestone("Alpha Ship");
    });
    ui.render(cx);

    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "summary-branch-row");
    ui.assert_visible(cx, "summary-sec-milestones");
    ui.assert_absent(cx, "thread-summary-pill");
    ui.assert_absent(cx, "cmp-workspace-shelf");

    // 1. Fold to compact pill via card's collapse button
    ui.click(cx, "summary-fold-pill");
    ui.assert_absent(cx, "thread-summary-card");
    ui.assert_visible(cx, "thread-summary-pill");
    ui.assert_visible(cx, "summary-pill-branch");
    assert_eq!(
        ui.store_read(cx, |s| s.config.summary_panel_mode),
        SummaryPanelMode::Pill
    );

    // Verify persisted immediately to desktop.toml
    let cfg_path = ui.store_read(cx, |s| s.config_path.clone());
    let reloaded = DesktopConfig::load_or_default(&cfg_path).expect("reload config");
    assert_eq!(reloaded.summary_panel_mode, SummaryPanelMode::Pill);

    // 2. Click compact pill to expand back to card
    ui.click(cx, "thread-summary-pill");
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_absent(cx, "thread-summary-pill");

    // 3. Click header toggle button -> Hidden
    ui.click(cx, "hdr-toggle-summary");
    ui.assert_absent(cx, "thread-summary-card");
    ui.assert_absent(cx, "thread-summary-pill");
    assert_eq!(
        ui.store_read(cx, |s| s.config.summary_panel_mode),
        SummaryPanelMode::Hidden
    );

    // 4. Click header toggle button again -> Expanded
    ui.click(cx, "hdr-toggle-summary");
    ui.assert_visible(cx, "thread-summary-card");

    // 5. Open `...` menu and toggle off Milestones section -> hides section & persists to TOML
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-sec-toggle-milestones");
    ui.click(cx, "ctx-item-sum-sec-toggle-milestones");
    ui.assert_absent(cx, "summary-sec-milestones");
    let reloaded2 = DesktopConfig::load_or_default(&cfg_path).expect("reload config 2");
    assert!(!reloaded2.summary_sections.milestones);
    assert!(reloaded2.summary_sections.diff);
}

/// Verifies anti-occlusion geometry on wide (`1360x900`) and adaptive folding when Right Dock opens
/// or viewport shrinks below the wide threshold.
#[gpui_kit::test]
fn ui_summary_panel_anti_occlusion_geometry_and_adaptive_dock_folding(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    let first_usr_id = ui
        .store_read(cx, |s| {
            s.active_timeline().iter().find_map(|item| match item {
                TimelineItem::UserMessage { id, .. } => Some(format!("usr-bubble-{id}")),
                _ => None,
            })
        })
        .expect("preset should contain a UserMessage");

    let card_bounds = ui.bounds(cx, "thread-summary-card");
    let bubble_bounds = ui.bounds(cx, ElementId::Name(first_usr_id.clone().into()));
    let bubble_right = bubble_bounds.origin.x + bubble_bounds.size.width;
    let card_left = card_bounds.origin.x;

    assert!(
        bubble_right <= card_left,
        "right-aligned user bubble right edge ({bubble_right:?}) must NOT overlap summary card left edge ({card_left:?})"
    );

    // Composer card MUST stay strictly vertically aligned with the message column
    // when Summary Card is expanded AND when folded to a compact pill.
    let cmp_expanded = ui.bounds(cx, "cmp-card");
    let cmp_expanded_right = cmp_expanded.origin.x + cmp_expanded.size.width;
    assert!(
        (f32::from(bubble_right) - f32::from(cmp_expanded_right)).abs() <= 1.5,
        "composer right ({cmp_expanded_right:?}) must align vertically with timeline right ({bubble_right:?}) when summary card is expanded"
    );
    ui.click(cx, "summary-fold-pill");
    ui.render(cx);
    let bubble_pill_b = ui.bounds(cx, ElementId::Name(first_usr_id.into()));
    let cmp_pill_b = ui.bounds(cx, "cmp-card");
    let bubble_pill_right = bubble_pill_b.origin.x + bubble_pill_b.size.width;
    let cmp_pill_right = cmp_pill_b.origin.x + cmp_pill_b.size.width;
    assert!(
        (f32::from(bubble_pill_right) - f32::from(cmp_pill_right)).abs() <= 1.5,
        "composer right ({cmp_pill_right:?}) must align vertically with timeline right ({bubble_pill_right:?}) when summary card is folded"
    );
    ui.click(cx, "thread-summary-pill");
    ui.render(cx);

    // Click Diff row inside Summary Card -> opens Right Dock on Diff tab AND adaptively folds card to Pill
    ui.click(cx, "summary-diff-row");
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::Diff);
    ui.assert_absent(cx, "thread-summary-card");
    ui.assert_visible(cx, "thread-summary-pill");

    // Clicking the auto-folded pill in docked mode opens the card as a temporary overlay; Esc closes it
    ui.click(cx, "thread-summary-pill");
    ui.assert_visible(cx, "thread-summary-card");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "thread-summary-card");
    ui.assert_visible(cx, "thread-summary-pill");

    // Narrow viewport (`980x760`) also auto-folds to compact pill
    let narrow = UiDriver::launch_with_size(cx, size(px(980.0), px(760.0)));
    narrow.store_update(cx, |s| s.apply_preset(PresetId::IdleWorkspace));
    narrow.render(cx);
    narrow.assert_absent(cx, "thread-summary-card");
    narrow.assert_visible(cx, "thread-summary-pill");
}

/// Verifies live `PlanUpdated` ingestion, non-scrolling multi-item collapse/expand + accordion
/// mutual exclusion, whole-section collapse/expand, and inline task/milestone SQLite persistence.
#[gpui_kit::test]
fn ui_summary_panel_collapse_expand_accordion_and_sqlite_persistence(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // Push a rich live PlanUpdated with 1 active task, 4 pending next steps, and 4 milestones
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::PlanUpdated {
            thread_id: tid.clone(),
            turn_id: "turn-plan-1".into(),
            tasks: vec![
                ThreadTaskItem {
                    id: "t-live-1".into(),
                    thread_id: tid.clone(),
                    title: "Implement schedule endpoint".into(),
                    status: TaskStepStatus::InProgress,
                    source: TaskSource::NativePlan,
                    detail: "qioqiod /api/schedules".into(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "t-live-2".into(),
                    thread_id: tid.clone(),
                    title: "Add headless UI tests".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "t-live-3".into(),
                    thread_id: tid.clone(),
                    title: "Wire cron preview".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "t-live-4".into(),
                    thread_id: tid.clone(),
                    title: "Polish light/dark borders".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "t-live-5".into(),
                    thread_id: tid.clone(),
                    title: "Publish walkthrough".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
            ],
            milestones: vec![
                ThreadMilestone {
                    id: "m-live-1".into(),
                    thread_id: tid.clone(),
                    title: "Phase 1 Backend Green".into(),
                    status: MilestoneStatus::Active,
                    source: MilestoneSource::Agent,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                },
                ThreadMilestone {
                    id: "m-live-2".into(),
                    thread_id: tid.clone(),
                    title: "Phase 2 Tools Ready".into(),
                    status: MilestoneStatus::Planned,
                    source: MilestoneSource::Agent,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                },
                ThreadMilestone {
                    id: "m-live-3".into(),
                    thread_id: tid.clone(),
                    title: "Phase 3 Desktop Sync".into(),
                    status: MilestoneStatus::Planned,
                    source: MilestoneSource::Agent,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                },
            ],
            replace_all: false,
        });
    });
    ui.render(cx);

    // Compact preview shows first 2 next steps and hides #3/#4 behind `sum-next-expand-toggle`
    ui.assert_visible(cx, "sum-cur-done-t-live-1");
    ui.assert_visible(cx, "sum-next-t-live-2");
    ui.assert_visible(cx, "sum-next-t-live-3");
    ui.assert_absent(cx, "sum-next-t-live-4");
    ui.assert_visible(cx, "sum-next-expand-toggle");

    // Expand Next Steps -> reveals #4 & #5 cleanly without overflow
    ui.click(cx, "sum-next-expand-toggle");
    ui.assert_visible(cx, "sum-next-t-live-4");
    ui.assert_visible(cx, "sum-next-t-live-5");

    // Expanding Milestones accordion automatically collapses Next Steps back to compact preview
    ui.assert_visible(cx, "sum-ms-expand-toggle");
    ui.assert_absent(cx, "sum-ms-m-live-3");
    ui.click(cx, "sum-ms-expand-toggle");
    ui.assert_visible(cx, "sum-ms-m-live-3");
    ui.assert_absent(cx, "sum-next-t-live-4");

    // Whole-section collapse on Next Steps hides all its rows while keeping its header toggle visible
    ui.click(cx, "summary-sec-next-toggle");
    ui.assert_absent(cx, "sum-next-t-live-2");
    ui.assert_visible(cx, "summary-sec-next-toggle");
    ui.click(cx, "summary-sec-next-toggle");
    ui.assert_visible(cx, "sum-next-t-live-2");

    // Click milestone to advance Active -> Reached and verify persisted to SQLite
    ui.click(cx, "sum-ms-m-live-1");
    let persisted_ms = ui.store_read(cx, |s| s.db.load_all_thread_milestones().unwrap());
    assert_eq!(persisted_ms[&tid][0].status, MilestoneStatus::Reached);

    // Inline quick-add a user task
    ui.click(cx, "summary-task-add");
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let inp = shell.read(cx).summary_quick_add_input();
        inp.update(cx, |i, cx| {
            i.set_value("Verify 4 themes", window, cx);
        });
        window.render_frame(cx);
    })
    .expect("set quick add text");
    ui.click(cx, "summary-quick-add-confirm");

    let persisted_tasks = ui.store_read(cx, |s| s.db.load_all_thread_tasks().unwrap());
    assert!(
        persisted_tasks[&tid]
            .iter()
            .any(|t| t.title == "Verify 4 themes" && t.source == TaskSource::User),
        "inline user task must persist in SQLite"
    );
}

/// Verifies Schedule Modal creation via `...` menu when schedules section is hidden, multi-schedule
/// inline expand/collapse, `/schedule` & `/task` & `/milestone` slash commands, and busy-queue safety.
#[gpui_kit::test]
fn ui_schedule_modal_slash_commands_and_busy_queue_safety(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // Schedules section is hidden when empty; open Schedule Modal via `...` menu
    ui.assert_absent(cx, "summary-sec-schedule");
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-menu-manage-schedules");
    ui.click(cx, "ctx-item-sum-menu-manage-schedules");
    ui.assert_visible(cx, "schedule-modal");
    ui.assert_visible(cx, "sched-save-btn");

    // Fill Title, Trigger, Prompt and save
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let t_inp = shell.read(cx).schedule_title_input();
        let tr_inp = shell.read(cx).schedule_trigger_input();
        let p_inp = shell.read(cx).schedule_prompt_input();
        t_inp.update(cx, |i, cx| i.set_value("Hourly CI Check", window, cx));
        tr_inp.update(cx, |i, cx| i.set_value("1h", window, cx));
        p_inp.update(cx, |i, cx| {
            i.set_value("Run cargo test and summarize", window, cx)
        });
        window.render_frame(cx);
    })
    .expect("fill schedule modal inputs");

    ui.click(cx, "sched-save-btn");
    ui.assert_absent(cx, "schedule-modal");
    ui.assert_visible(cx, "summary-sec-schedule");

    let sched_id = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.title == "Hourly CI Check")
                .map(|t| t.id.clone())
        })
        .expect("created schedule must exist in store");
    ui.assert_visible(cx, format!("sum-sched-{sched_id}"));

    // Pause via summary card inline toggle button
    ui.click(cx, format!("sum-sched-toggle-{sched_id}"));
    assert!(
        !ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == sched_id)
            .unwrap()
            .enabled),
        "inline pause must disable schedule"
    );

    // 2. Slash commands add 2 more schedules (total 3 -> triggers inline expand/collapse), plus task & milestone
    ui.app_state.update(cx, |s, cx| {
        s.submit_prompt_and_stream(
            "/schedule add every 15m Check git status and report regressions".into(),
            cx,
        );
        s.submit_prompt_and_stream(
            "/schedule add every 30m Sweep lint warnings".into(),
            cx,
        );
        s.submit_prompt_and_stream("/task add Review PR comments".into(), cx);
        s.submit_prompt_and_stream("/milestone add Release Candidate Ready".into(), cx);
    });
    ui.render(cx);

    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.len()), 3);
    ui.assert_visible(cx, "sum-sched-expand-toggle");
    ui.click(cx, "sum-sched-expand-toggle");
    assert!(ui.store_read(cx, |s| s.summary_expand.schedules_expanded));

    assert!(ui.store_read(cx, |s| s
        .thread_tasks
        .get(&tid)
        .is_some_and(|v| v.iter().any(|t| t.title == "Review PR comments"))));
    assert!(ui.store_read(cx, |s| s
        .thread_milestones
        .get(&tid)
        .is_some_and(|v| v.iter().any(|m| m.title == "Release Candidate Ready"))));

    // 3. Safe busy-thread dispatch: insert an already-due schedule while active thread is Streaming
    let now_ms = Utc::now().timestamp_millis();
    ui.store_update(cx, |s| {
        s.set_active_status(SessionStatus::Streaming);
        s.upsert_local_schedule(ScheduledTask {
            id: "sched-due-busy".into(),
            project_id: s.active_project().map(|p| p.id.clone()).unwrap_or_default(),
            project_root: None,
            thread_id: Some(tid.clone()),
            session_dir: None,
            title: "Due During Stream".into(),
            prompt: "Summarize diff after turn".into(),
            trigger: ScheduleTrigger::Once {
                run_at_ms: now_ms - 1_000,
            },
            work_mode: ScheduleWorkMode::Act,
            enabled: true,
            tz_offset_secs: 0,
            next_run_at_ms: Some(now_ms - 1_000),
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: None,
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: now_ms - 60_000,
            updated_at_ms: now_ms - 60_000,
        });
    });

    ui.app_state.update(cx, |s, cx| {
        s.tick_schedules_live(cx);
    });
    ui.render(cx);

    let queued = ui.store_read(cx, |s| s.queued_messages.get(&tid).cloned().unwrap_or_default());
    assert!(
        queued
            .iter()
            .any(|q| q.text.contains("[Schedule · Due During Stream]")),
        "due schedule firing during an active turn must enqueue into queued_messages safely"
    );
}

/// Verifies:
/// 1. Same-year `Once` schedule edit round-trips cleanly (`YYYY-MM-DD HH:MM`) with zero parse error;
/// 2. `max_runs` UI input persists and renders alongside recent execution history (`schedule-recent-runs`);
/// 3. Background scheduled dispatch does NOT hijack `active_thread_id` or overwrite target thread `work_mode`,
///    and tracks completion truthfully (stays `Running` until turn ends rather than reporting fake `Succeeded`);
/// 4. Offline-created schedules survive daemon reconnect snapshot reconciliation, and startup/runtime
///    local calibration recovers stuck `Running` tasks and skips >5m overdue `Missed` runs.
#[gpui_kit::test]
fn ui_schedule_edit_once_max_runs_history_background_dispatch_and_recovery(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let fg_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let proj_id = ui.store_read(cx, |s| s.active_project().unwrap().id.clone());

    // Create a second background thread in Plan mode, then switch back to fg_tid
    let bg_tid = ui.store_update(cx, |s| {
        let id = s.create_thread(Some(proj_id.clone()), Some("Background Thread".into()));
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == id) {
            t.work_mode = qioqio_desktop::domain::WorkMode::Plan;
        }
        s.select_thread(&fg_tid);
        id
    });
    ui.render(cx);

    // 1. Open ScheduleModal, create a same-year Once schedule with max_runs = 3
    ui.app_state.update(cx, |s, cx| {
        s.store.open_schedule_modal(None);
        cx.notify();
    });
    ui.render(cx);
    ui.assert_visible(cx, "schedule-modal");

    // Switch trigger kind to Once, fill +30m, title, prompt, max_runs=3
    ui.click(cx, "sched-kind-once");
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        shell
            .read(cx)
            .schedule_title_input()
            .update(cx, |i, cx| i.set_value("Same-Year Once", window, cx));
        shell
            .read(cx)
            .schedule_trigger_input()
            .update(cx, |i, cx| i.set_value("+30m", window, cx));
        shell
            .read(cx)
            .schedule_prompt_input()
            .update(cx, |i, cx| i.set_value("Run once check", window, cx));
        shell
            .read(cx)
            .schedule_max_runs_input()
            .update(cx, |i, cx| i.set_value("3", window, cx));
        window.render_frame(cx);
    })
    .expect("fill once schedule modal");
    ui.click(cx, "sched-save-btn");
    ui.assert_absent(cx, "schedule-modal");

    let once_task = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.title == "Same-Year Once")
                .cloned()
        })
        .expect("created once schedule");
    assert_eq!(once_task.max_runs, Some(3));
    assert!(
        ui.store_read(cx, |s| s.offline_dirty_schedule_ids.contains(&once_task.id)),
        "offline-created schedule must be marked dirty for reconnect sync"
    );

    // Re-open in Edit mode and verify trigger input is seeded with full YYYY-MM-DD HH:MM and saves cleanly!
    ui.app_state.update(cx, |s, cx| {
        s.store.open_schedule_modal(Some(once_task.id.clone()));
        cx.notify();
    });
    ui.render(cx);
    let seeded_trigger = cx
        .update_window(ui.handle.into(), |_, _, cx| {
            shell.read(cx).schedule_trigger_input().read(cx).value().to_string()
        })
        .unwrap();
    assert!(
        seeded_trigger.len() >= 16 && seeded_trigger.chars().take(4).all(|c| c.is_ascii_digit()),
        "Once edit input must include YYYY-MM-DD HH:MM, got '{seeded_trigger}'"
    );
    ui.click(cx, "sched-save-btn");
    ui.assert_absent(cx, "schedule-modal");

    // 2. Seed recent run history and verify schedule-recent-runs renders in modal
    let now_ms = Utc::now().timestamp_millis();
    ui.store_update(cx, |s| {
        s.schedule_recent_runs.push(qioqio_desktop::domain::ScheduleRunRecord {
            id: "run-ui-1".into(),
            schedule_id: once_task.id.clone(),
            started_at_ms: now_ms - 10_000,
            finished_at_ms: Some(now_ms - 5_000),
            status: ScheduleRunStatus::Succeeded,
            executor: "qioqiod".into(),
            summary: Some("Verified cleanly".into()),
            error: None,
        });
        s.open_schedule_modal(None);
    });
    ui.render(cx);
    ui.assert_visible(cx, "schedule-recent-runs");
    ui.assert_visible(cx, "sched-run-run-ui-1");
    ui.app_state.update(cx, |s, cx| {
        s.store.close_schedule_modal();
        cx.notify();
    });
    ui.render(cx);

    // 3. Offline schedule survives empty daemon snapshot reconciliation on reconnect
    let pending_push = ui.store_update(cx, |s| s.apply_daemon_schedules_snapshot(Vec::new(), Vec::new()));
    assert!(
        pending_push.iter().any(|t| t.id == once_task.id),
        "offline schedule must be returned for upstream push rather than wiped"
    );
    assert!(
        ui.store_read(cx, |s| s.scheduled_tasks.iter().any(|t| t.id == once_task.id)),
        "offline schedule must remain visible in store"
    );

    // 4. Background dispatch does NOT steal active_thread_id or mutate bg_tid work_mode,
    //    and leaves schedule in Running (tracked in active_schedule_turns) until turn finishes!
    let bg_sched = ScheduledTask {
        id: "sched-bg-1".into(),
        project_id: proj_id.clone(),
        project_root: None,
        thread_id: Some(bg_tid.clone()),
        session_dir: None,
        title: "BG Patrol".into(),
        prompt: "Check background logs".into(),
        trigger: ScheduleTrigger::Interval { every_secs: 120 },
        work_mode: ScheduleWorkMode::Act,
        enabled: true,
        tz_offset_secs: 0,
        next_run_at_ms: Some(now_ms - 2_000),
        last_run_at_ms: None,
        active_run_id: None,
        last_status: ScheduleRunStatus::Idle,
        last_error: None,
        run_count: 0,
        max_runs: None,
        model: None,
        provider: None,
        profile: None,
        executor: None,
        max_retries: 0,
        retry_count: 0,
        retry_backoff_secs: None,
        webhook_url: None,
        created_at_ms: now_ms - 60_000,
        updated_at_ms: now_ms - 60_000,
    };
    ui.store_update(cx, |s| {
        s.upsert_local_schedule(bg_sched);
    });
    ui.app_state.update(cx, |s, cx| {
        s.tick_schedules_live(cx);
    });
    ui.render(cx);

    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(fg_tid.clone()),
        "background scheduled task must NOT steal user's active thread focus"
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .threads
            .iter()
            .find(|t| t.id == bg_tid)
            .unwrap()
            .work_mode),
        qioqio_desktop::domain::WorkMode::Plan,
        "scheduled task work_mode must NOT permanently overwrite target thread's work_mode"
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == "sched-bg-1")
            .unwrap()
            .last_status),
        ScheduleRunStatus::Running,
        "scheduled task must NOT prematurely report Succeeded before turn completes"
    );
    assert!(
        ui.store_read(cx, |s| s.active_schedule_turns.values().any(|(id, _)| id == "sched-bg-1")),
        "turn_id -> schedule_id must be tracked for truthful completion reporting"
    );

    // 5. Startup local recovery clears stuck Running tasks & runtime sleep/wake skips >5m overdue tasks
    ui.store_update(cx, |s| {
        s.calibrate_local_missed_schedules(now_ms + 5_000);
    });
    assert_eq!(
        ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == "sched-bg-1")
            .unwrap()
            .last_status),
        ScheduleRunStatus::Failed,
        "startup calibration must unstick Running tasks to Failed"
    );
    let claimed_after_sleep = ui.store_update(cx, |s| {
        s.claim_due_local_schedules(now_ms + 3 * 3_600_000)
    });
    assert!(
        claimed_after_sleep.is_empty(),
        "runtime wake after >5m overdue must mark Missed instead of firing"
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == "sched-bg-1")
            .unwrap()
            .last_status),
        ScheduleRunStatus::Missed
    );
}

/// Verifies that the Summary Panel renders the active Harness scenario (`summary-scenario-row`),
/// supports interactive switching + SQLite persistence, displays a compact pill badge only for
/// specialized (non-`minimal`) scenarios, and reflects live `LiveTurnEvent::ScenarioUpdated`.
#[gpui_kit::test]
fn ui_summary_panel_displays_switches_and_persists_live_scenario(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.assert_absent(cx, "summary-scenario-row");

    ui.seed_completed_turn(
        cx,
        "Audit the OAuth callback flow",
        "Starting inspection of OAuth routes.",
    );
    ui.render(cx);

    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "summary-scenario-row");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_summary().map(|snap| snap.scenario_id)),
        Some("minimal".to_owned())
    );

    // Minimal scenario stays quiet in the collapsed pill
    ui.click(cx, "summary-fold-pill");
    ui.assert_visible(cx, "thread-summary-pill");
    ui.assert_absent(cx, "summary-pill-scenario");
    ui.click(cx, "thread-summary-pill");
    ui.assert_visible(cx, "summary-scenario-row");

    // Click scenario row -> switch to Code Audit -> persists to thread & shows pill chip
    ui.click(cx, "summary-scenario-row");
    ui.assert_visible(cx, "ctx-item-sum-scenario-code-audit");
    ui.click(cx, "ctx-item-sum-scenario-code-audit");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_summary().map(|snap| snap.scenario_id)),
        Some("code-audit".to_owned())
    );
    let persisted_sc = ui.store_read(cx, |s| {
        s.active_thread().and_then(|t| t.scenario_id.clone())
    });
    assert_eq!(persisted_sc.as_deref(), Some("code-audit"));

    ui.click(cx, "summary-fold-pill");
    ui.assert_visible(cx, "summary-pill-scenario");
    ui.click(cx, "thread-summary-pill");

    // Live runtime hot-switch updates active thread scenario immediately
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::ScenarioUpdated {
            thread_id: tid,
            turn_id: "turn-sc-1".into(),
            scenario_id: "cyber".into(),
        });
    });
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_summary().map(|snap| snap.scenario_id)),
        Some("cyber".to_owned())
    );
    ui.assert_visible(cx, "summary-scenario-row");
}

/// Verifies full Summary Panel Todo checklist UX:
/// - Checking off pending items moves them into collapsible Completed group (`sum-todo-completed-toggle`)
/// - Unchecking completed items restores them to Pending, delete (`sum-todo-del-*`) removes items
/// - All-done state stays visible with green progress bar and `sum-todo-clear-done`
/// - `/todo` slash commands (`add`, `done`, `clear done`, `clear`) & `replace_all: true` live updates
/// - Hiding `Current Task` surfaces active `InProgress` item inline inside Todos (`sum-todo-active-*`)
#[gpui_kit::test]
fn ui_summary_panel_todo_checklist_completed_toggle_clear_and_slash_todo(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // 1. Live `todo` tool update (`replace_all: true`) with 1 active, 2 pending, 1 completed
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::PlanUpdated {
            thread_id: tid.clone(),
            turn_id: "turn-todo-1".into(),
            tasks: vec![
                ThreadTaskItem {
                    id: "td-1".into(),
                    thread_id: tid.clone(),
                    title: "Done step".into(),
                    status: TaskStepStatus::Completed,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "td-2".into(),
                    thread_id: tid.clone(),
                    title: "Active step".into(),
                    status: TaskStepStatus::InProgress,
                    source: TaskSource::NativePlan,
                    detail: "in progress".into(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "td-3".into(),
                    thread_id: tid.clone(),
                    title: "Pending step A".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
                ThreadTaskItem {
                    id: "td-4".into(),
                    thread_id: tid.clone(),
                    title: "Pending step B".into(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::User,
                    detail: String::new(),
                    updated_at_ms: 100,
                },
            ],
            milestones: Vec::new(),
            replace_all: true,
        });
    });
    ui.render(cx);

    ui.assert_visible(cx, "summary-sec-task");
    ui.assert_visible(cx, "summary-sec-next");
    ui.assert_visible(cx, "sum-next-td-3");
    ui.assert_visible(cx, "sum-next-td-4");
    ui.assert_visible(cx, "sum-todo-completed-toggle");
    ui.assert_absent(cx, "sum-done-td-1");

    // 2. Expand Completed group -> shows completed item -> click to uncheck back to Pending
    ui.click(cx, "sum-todo-completed-toggle");
    ui.assert_visible(cx, "sum-done-td-1");
    ui.click(cx, "sum-done-toggle-td-1");
    assert_eq!(
        ui.store_read(cx, |s| s
            .thread_tasks
            .get(&tid)
            .unwrap()
            .iter()
            .find(|t| t.id == "td-1")
            .unwrap()
            .status),
        TaskStepStatus::Pending
    );

    // 3. Delete one pending item via inline `x` button
    ui.click(cx, "sum-todo-del-td-3");
    assert!(ui.store_read(cx, |s| !s
        .thread_tasks
        .get(&tid)
        .unwrap()
        .iter()
        .any(|t| t.id == "td-3")));

    // 4. Hiding Current Task section surfaces InProgress todo inline inside Todos
    ui.store_update(cx, |s| {
        s.config.summary_sections.current_task = false;
    });
    ui.render(cx);
    ui.assert_absent(cx, "summary-sec-task");
    ui.assert_visible(cx, "sum-todo-active-td-2");

    // 5. Complete every remaining item -> Todos section stays visible in all-done mode with Clear button
    ui.click(cx, "sum-todo-active-done-td-2");
    ui.click(cx, "sum-next-toggle-td-1");
    ui.click(cx, "sum-next-toggle-td-4");
    ui.assert_visible(cx, "summary-sec-next");
    ui.assert_visible(cx, "sum-done-td-1");
    ui.assert_visible(cx, "sum-todo-clear-done");

    // 6. Click Clear done -> empties completed tasks and hides empty Todos section
    ui.click(cx, "sum-todo-clear-done");
    ui.assert_absent(cx, "summary-sec-next");
    assert!(ui.store_read(cx, |s| s.thread_tasks.get(&tid).is_none_or(Vec::is_empty)));

    // 7. `/todo` slash commands: add, done, clear done, and replace_all clear from runtime
    ui.app_state.update(cx, |s, cx| {
        s.submit_prompt_and_stream("/todo add Verify todo tool".into(), cx);
        s.submit_prompt_and_stream("/todo add Capture screenshots".into(), cx);
        s.submit_prompt_and_stream("/todo done 1".into(), cx);
    });
    ui.render(cx);
    let snap = ui.store_read(cx, |s| s.active_thread_summary().unwrap());
    assert_eq!(snap.tasks_done, 1);
    assert_eq!(snap.tasks_total, 2);
    assert_eq!(snap.completed_todos.len(), 1);
    assert_eq!(snap.next_steps.len(), 1);

    ui.app_state.update(cx, |s, cx| {
        s.submit_prompt_and_stream("/todo clear done".into(), cx);
    });
    ui.render(cx);
    let snap2 = ui.store_read(cx, |s| s.active_thread_summary().unwrap());
    assert_eq!(snap2.tasks_total, 1);
    assert_eq!(snap2.completed_todos.len(), 0);

    // Agent `todo(action="clear")` delivers `replace_all: true` with empty tasks -> clears all
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::PlanUpdated {
            thread_id: tid.clone(),
            turn_id: "turn-todo-clear".into(),
            tasks: Vec::new(),
            milestones: Vec::new(),
            replace_all: true,
        });
    });
    ui.render(cx);
    ui.assert_absent(cx, "summary-sec-next");
}
