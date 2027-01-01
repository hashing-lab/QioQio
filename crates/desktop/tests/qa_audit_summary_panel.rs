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
//! 6. `schedules page` CRUD via `···` menu, `/schedule` / `/task` / `/milestone` slash commands, and busy-thread safe queueing.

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
fn ui_summary_quick_add_opens_inline_editor_in_narrow_layout(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, PlatformInput};

    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(680.)));
    ui.seed_completed_turn(cx, "Organize release notes", "Draft is ready.");
    let draft = "保留摘要旁的草稿🙂";
    ui.set_composer_text(cx, draft);
    for (menu_id, title, cancel) in [
        ("ctx-item-sum-menu-add-task", "Do not add this item", true),
        ("ctx-item-sum-menu-add-task", "Polish examples", false),
        ("ctx-item-sum-menu-add-milestone", "Publish notes", false),
    ] {
        ui.assert_visible(cx, "thread-summary-pill");
        let at = ui.bounds(cx, "thread-summary-pill").center();
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.render_frame(cx);
        })
        .unwrap();
        ui.click(cx, menu_id);
        ui.assert_visible(cx, "thread-summary-card");
        ui.assert_visible(cx, "summary-quick-add-confirm");
        ui.input(cx, title);
        ui.press(cx, if cancel { "escape" } else { "enter" });
        assert_eq!(ui.composer_text(cx), draft);
        ui.assert_absent(cx, "summary-quick-add-confirm");
        if cancel {
            ui.assert_visible(cx, "thread-summary-pill");
        } else {
            ui.click(cx, "summary-fold-pill");
        }
        assert_eq!(
            ui.store_read(cx, |s| s.config.summary_panel_mode),
            SummaryPanelMode::Expanded
        );
    }
    let snap = ui.store_read(cx, |s| s.active_thread_summary().unwrap());
    assert!(!snap.next_steps.iter().any(|step| step.title.contains("Do not add this item")));
    assert!(snap.next_steps.iter().any(|step| step.title == "Polish examples"));
    assert!(snap.milestones.iter().any(|milestone| milestone.title == "Publish notes"));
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
            ("worker-4", ToolKind::SubAgent, ToolStatus::Success, "Verify tables"),
            ("worker-5", ToolKind::SubAgent, ToolStatus::Success, "Audit links"),
            ("worker-6", ToolKind::SubAgent, ToolStatus::Success, "Check footnotes"),
            ("written", ToolKind::Write, ToolStatus::Success, "/work/summary/docs/notes.md"),
            ("failed", ToolKind::Write, ToolStatus::Failed, "docs/failed.md"),
            ("unknown", ToolKind::Write, ToolStatus::Success, "docs/missing.md"),
        ].into_iter().map(|(id, kind, status, target)| WorkLogEntry {
            id: id.into(), kind, status, target: target.into(),
            title: if kind == ToolKind::SubAgent { "spawn_subagent" } else { id }.into(),
            duration_ms: 0, summary: String::new(), detail_output: String::new(),
            expanded: false, diff_stats: None, delegated_agent: None,
        }));
        s.upsert_local_schedule(ScheduledTask {
            id: "summary-running-schedule".into(), project_id: String::new(),
            project_root: None, thread_id: Some(owner), session_dir: None, session_mode: None,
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
    ui.assert_visible(cx, "summary-overview-terminal");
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
    ui.assert_absent(cx, "summary-overview-terminal");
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

    // Compact preview shows first 2 next steps and hides #3/#4 behind `sum-next-expand-toggle`.
    // Todo status is agent-managed: no manual completion check button on current task.
    ui.assert_absent(cx, "sum-cur-done-t-live-1");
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

    // Milestones are agent-managed: clicking a row must NOT mutate its status.
    ui.click(cx, "sum-ms-m-live-1");
    let persisted_ms = ui.store_read(cx, |s| s.db.load_all_thread_milestones().unwrap());
    assert_eq!(persisted_ms[&tid][0].status, MilestoneStatus::Active);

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
fn ui_schedule_failure_notices_are_opt_in_and_deduplicated(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ScheduleRunRecord;
    use qioqio_desktop::infra::http_client::GatewayEndpointConfig;
    let ui = UiDriver::launch_empty_thread(cx);
    let now = Utc::now().timestamp_millis();
    let run = |id: &str, status| ScheduleRunRecord {
        id: id.into(), schedule_id: "synthetic-alert".into(),
        started_at_ms: now - 100, finished_at_ms: (status == ScheduleRunStatus::Failed).then_some(now),
        status, executor: "fixture".into(), trigger_origin: None, summary: None, error: None,
    };
    ui.store_update(cx, |s| {
        s.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(0, None)));
        s.clear_toasts();
        assert!(!s.config.schedule_failure_notices);
        s.apply_daemon_schedules_snapshot(Vec::new(), vec![run("prior", ScheduleRunStatus::Failed)]);
        assert!(s.toasts.is_empty());
        s.config.schedule_failure_notices = true;
        s.apply_daemon_schedules_snapshot(Vec::new(), vec![
            run("prior", ScheduleRunStatus::Failed), run("fresh", ScheduleRunStatus::Running),
        ]);
        assert!(s.toasts.is_empty());
        let completed = vec![run("prior", ScheduleRunStatus::Failed), run("fresh", ScheduleRunStatus::Failed)];
        s.apply_daemon_schedules_snapshot(Vec::new(), completed.clone());
        assert_eq!(s.toasts.len(), 1);
        s.apply_daemon_schedules_snapshot(Vec::new(), completed);
        assert_eq!(s.toasts.len(), 1);
        s.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(1, None)));
        s.apply_daemon_schedules_snapshot(Vec::new(), vec![run("other", ScheduleRunStatus::Failed)]);
        assert_eq!(s.toasts.len(), 1, "changing endpoint must not notify about old failures");
    });
}

#[gpui_kit::test]
fn ui_schedule_review_line_goes_to_unsent_draft(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, PlatformInput};
    use qioqio_desktop::domain::{DiffHunk, DiffLine, DiffLineKind, DiffFile, FileChangeStatus};
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        let thread = s.active_thread_id.clone().unwrap();
        s.diffs.insert(thread, vec![DiffFile {
            id: "fixture-review".into(), path: "notes.md".into(), staged: false,
            language: "markdown".into(), added: 1, removed: 0, checkpoint_turn: None,
            status: FileChangeStatus::Modified,
            hunks: vec![DiffHunk { id: "fixture-hunk".into(), staged: false, header: "@@".into(),
                lines: vec![DiffLine { kind: DiffLineKind::Added, old_line: None,
                    new_line: Some(17), content: "Fixture note".into() }] }],
        }]);
        s.diff_view_mode = qioqio_desktop::domain::DiffViewMode::Unified;
        s.diff_scope = qioqio_desktop::domain::DiffScope::Uncommitted;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Diff;
        s.selected_diff_file_id = Some("fixture-review".into());
    });
    ui.set_composer_text(cx, "Existing draft");
    let timeline_count = ui.store_read(cx, |s| s.active_timeline().len());
    let at = ui.bounds(cx, "diff-uline-fixture-review-fixture-hunk-0").center();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Right, position: at, modifiers: Modifiers::default(),
            click_count: 1, first_mouse: false,
        }), cx);
        window.render_frame(cx);
    }).unwrap();
    ui.click(cx, "ctx-item-diff-review-line");
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        shell.read(cx).review_note_input().update(cx, |input, cx| {
            input.set_value("Explain this sentence.", window, cx);
        });
        window.render_frame(cx);
    }).unwrap();
    ui.click(cx, "diff-review-draft");
    let draft = ui.composer_text(cx);
    assert!(draft.starts_with("Existing draft"));
    assert!(draft.contains("notes.md:L17"));
    assert!(draft.contains("Explain this sentence."));
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), timeline_count);
}

#[gpui_kit::test]
fn ui_schedule_summary_opens_only_the_current_run_and_waits_for_its_record(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ScheduleRunRecord;
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let now = Utc::now().timestamp_millis();
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone().expect("fixture thread"));
    ui.store_update(cx, |s| {
        s.set_summary_panel_mode(SummaryPanelMode::Expanded);
        let mut task: ScheduledTask = serde_json::from_value(serde_json::json!({
            "id": "fixture-current-plan",
            "title": "Summarize today's build",
            "threadId": thread,
            "prompt": "Read the sample build note",
            "enabled": false,
            "trigger": { "kind": "interval", "everySecs": 600 }
        })).unwrap();
        task.last_status = ScheduleRunStatus::Running;
        task.last_run_at_ms = Some(now);
        task.active_run_id = Some("fixture-live-run".into());
        s.upsert_local_schedule(task);
        s.schedule_local_recent_runs.push(ScheduleRunRecord {
            id: "fixture-past-run".into(),
            schedule_id: "fixture-current-plan".into(),
            started_at_ms: now - 5_000,
            finished_at_ms: Some(now - 4_000),
            status: ScheduleRunStatus::Succeeded,
            executor: "desktop".into(),
            trigger_origin: None,
            summary: Some("Past sample".into()),
            error: None,
        });
    });

    ui.assert_visible(cx, "summary-background-fixture-current-plan");
    ui.click(cx, "summary-background-fixture-current-plan");
    ui.assert_visible(cx, "schedules-page");
    ui.assert_visible(cx, "sched-history-scope");
    ui.assert_visible(cx, "sched-current-run-awaiting-record");
    ui.assert_visible(cx, "sched-run-fixture-past-run");
    ui.assert_absent(cx, "sched-run-detail-fixture-past-run");
    ui.assert_absent(cx, "schedule-editor");

    ui.store_update(cx, |s| {
        s.schedule_local_recent_runs.push(ScheduleRunRecord {
            id: "fixture-live-run".into(),
            schedule_id: "fixture-current-plan".into(),
            started_at_ms: now,
            finished_at_ms: None,
            status: ScheduleRunStatus::Running,
            executor: "desktop".into(),
            trigger_origin: None,
            summary: None,
            error: None,
        });
    });
    ui.assert_absent(cx, "sched-current-run-awaiting-record");
    ui.assert_visible(cx, "sched-run-detail-fixture-live-run");
    ui.assert_absent(cx, "sched-run-detail-fixture-past-run");
    ui.click(cx, "sched-run-details-fixture-live-run");
    ui.assert_absent(cx, "sched-run-detail-fixture-live-run");
    assert!(ui.store_read(cx, |s| s.active_schedule_turns.is_empty()
        && s.active_thread_id.as_deref() == Some(thread.as_str())));
}

#[gpui_kit::test]
fn ui_schedule_plan_history_isolated_scope_and_return_to_all(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ScheduleRunRecord;
    let ui = UiDriver::launch_empty_thread(cx);
    let now = Utc::now().timestamp_millis();
    ui.store_update(cx, |s| {
        for (id, title) in [
            ("fixture-alpha", "Test Alpha plan"),
            ("fixture-beta", "Test Beta plan"),
            ("fixture-new", "Test empty plan"),
        ] {
            let task: ScheduledTask = serde_json::from_value(serde_json::json!({
                "id": id,
                "title": title,
                "prompt": "Summarize a sample note",
                "enabled": false,
                "trigger": { "kind": "interval", "everySecs": 600 }
            })).unwrap();
            s.upsert_local_schedule(task);
        }
        s.schedule_local_recent_runs = [
            ("alpha-good", "fixture-alpha", ScheduleRunStatus::Succeeded),
            ("alpha-bad", "fixture-alpha", ScheduleRunStatus::Failed),
            ("beta-bad", "fixture-beta", ScheduleRunStatus::Failed),
        ].into_iter().map(|(id, schedule_id, status)| ScheduleRunRecord {
            id: id.into(),
            schedule_id: schedule_id.into(),
            started_at_ms: now - 4_000,
            finished_at_ms: Some(now - 2_000),
            status,
            executor: "desktop".into(),
            trigger_origin: None,
            summary: None,
            error: (status == ScheduleRunStatus::Failed).then(|| "Simulated failure".into()),
        }).collect();
        s.open_schedules_page();
    });

    ui.assert_absent(cx, "sched-row-history-fixture-new");
    ui.click(cx, "sched-row-history-fixture-alpha");
    ui.assert_visible(cx, "sched-history-scope");
    ui.assert_visible(cx, "sched-run-alpha-good");
    ui.assert_visible(cx, "sched-run-alpha-bad");
    ui.assert_absent(cx, "sched-run-beta-bad");

    // Filtering within a plan cannot surface another plan's failures.
    ui.click(cx, "sched-filter-attention");
    ui.assert_visible(cx, "sched-run-alpha-bad");
    ui.assert_absent(cx, "sched-run-alpha-good");
    ui.assert_absent(cx, "sched-run-beta-bad");
    ui.click(cx, "sched-run-details-alpha-bad");
    ui.assert_visible(cx, "sched-run-error");

    ui.click(cx, "sched-history-show-all");
    ui.assert_absent(cx, "sched-history-scope");
    ui.assert_absent(cx, "sched-run-error");
    ui.assert_visible(cx, "sched-run-alpha-good");
    ui.assert_visible(cx, "sched-run-beta-bad");

    ui.click(cx, "schedule-list-tab");
    ui.click(cx, "sched-row-history-fixture-beta");
    ui.assert_visible(cx, "sched-run-beta-bad");
    ui.assert_absent(cx, "sched-run-alpha-bad");
    ui.click(cx, "schedule-history-tab");
    ui.assert_absent(cx, "sched-history-scope");
    ui.assert_visible(cx, "sched-run-alpha-bad");
    assert!(ui.store_read(cx, |s| s.active_schedule_turns.is_empty()
        && s.scheduled_tasks.iter().all(|task| task.run_count == 0)));
}

#[gpui_kit::test]
fn ui_schedule_history_filters_details_paging_and_source_scope(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ScheduleRunRecord;
    use qioqio_desktop::infra::http_client::GatewayEndpointConfig;

    let ui = UiDriver::launch_empty_thread(cx);
    let now = Utc::now().timestamp_millis();
    let make_run = |id: String, status: ScheduleRunStatus, relative_ms: i64| {
        let started = now - relative_ms;
        ScheduleRunRecord {
            id,
            schedule_id: "fixture-plan".into(),
            started_at_ms: started,
            finished_at_ms: (status != ScheduleRunStatus::Queued).then_some(started + 1_000),
            status,
            executor: "desktop".into(),
            trigger_origin: None,
            summary: (status == ScheduleRunStatus::Succeeded).then(|| "Synthetic summary".into()),
            error: (status == ScheduleRunStatus::Failed).then(|| "Synthetic failure; inspect settings.".into()),
        }
    };
    ui.store_update(cx, |s| {
        s.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(0, None)));
        s.schedule_local_recent_runs = (0..22).rev().map(|i| make_run(
            format!("local-record-{i}"),
            ScheduleRunStatus::Succeeded,
            10_000 + i * 2_000,
        )).collect();
        s.apply_daemon_schedules_snapshot(Vec::new(), vec![
            make_run("remote-queued".into(), ScheduleRunStatus::Queued, 1_000),
            make_run("remote-failed".into(), ScheduleRunStatus::Failed, 2_000),
        ]);
        s.open_schedules_page();
    });
    ui.click(cx, "schedule-history-tab");
    ui.assert_visible(cx, "sched-run-remote-queued");
    ui.assert_visible(cx, "sched-run-local-record-0");
    ui.assert_absent(cx, "sched-run-local-record-21");

    // Filtered views hide unrelated runs and preserve the distinction between
    // a queued execution and a known failure.
    ui.click(cx, "sched-filter-active");
    ui.assert_visible(cx, "sched-run-remote-queued");
    ui.assert_absent(cx, "sched-run-remote-failed");
    ui.click(cx, "sched-run-details-remote-queued");
    ui.assert_visible(cx, "sched-run-detail-remote-queued");
    ui.assert_absent(cx, "sched-run-error");

    ui.click(cx, "sched-filter-attention");
    ui.assert_visible(cx, "sched-run-remote-failed");
    ui.assert_absent(cx, "sched-run-detail-remote-queued");
    ui.click(cx, "sched-run-details-remote-failed");
    ui.assert_visible(cx, "sched-run-error");
    ui.click(cx, "sched-run-details-remote-failed");
    ui.assert_absent(cx, "sched-run-error");

    ui.click(cx, "sched-filter-success");
    ui.assert_visible(cx, "sched-run-local-record-0");
    ui.assert_absent(cx, "sched-run-remote-queued");
    ui.assert_absent(cx, "sched-run-local-record-21");
    ui.scroll(cx, "sched-history-scroll-Succeeded", -3_000.0);
    ui.click(cx, "sched-history-more");
    assert!(ui.exists(cx, "sched-run-local-record-21"));
    ui.click(cx, "sched-filter-attention");

    // A different endpoint must not expose the previous daemon's cached records.
    ui.store_update(cx, |s| {
        s.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(1, None)));
    });
    ui.assert_visible(cx, "sched-history-empty");
    ui.assert_absent(cx, "sched-run-remote-failed");
    ui.click(cx, "sched-filter-all");
    ui.assert_visible(cx, "sched-run-local-record-0");
    ui.assert_absent(cx, "sched-run-remote-queued");
}

#[gpui_kit::test]
fn ui_schedule_page_navigation_preserves_thread_and_composer_draft(cx: &mut TestAppContext) {
    use qioqio_desktop::state::PrimaryMode;
    let ui = UiDriver::launch_empty_thread(cx);
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    let draft = "An unsent message to keep when browsing schedules";
    ui.set_composer_text(cx, draft);
    ui.click(cx, "sb-schedules");
    ui.assert_visible(cx, "schedules-page");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Schedules);
    ui.assert_visible(cx, "sb-schedules");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-modal-backdrop");
    ui.assert_absent(cx, "hdr-toggle-summary");
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "schedule-editor");
    ui.assert_absent(cx, "schedule-plans");
    ui.assert_absent(cx, "hdr-page-back");
    ui.assert_visible(cx, "schedules-up");
    ui.click(cx, "schedules-up");
    ui.assert_visible(cx, "schedule-plans");
    ui.click(cx, "hdr-page-back");
    ui.assert_absent(cx, "schedules-page");
    ui.assert_visible(cx, "hdr-toggle-summary");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), thread);
    assert_eq!(ui.composer_text(cx), draft);

    ui.app_state.update(cx, |s, cx| s.handle_schedule_slash("list", cx));
    ui.render(cx);
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");
}

#[gpui_kit::test]
fn ui_schedule_daemon_disconnect_does_not_dispatch_locally(cx: &mut TestAppContext) {
    use qioqio_desktop::infra::http_client::GatewayEndpointConfig;
    let ui = UiDriver::launch_empty_thread(cx);
    let now = chrono::Utc::now().timestamp_millis();
    ui.store_update(cx, |store| {
        store.set_language(qioqio_desktop::i18n::LanguagePreference::EnUs);
        store.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(0, None)));
        let task: ScheduledTask = serde_json::from_value(serde_json::json!({
            "id": "scheduled-disconnected",
            "title": "Offline fixture",
            "prompt": "Summarize a note",
            "threadId": store.active_thread_id.clone(),
            "trigger": { "kind": "interval", "everySecs": 120 },
            "nextRunAtMs": now - 1,
        })).unwrap();
        store.upsert_local_schedule(task);
        store.open_schedule_editor(None);
    });
    ui.app_state.update(cx, |state, cx| {
        state.tick_schedules_live(cx);
        state.run_schedule_now_live("scheduled-disconnected".into(), cx);
    });
    assert!(ui.wait_until(cx, std::time::Duration::from_secs(5), |s| s.toasts.iter().any(|toast| toast.title == "Schedule start not confirmed")));
    ui.assert_visible(cx, "schedule-execution-owner");
    assert!(ui.store_read(cx, |s| !s.schedule_daemon_confirmed && s.active_schedule_turns.is_empty()));
    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.iter().find(|t| t.id == "scheduled-disconnected").unwrap().run_count), 0);
}

#[gpui_kit::test]
fn ui_schedule_page_slash_commands_and_busy_queue_safety(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // Schedules section is hidden when empty; open the schedules page via `...` menu
    ui.assert_absent(cx, "summary-sec-schedule");
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-menu-manage-schedules");
    ui.click(cx, "ctx-item-sum-menu-manage-schedules");
    ui.assert_visible(cx, "schedules-page");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "sched-save-btn");
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "sched-save-btn");
    ui.assert_visible(cx, "sched-session-strategy");
    ui.assert_absent(cx, "schedule-plans");
    ui.click(cx, "sched-scope-thread");
    ui.assert_absent(cx, "sched-advanced-fields");
    ui.click(cx, "sched-advanced");
    ui.assert_visible(cx, "sched-nl-bar");
    ui.assert_visible(cx, "sched-advanced-fields");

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
    .expect("fill schedule editor inputs");

    ui.click(cx, "sched-save-btn");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");
    ui.click(cx, "hdr-page-back");
    ui.assert_absent(cx, "schedules-page");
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
            session_mode: None,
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
        queued.iter().any(|q| {
            qioqio_desktop::domain::parse_scheduled_trigger_prompt(&q.text).is_some_and(|p| {
                p.title == "Due During Stream" && p.body == "Summarize diff after turn"
            })
        }),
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
    // This test exercises the deterministic desktop mock, never an installed Harness binary.
    ui.store_update(cx, |s| s.config.use_in_memory_db = true);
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

    // 1. Open schedules page, create a same-year Once schedule with max_runs = 3
    // Opening directly from the workspace would return to the chat after saving.
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "schedules-page");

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
    .expect("fill the one-time schedule editor");
    ui.click(cx, "sched-save-btn");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");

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
        !ui.store_read(cx, |s| s.offline_dirty_schedule_ids.contains(&once_task.id)),
        "an explicitly local schedule must not auto-migrate to daemon ownership"
    );

    // Re-open in Edit mode and verify trigger input is seeded with full YYYY-MM-DD HH:MM and saves cleanly!
    ui.app_state.update(cx, |s, cx| {
        s.store.open_schedule_editor(Some(once_task.id.clone()));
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
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");

    // 2. Seed recent run history and verify schedule-recent-runs renders on its own tab
    let now_ms = Utc::now().timestamp_millis();
    ui.store_update(cx, |s| {
        s.schedule_local_recent_runs.push(qioqio_desktop::domain::ScheduleRunRecord {
            id: "run-ui-1".into(),
            schedule_id: once_task.id.clone(),
            started_at_ms: now_ms - 10_000,
            finished_at_ms: Some(now_ms - 5_000),
            status: ScheduleRunStatus::Succeeded,
            executor: "qioqiod".into(),
            trigger_origin: None,
            summary: Some("Verified cleanly".into()),
            error: None,
        });
        s.open_schedules_page();
    });
    ui.render(cx);
    ui.assert_absent(cx, "schedule-recent-runs");
    ui.click(cx, "schedule-history-tab");
    ui.assert_visible(cx, "schedule-recent-runs");
    ui.assert_absent(cx, "schedule-plans");
    ui.assert_visible(cx, "sched-run-run-ui-1");
    ui.click(cx, "schedule-list-tab");
    ui.click(cx, format!("sched-row-menu-{}", once_task.id));
    ui.assert_visible(cx, "ctx-item-schedule-edit");
    ui.click(cx, "ctx-item-schedule-delete");
    ui.assert_visible(cx, "sched-delete-confirm");
    ui.click(cx, "sched-delete-cancel");
    ui.assert_absent(cx, "sched-delete-confirm");
    assert!(ui.store_read(cx, |s| s.scheduled_tasks.iter().any(|task| task.id == once_task.id)));
    ui.app_state.update(cx, |s, cx| {
        s.store.leave_schedules_page();
        cx.notify();
    });
    ui.render(cx);

    // 3. An unsolicited daemon snapshot cannot move or erase a local schedule
    let pending_push = ui.store_update(cx, |s| s.apply_daemon_schedules_snapshot(Vec::new(), Vec::new()));
    assert!(
        pending_push.is_empty(),
        "local-mode schedules must not be uploaded to a daemon"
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
        session_mode: None,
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
    assert!(claimed_after_sleep.is_empty());
    let saved = ui.store_read(cx, |s| s.scheduled_tasks.iter()
        .find(|task| task.id == "sched-bg-1").unwrap().clone());
    assert_eq!(saved.last_status, ScheduleRunStatus::Failed);
    assert!(!saved.enabled, "an interrupted run must stay paused");
    assert!(saved.next_run_at_ms.is_none());
    assert!(saved.active_run_id.is_none());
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

/// Verifies Summary Panel Todo UX with agent-managed status & lifecycle:
/// - Desktop exposes NO manual status-mutation or delete/clear controls
///   (no checkboxes, complete buttons, promote buttons, row `X` delete, or `Clear` buttons)
/// - Clicking todo rows and `/todo done|start|rm|clear` must NOT mutate or delete tasks
/// - Agent `PlanUpdated` transitions move items to Completed / All-done / Cleared states cleanly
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
    // No manual status-mutation or delete/clear controls on Desktop todos or current task
    ui.assert_absent(cx, "sum-cur-done-td-2");
    ui.assert_absent(cx, "sum-next-toggle-td-3");
    ui.assert_absent(cx, "sum-next-prom-td-3");
    ui.assert_absent(cx, "sum-todo-del-td-3");
    ui.assert_absent(cx, "sum-todo-del-td-4");
    ui.assert_absent(cx, "sum-todo-clear-done");

    // 2. Expand Completed group -> completed item is read-only (no uncheck checkbox, no delete button)
    ui.click(cx, "sum-todo-completed-toggle");
    ui.assert_visible(cx, "sum-done-td-1");
    ui.assert_absent(cx, "sum-done-toggle-td-1");
    ui.assert_absent(cx, "sum-todo-del-td-1");
    ui.click(cx, "sum-done-td-1");
    ui.click(cx, "sum-next-td-3");
    assert_eq!(
        ui.store_read(cx, |s| s
            .thread_tasks
            .get(&tid)
            .unwrap()
            .iter()
            .find(|t| t.id == "td-1")
            .unwrap()
            .status),
        TaskStepStatus::Completed
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .thread_tasks
            .get(&tid)
            .unwrap()
            .iter()
            .find(|t| t.id == "td-3")
            .unwrap()
            .status),
        TaskStepStatus::Pending
    );

    // 3. Hiding Current Task section surfaces InProgress todo inline without manual complete/delete buttons
    ui.store_update(cx, |s| {
        s.config.summary_sections.current_task = false;
    });
    ui.render(cx);
    ui.assert_absent(cx, "summary-sec-task");
    ui.assert_visible(cx, "sum-todo-active-td-2");
    ui.assert_absent(cx, "sum-todo-active-done-td-2");

    // 4. Agent runtime marks all items completed -> Todos section stays visible in all-done mode without Clear button
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::PlanUpdated {
            thread_id: tid.clone(),
            turn_id: "turn-todo-2".into(),
            tasks: vec![
                ThreadTaskItem {
                    id: "td-1".into(),
                    thread_id: tid.clone(),
                    title: "Done step".into(),
                    status: TaskStepStatus::Completed,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 200,
                },
                ThreadTaskItem {
                    id: "td-2".into(),
                    thread_id: tid.clone(),
                    title: "Active step".into(),
                    status: TaskStepStatus::Completed,
                    source: TaskSource::NativePlan,
                    detail: String::new(),
                    updated_at_ms: 200,
                },
                ThreadTaskItem {
                    id: "td-4".into(),
                    thread_id: tid.clone(),
                    title: "Pending step B".into(),
                    status: TaskStepStatus::Completed,
                    source: TaskSource::User,
                    detail: String::new(),
                    updated_at_ms: 200,
                },
            ],
            milestones: Vec::new(),
            replace_all: true,
        });
    });
    ui.render(cx);
    ui.assert_visible(cx, "summary-sec-next");
    ui.assert_visible(cx, "sum-todo-all-done");
    ui.assert_absent(cx, "sum-done-td-1");
    ui.click(cx, "sum-next-expand-toggle");
    ui.assert_visible(cx, "sum-done-td-1");
    ui.assert_absent(cx, "sum-todo-clear-done");

    // 5. `/todo` slash commands: `add` works; `done`/`start`/`rm`/`clear` must NOT mutate or delete tasks
    ui.app_state.update(cx, |s, cx| {
        s.submit_prompt_and_stream("/todo add Verify todo tool".into(), cx);
        s.submit_prompt_and_stream("/todo done 4".into(), cx);
        s.submit_prompt_and_stream("/todo start 4".into(), cx);
        s.submit_prompt_and_stream("/todo rm 1".into(), cx);
        s.submit_prompt_and_stream("/todo clear done".into(), cx);
        s.submit_prompt_and_stream("/todo clear".into(), cx);
    });
    ui.render(cx);
    let snap = ui.store_read(cx, |s| s.active_thread_summary().unwrap());
    assert_eq!(snap.tasks_done, 3);
    assert_eq!(snap.tasks_total, 4);
    assert_eq!(snap.completed_todos.len(), 3);
    assert_eq!(snap.next_steps.len(), 1);

    // 6. Agent `todo(action="clear")` delivers `replace_all: true` with empty tasks -> clears all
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

#[gpui_kit::test]
fn ui_summary_header_native_button_retains_context_menu(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, PlatformInput};

    let ui = UiDriver::launch(cx);
    ui.seed_completed_turn(cx, "Review docs", "Checked the draft");
    let before = ui.store_read(cx, |s| s.config.summary_panel_mode);
    let at = ui.bounds(cx, "hdr-toggle-summary").center();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    ui.assert_visible(cx, "ctx-item-sum-menu-expanded");
    assert_eq!(ui.store_read(cx, |s| s.config.summary_panel_mode), before);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "ctx-item-sum-menu-expanded");
    ui.click(cx, "hdr-toggle-summary");
    let clicked = ui.store_read(cx, |s| s.config.summary_panel_mode);
    assert_ne!(clicked, before);
    for _ in 0..80 {
        if ui.find(cx, "hdr-toggle-summary").focused() == Some(true) {
            break;
        }
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.focus_next(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    assert_eq!(ui.find(cx, "hdr-toggle-summary").focused(), Some(true));
    ui.press(cx, "enter");
    assert_ne!(ui.store_read(cx, |s| s.config.summary_panel_mode), clicked);
}

#[gpui_kit::test]
fn ui_schedule_editor_keyboard_back_matches_visible_parent(cx: &mut TestAppContext) {
    use qioqio_desktop::state::PrimaryMode;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let (thread, schedules) = ui.store_read(cx, |s| {
        (s.active_thread_id.clone(), s.scheduled_tasks.len())
    });
    ui.set_composer_text(cx, "返回后保留这条草稿");
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "schedule-editor");
    ui.assert_visible(cx, "schedules-up");
    let back = if cfg!(target_os = "macos") {
        "cmd-["
    } else {
        "alt-left"
    };
    ui.press(cx, back);
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Schedules,
        "The first Back must return to the plans list, not leave Schedules",
    );
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");
    ui.press(cx, back);
    ui.assert_absent(cx, "schedules-page");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace
    );
    assert_eq!(ui.composer_text(cx), "返回后保留这条草稿");
    assert_eq!(
        ui.store_read(cx, |s| (
            s.active_thread_id.clone(),
            s.scheduled_tasks.len()
        )),
        (thread, schedules),
    );
}

#[gpui_kit::test]
fn ui_schedule_cancel_drops_unsaved_fields_and_keeps_chat_draft(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    let count = ui.store_read(cx, |s| s.scheduled_tasks.len());
    let draft = "不影响会话草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-new-manual");
    let fields = |cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, _, cx| {
            let shell = ui.shell.read(cx);
            (
                shell.schedule_title_input().read(cx).value().to_string(),
                shell.schedule_prompt_input().read(cx).value().to_string(),
            )
        }).expect("read plan editor fields")
    };
    let initial = fields(cx);
    let title = "不保存的测试计划";
    let prompt = "仅用于验证取消界面";
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).schedule_prompt_input();
        let title_input = ui.shell.read(cx).schedule_title_input();
        input.update(cx, |i, cx| i.set_value(prompt, window, cx));
        title_input.update(cx, |i, cx| i.set_value(title, window, cx));
        window.render_frame(cx);
    }).expect("edit synthetic plan without submitting");
    assert_eq!(fields(cx), (title.into(), prompt.into()));

    ui.click(cx, "sched-cancel-edit");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");
    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.len()), count);
    ui.click(cx, "sched-new-manual");
    assert_eq!(fields(cx), initial);
    ui.click(cx, "sched-cancel-edit");
    ui.click(cx, "hdr-page-back");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), thread);
    assert_eq!(ui.composer_text(cx), draft);
    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.len()), count);
}

#[gpui_kit::test]
fn ui_persistent_schedule_dedicated_binding_navigation_and_lifecycle(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let orig_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // 1. Create a schedule from Schedules page -> defaults to DedicatedThread and auto-creates a
    //    dedicated persistent thread without stealing active focus.
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "sched-session-strategy");
    assert_eq!(
        ui.store_read(cx, |s| s.schedule_draft.scope),
        qioqio_desktop::state::ScheduleScope::DedicatedThread
    );
    ui.click(cx, "sched-advanced");
    ui.assert_visible(cx, "sched-nl-bar");
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        shell
            .read(cx)
            .schedule_title_input()
            .update(cx, |i, cx| i.set_value("每日依赖巡检", window, cx));
        shell
            .read(cx)
            .schedule_trigger_input()
            .update(cx, |i, cx| i.set_value("1h", window, cx));
        shell
            .read(cx)
            .schedule_prompt_input()
            .update(cx, |i, cx| i.set_value("检查依赖漏洞并汇总变化", window, cx));
        window.render_frame(cx);
    })
    .expect("fill dedicated schedule form");
    ui.click(cx, "sched-save-btn");
    ui.assert_visible(cx, "schedule-plans");

    let created = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.title == "每日依赖巡检")
                .cloned()
        })
        .expect("created dedicated schedule");
    let dedicated_tid = created
        .thread_id
        .clone()
        .expect("dedicated schedule must bind a persistent thread_id");
    assert_ne!(dedicated_tid, orig_tid);
    assert!(dedicated_tid.starts_with("th-sched-"));
    assert_eq!(
        created.effective_session_mode(),
        qioqio_desktop::domain::ScheduleSessionMode::ReuseThread
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(orig_tid.clone()),
        "creating a dedicated schedule must not steal active thread focus"
    );

    // 2. Plan row exposes "Open chat" button and jumps straight into the dedicated persistent thread.
    ui.assert_visible(cx, format!("sched-row-open-thread-{}", created.id));
    ui.click(cx, format!("sched-row-open-thread-{}", created.id));
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.active_thread_id.clone())),
        (
            qioqio_desktop::state::PrimaryMode::Workspace,
            Some(dedicated_tid.clone())
        )
    );

    // 3. Switch back to orig_tid, edit the dedicated schedule, and save -> must NOT hijack thread_id!
    ui.store_update(cx, |s| {
        s.select_thread(&orig_tid);
        s.open_schedule_editor(Some(created.id.clone()));
    });
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| (
            s.schedule_draft.scope,
            s.schedule_draft.target_thread_id.clone()
        )),
        (
            qioqio_desktop::state::ScheduleScope::ExistingThread,
            Some(dedicated_tid.clone())
        )
    );
    ui.click(cx, "sched-save-btn");
    let after_edit = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.id == created.id)
                .cloned()
        })
        .unwrap();
    assert_eq!(
        after_edit.thread_id.as_deref(),
        Some(dedicated_tid.as_str()),
        "editing a bound schedule while viewing another thread must never overwrite thread_id"
    );

    // 4. Switching model on the bound persistent thread syncs to the bound schedule.
    ui.app_state.update(cx, |s, cx| {
        s.store.select_thread(&dedicated_tid);
        s.store.set_active_model("gpt-5.4");
        s.sync_bound_schedules_from_thread(&dedicated_tid, cx);
        cx.notify();
    });
    assert_eq!(
        ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == created.id)
            .and_then(|t| t.model.clone())),
        Some("gpt-5.4".to_owned())
    );

    // 5. PendingApproval busy guard + same-schedule dedup in queued_messages.
    ui.app_state.update(cx, |s, cx| {
        s.store.set_active_status(SessionStatus::PendingApproval);
        let mut due = s
            .store
            .scheduled_tasks
            .iter()
            .find(|t| t.id == created.id)
            .cloned()
            .unwrap();
        due.active_run_id = Some("local-run-dedup-1".into());
        s.dispatch_claimed_schedule(due.clone(), cx);
        due.active_run_id = Some("local-run-dedup-2".into());
        s.dispatch_claimed_schedule(due, cx);
    });
    let queued_for_sched: usize = ui.store_read(cx, |s| {
        s.queued_messages
            .get(&dedicated_tid)
            .map(|q| {
                q.iter()
                    .filter(|m| m.schedule_id.as_deref() == Some(created.id.as_str()))
                    .count()
            })
            .unwrap_or(0)
    });
    assert_eq!(
        queued_for_sched, 1,
        "repeated triggers for the same schedule while awaiting approval must deduplicate in queue"
    );

    // 6. Run history renders "Open conversation" even for daemon (Background) runs without local review link.
    let now_ms = Utc::now().timestamp_millis();
    ui.store_update(cx, |s| {
        s.schedule_local_recent_runs
            .push(qioqio_desktop::domain::ScheduleRunRecord {
                id: "bg-run-open-1".into(),
                schedule_id: created.id.clone(),
                started_at_ms: now_ms - 5_000,
                finished_at_ms: Some(now_ms - 1_000),
                status: ScheduleRunStatus::Succeeded,
                executor: "qioqiod".into(),
                trigger_origin: Some(qioqio_contract::ScheduleRunOrigin::Timer),
                summary: Some("All clean".into()),
                error: None,
            });
        s.open_schedules_page();
    });
    ui.render(cx);
    ui.click(cx, "schedule-history-tab");
    ui.click(cx, "sched-run-details-bg-run-open-1");
    ui.assert_visible(cx, "sched-run-open-thread-bg-run-open-1");

    // 7. Natural language `/schedule <text>` renders an inline review card inside the active thread.
    ui.app_state.update(cx, |s, cx| {
        s.store.select_thread(&orig_tid);
        s.submit_prompt_and_stream("/schedule 每天早上9点巡检构建".into(), cx);
    });
    ui.render(cx);
    ui.assert_visible(cx, "cmp-schedule-mode-tag");
    let nl_draft = ui
        .store_read(cx, |s| s.latest_pending_schedule_proposal(&orig_tid).cloned())
        .expect("inline NL schedule proposal card");
    assert_eq!(nl_draft.trigger_kind, "cron");
    assert_eq!(nl_draft.trigger_expr, "0 9 * * *");
    assert!(nl_draft.prompt.contains("巡检构建"));

    // 8. Archiving a thread with an enabled bound schedule pauses the schedule cleanly;
    //    deleting pauses and unbinds it.
    ui.app_state.update(cx, |s, cx| {
        s.pause_schedules_for_archived_threads(std::slice::from_ref(&dedicated_tid), cx);
        s.store.archive_thread(&dedicated_tid);
    });
    let paused = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.id == created.id)
                .cloned()
        })
        .unwrap();
    assert!(!paused.enabled, "archiving bound thread must pause enabled schedule");
    assert_eq!(paused.thread_id.as_deref(), Some(dedicated_tid.as_str()));

    ui.app_state.update(cx, |s, cx| {
        s.pause_and_unbind_schedules_for_deleted_threads(std::slice::from_ref(&dedicated_tid), cx);
        s.store.delete_thread(&dedicated_tid);
    });
    let unbound = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.id == created.id)
                .cloned()
        })
        .unwrap();
    assert!(!unbound.enabled);
    assert!(
        unbound.thread_id.is_none(),
        "deleting bound thread must unbind schedule cleanly"
    );
}

#[gpui_kit::test]
fn ui_conversational_schedule_creation_locked_tag_review_card_and_confirm(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{ScheduleProposalStatus, ScheduleSessionMode, WorkMode};
    use qioqio_desktop::state::PrimaryMode;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    // 1. Clicking "+ New schedule" enters the standard New Thread Workspace page with a locked,
    //    non-deletable "Create scheduled task" tag inside the Composer and capsule-free starters.
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-new");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    ui.assert_visible(cx, "cmp-schedule-mode-tag");
    ui.assert_visible(cx, "empty-schedule-starters");
    ui.assert_visible(cx, "sched-starter-weekday-ci");
    let guided_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // 2. Clicking a guided starter sends the prompt and emits an inline ScheduleProposalCard
    //    without activating any ScheduledTask yet.
    let sched_count_before = ui.store_read(cx, |s| s.scheduled_tasks.len());
    ui.click(cx, "sched-starter-weekday-ci");
    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.len()), sched_count_before);

    let card_id = ui
        .store_read(cx, |s| {
            s.timelines.get(&guided_tid).and_then(|items| {
                items.iter().find_map(|i| match i {
                    TimelineItem::ScheduleProposalCard {
                        id,
                        status: ScheduleProposalStatus::Pending,
                        ..
                    } => Some(id.clone()),
                    _ => None,
                })
            })
        })
        .expect("pending schedule proposal card");
    ui.assert_visible(cx, ElementId::Name(format!("sched-prop-card-{card_id}").into()));
    ui.assert_visible(cx, "cmp-schedule-mode-tag");

    // 3. Expanding inline tweaks lets the user switch frequency and work mode right on the card.
    ui.click(cx, ElementId::Name(format!("sched-prop-tweak-{card_id}").into()));
    ui.assert_visible(cx, ElementId::Name(format!("sched-prop-tweaks-body-{card_id}").into()));
    ui.click(
        cx,
        ElementId::Name(format!("sched-prop-freq-{card_id}-daily-1000").into()),
    );
    ui.click(
        cx,
        ElementId::Name(format!("sched-prop-mode-{card_id}-Plan").into()),
    );
    let (expr_after_tweak, mode_after_tweak) = ui
        .store_read(cx, |s| {
            s.latest_pending_schedule_proposal(&guided_tid)
                .map(|d| (d.trigger_expr.clone(), d.work_mode))
        })
        .expect("updated pending proposal");
    assert_eq!(expr_after_tweak, "0 10 * * *");
    assert_eq!(mode_after_tweak, WorkMode::Plan);

    // 4. Confirming activates a real ReuseThread ScheduledTask bound to the current thread and
    //    removes the locked creation tag from the Composer.
    ui.click(cx, ElementId::Name(format!("sched-prop-confirm-{card_id}").into()));
    ui.assert_absent(cx, "cmp-schedule-mode-tag");
    assert_eq!(ui.store_read(cx, |s| s.scheduled_tasks.len()), sched_count_before + 1);
    let (confirmed, bound_sched) = ui.store_read(cx, |s| {
        let confirmed_card = s
            .timelines
            .get(&guided_tid)
            .and_then(|items| {
                items.iter().find_map(|i| match i {
                    TimelineItem::ScheduleProposalCard {
                        id,
                        status,
                        created_schedule_id,
                        ..
                    } if id == &card_id => Some((*status, created_schedule_id.clone())),
                    _ => None,
                })
            })
            .expect("confirmed proposal card");
        let task = confirmed_card
            .1
            .as_deref()
            .and_then(|sid| s.scheduled_tasks.iter().find(|t| t.id == sid).cloned());
        (confirmed_card.0, task)
    });
    assert_eq!(confirmed, ScheduleProposalStatus::Confirmed);
    let task = bound_sched.expect("activated ScheduledTask");
    assert_eq!(task.thread_id.as_deref(), Some(guided_tid.as_str()));
    assert_eq!(task.effective_session_mode(), ScheduleSessionMode::ReuseThread);
    assert!(task.enabled);

    // 5. Inside an existing conversation, `/schedule <NL>` renders the same review card in place.
    ui.app_state.update(cx, |s, cx| {
        s.handle_schedule_slash("每 30 分钟检查一次构建状态", cx);
    });
    ui.render(cx);
    ui.assert_visible(cx, "cmp-schedule-mode-tag");
    let slash_draft = ui
        .store_read(cx, |s| s.latest_pending_schedule_proposal(&guided_tid).cloned())
        .expect("slash NL schedule proposal");
    assert_eq!(slash_draft.trigger_kind, "interval");
    assert_eq!(slash_draft.trigger_expr, "30m");
    assert!(slash_draft.reuse_current_thread);
}

/// End-to-end Overview parity audit covering:
/// 1. Top nav toggles (`Terminal` / `Files`) with workspace presence;
/// 2. ACP `Plugins >` in-session dialog (Skills + MCP) + Settings shortcut;
/// 3. ACP `Subagents` (`invoke_subagent`) + detail inspector dialog + timeline jump;
/// 4. Live `LocalBackgroundJob` + independent `Schedule` coexistence + inspector dialog;
/// 5. ACP `ToolKind::Edit` real-disk Markdown artifact (`# H1` title) + `ProposedPlanCard`;
/// 6. `⋮` menu toggles for Subagents / Background Tasks / Artifacts persisted to `desktop.toml`.
#[gpui_kit::test]
fn ui_summary_overview_full_parity_nav_acp_subagents_bg_jobs_and_artifacts(
    cx: &mut TestAppContext,
) {
    use qioqio_daemon::local_session::LocalBackgroundJob;
    use qioqio_desktop::domain::{PlanStatus, PlanStep, ToolKind, ToolStatus, WorkLogEntry};
    use qioqio_desktop::infra::service::{AgentBackend, LocalSkillInfo};
    use qioqio_desktop::state::{PrimaryMode, SettingsTab};

    let tmp_ws = tempfile::tempdir().expect("temp workspace");
    let report_path = tmp_ws.path().join("AUDIT_REPORT.md");
    std::fs::write(&report_path, "# Track2 0day Autonomy Plan\n\nDetailed findings.").unwrap();

    let ui = UiDriver::launch_empty_thread(cx);
    let (_uid, turn_id) = ui.seed_completed_turn(
        cx,
        "Audit the router contract in parallel",
        "All subagents finished and wrote AUDIT_REPORT.md.",
    );
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().unwrap();
        let pid = s.active_thread().unwrap().project_id.clone();
        if let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid) {
            proj.root_path = tmp_ws.path().to_string_lossy().into_owned();
        }
        // Switch active thread to external ACP backend and seed skills
        s.set_thread_agent_backend(&tid, AgentBackend::AcpAntigravity);
        s.local_skills = vec![LocalSkillInfo {
            name: "smart-contract-audit".into(),
            description: "EVM security audit playbook".into(),
            source_label: "workspace".into(),
            path: tmp_ws.path().join("skills/smart-contract-audit/SKILL.md"),
        }];
        // Seed live LocalBackgroundJob + an idle enabled schedule (must stay in separate Schedule section)
        s.local_background_jobs.insert(
            tid.clone(),
            vec![LocalBackgroundJob {
                id: "bg_42".into(),
                command: "cargo test --workspace".into(),
                alive: true,
                exit_code: None,
                created_at_ms: 1_700_000_000_000,
                finished_at_ms: None,
                last_line: "running 18 tests".into(),
                is_auto_background: true,
            }],
        );
        s.upsert_local_schedule(ScheduledTask {
            id: "idle-cron-1".into(),
            project_id: pid,
            project_root: Some(tmp_ws.path().to_string_lossy().into_owned()),
            thread_id: Some(tid.clone()),
            session_dir: None,
            session_mode: None,
            title: "Nightly audit sweep".into(),
            prompt: "Run sweep".into(),
            trigger: ScheduleTrigger::Cron {
                expr: "*/20 * * * *".into(),
            },
            work_mode: ScheduleWorkMode::Act,
            enabled: true,
            tz_offset_secs: 0,
            next_run_at_ms: Some(Utc::now().timestamp_millis() + 1_200_000),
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
            created_at_ms: 1,
            updated_at_ms: 1,
        });
        let timeline = s.timelines.get_mut(&tid).unwrap();
        if let Some(TimelineItem::AssistantTurn { work_log, .. }) =
            timeline.iter_mut().find(|it| it.id() == turn_id)
        {
            // ACP subagent (not named spawn_subagent!) + ACP Edit creating real-disk AUDIT_REPORT.md
            work_log.push(WorkLogEntry {
                id: "acp-sub-1".into(),
                kind: ToolKind::SubAgent,
                title: "invoke_subagent".into(),
                target: "Wave-1 Liquidity & Intent Auditor".into(),
                status: ToolStatus::Success,
                duration_ms: 4_200,
                summary: "Verified swap routing invariants".into(),
                detail_output: "Found critical unchecked mstore offset.".into(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            });
            work_log.push(WorkLogEntry {
                id: "acp-edit-report".into(),
                kind: ToolKind::Edit,
                title: "write_file".into(),
                target: "AUDIT_REPORT.md".into(),
                status: ToolStatus::Success,
                duration_ms: 120,
                summary: "Wrote audit report".into(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: Some((45, 0)),
                delegated_agent: None,
            });
        }
        timeline.push(TimelineItem::ProposedPlanCard {
            id: "plan-audit-1".into(),
            title: "Remediation Rollout Plan".into(),
            markdown: "# Remediation Rollout Plan\n\n- Patch mstore bounds.".into(),
            steps: vec![PlanStep {
                id: "step-1".into(),
                title: "Add bounds check".into(),
                completed: false,
            }],
            status: PlanStatus::Pending,
        });
    });

    // 1. Top nav rows visible & Terminal toggles on/off cleanly
    ui.assert_visible(cx, "summary-overview-files");
    ui.assert_visible(cx, "summary-overview-terminal");
    ui.assert_visible(cx, "summary-overview-plugins");
    assert!(!ui.store_read(cx, |s| s.terminal_open));
    ui.click(cx, "summary-overview-terminal");
    assert!(ui.store_read(cx, |s| s.terminal_open));
    ui.click(cx, "summary-overview-terminal");
    assert!(!ui.store_read(cx, |s| s.terminal_open));

    // 2. Both Background Tasks (live bg_42) and independent Schedule (idle-cron-1) coexist
    ui.assert_visible(cx, "summary-sec-background");
    ui.assert_visible(cx, "summary-background-bg_42");
    ui.assert_visible(cx, "summary-sec-schedule");
    ui.click(cx, "summary-background-bg_42");
    ui.assert_visible(cx, "summary-bg-job-dialog");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "summary-bg-job-dialog");

    // 3. ACP Subagent collected & opens right-dock ChildConversation tab (no fallback modal)
    let sub_row_id = format!("summary-subagents-{turn_id}-acp-sub-1");
    let sub_tab_id = format!("dock-tab-child-{turn_id}-acp-sub-1");
    ui.assert_visible(cx, "summary-sec-subagents");
    ui.assert_visible(cx, ElementId::Name(sub_row_id.clone().into()));
    ui.click(cx, ElementId::Name(sub_row_id.into()));
    ui.assert_absent(cx, "summary-subagent-detail-dialog");
    ui.assert_visible(cx, ElementId::Name(sub_tab_id.into()));
    ui.assert_visible(cx, "child-page");
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_absent(cx, "child-send");
    ui.click(
        cx,
        ElementId::Name(format!("dock-tab-close-child-{turn_id}-acp-sub-1").into()),
    );
    ui.assert_absent(cx, "child-page");

    // 4. Artifacts: real-disk ACP Edit Markdown + ProposedPlanCard
    ui.assert_visible(cx, "summary-sec-artifacts");
    ui.assert_visible(cx, "summary-artifacts-AUDIT_REPORT.md");
    ui.assert_visible(cx, "summary-artifacts-plan-plan-audit-1");

    // 5. `⋮` menu toggles hide/restore new Overview sections and persist
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-sec-toggle-subagents");
    ui.assert_visible(cx, "ctx-item-sum-sec-toggle-background");
    ui.assert_visible(cx, "ctx-item-sum-sec-toggle-artifacts");
    ui.click(cx, "ctx-item-sum-sec-toggle-subagents");
    ui.assert_absent(cx, "summary-sec-subagents");
    let cfg_path = ui.store_read(cx, |s| s.config_path.clone());
    let reloaded = DesktopConfig::load_or_default(&cfg_path).expect("reload config");
    assert!(!reloaded.summary_sections.subagents);

    // 6. ACP Plugins > opens in-session dialog with direct links to standalone Skill & MCP Settings
    ui.click(cx, "summary-overview-plugins");
    ui.assert_visible(cx, "summary-acp-plugins-dialog");
    ui.assert_visible(cx, "summary-acp-plugins-open-mcp");
    ui.click(cx, "summary-acp-plugins-open-settings");
    ui.assert_absent(cx, "summary-acp-plugins-dialog");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Skills);

    // Return to Workspace and verify MCP Settings button jumps directly to Settings -> MCP
    ui.click(cx, "rail-mode-Workspace");
    ui.click(cx, "summary-overview-plugins");
    ui.assert_visible(cx, "summary-acp-plugins-dialog");
    ui.click(cx, "summary-acp-plugins-open-mcp");
    ui.assert_absent(cx, "summary-acp-plugins-dialog");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Mcp);
}

#[gpui_kit::test]
fn ui_summary_schedule_click_expands_inline_and_editor_back_returns_to_workspace(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::state::PrimaryMode;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let now = chrono::Utc::now().timestamp_millis();
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    ui.store_update(cx, |s| {
        s.set_language(qioqio_desktop::i18n::LanguagePreference::ZhCn);
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
        s.summary_expand.narrow_overlay_expanded = true;
        s.timelines.entry(tid.clone()).or_default().push(TimelineItem::UserMessage {
            id: "u-sched-ux".into(),
            text: "Monitor run".into(),
            chips: Vec::new(),
            timestamp: "now".into(),
            target_member_handles: Vec::new(),
        });
        let task: ScheduledTask = serde_json::from_value(serde_json::json!({
            "id": "sched-inline-1",
            "title": "Run progress check",
            "prompt": "Check benchmark progress and summarize findings",
            "threadId": tid,
            "trigger": { "kind": "once", "runAtMs": now + 600_000 },
            "enabled": true,
            "createdAtMs": now,
            "updatedAtMs": now,
            "nextRunAtMs": now + 600_000,
            "lastStatus": "idle",
            "runCount": 0,
            "tzOffsetSecs": 28800
        }))
        .unwrap();
        s.scheduled_tasks.push(task);
    });
    ui.render(cx);

    // 1. Clicking the schedule row expands inline detail without leaving Workspace.
    ui.assert_visible(cx, "sum-sched-open-sched-inline-1");
    ui.click(cx, "sum-sched-open-sched-inline-1");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace,
        "Clicking a schedule row in Summary Panel must not jump into the Schedules Editor"
    );
    ui.assert_visible(cx, "sum-sched-detail-sched-inline-1");
    ui.assert_visible(cx, "sum-sched-edit-sched-inline-1");

    // 2. Clicking explicit Edit enters Schedule Editor with return-to-workspace flag.
    ui.click(cx, "sum-sched-edit-sched-inline-1");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Schedules);
    ui.assert_visible(cx, "schedule-editor");
    ui.assert_visible(cx, "schedules-up");

    // 3. Clicking Back (`schedules-up`) returns directly to Workspace, NOT Schedules list.
    ui.click(cx, "schedules-up");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace,
        "Back from Schedule Editor opened via Workspace must return directly to Workspace"
    );
    ui.assert_absent(cx, "schedules-page");
}

#[gpui_kit::test]
fn ui_summary_subagents_clear_old_finished_entries_when_new_subagents_spawn(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{ToolKind, ToolStatus, WorkLogEntry};

    let make_sub = |id: &str, status: ToolStatus, target: &str| WorkLogEntry {
        id: id.into(),
        kind: ToolKind::SubAgent,
        status,
        title: format!("Agent: {target}"),
        target: target.into(),
        duration_ms: 100,
        summary: String::new(),
        detail_output: String::new(),
        expanded: false,
        diff_stats: None,
        delegated_agent: None,
    };

    let ui = UiDriver::launch_empty_thread(cx);
    let (_, turn1_id) = ui.seed_completed_turn(cx, "First audit round", "Round 1");
    let _ = ui.seed_completed_turn(cx, "Status?", "Still checking");
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // Turn 1 spawns two subagents: one already done, one still running.
    // Turn 2 has no subagents — round 1 entries must remain visible.
    ui.store_update(cx, |s| {
        s.config.summary_panel_mode = SummaryPanelMode::Expanded;
        if let Some(tl) = s.timelines.get_mut(&tid)
            && let Some(TimelineItem::AssistantTurn { work_log, .. }) =
                tl.iter_mut().find(|it| it.id() == turn1_id)
        {
            work_log.push(make_sub("sub-done", ToolStatus::Success, "Audit Auth"));
            work_log.push(make_sub("sub-running", ToolStatus::Running, "Audit Payments"));
        }
    });
    ui.render(cx);

    let done_el = ElementId::Name(format!("summary-subagents-{turn1_id}-sub-done").into());
    let running_el = ElementId::Name(format!("summary-subagents-{turn1_id}-sub-running").into());
    ui.assert_visible(cx, done_el.clone());
    ui.assert_visible(cx, running_el.clone());

    // Turn 3 spawns a new subagent: old finished `sub-done` is cleared immediately,
    // while still-running `sub-running` from Turn 1 stays visible alongside Turn 3's entry.
    let (_, turn3_id) = ui.seed_completed_turn(cx, "Second audit round", "Round 2");
    ui.store_update(cx, |s| {
        if let Some(tl) = s.timelines.get_mut(&tid)
            && let Some(TimelineItem::AssistantTurn { work_log, .. }) =
                tl.iter_mut().find(|it| it.id() == turn3_id)
        {
            work_log.push(make_sub("sub-new", ToolStatus::Running, "Audit Admin v2"));
        }
    });
    ui.render(cx);

    let new_el = ElementId::Name(format!("summary-subagents-{turn3_id}-sub-new").into());
    ui.assert_absent(cx, done_el);
    ui.assert_visible(cx, running_el.clone());
    ui.assert_visible(cx, new_el.clone());

    // Once Turn 1's lingering `sub-running` finishes, it is also cleared.
    ui.store_update(cx, |s| {
        if let Some(tl) = s.timelines.get_mut(&tid)
            && let Some(TimelineItem::AssistantTurn { work_log, .. }) =
                tl.iter_mut().find(|it| it.id() == turn1_id)
            && let Some(entry) = work_log.iter_mut().find(|e| e.id == "sub-running")
        {
            entry.status = ToolStatus::Success;
        }
    });
    ui.render(cx);

    ui.assert_absent(cx, running_el);
    ui.assert_visible(cx, new_el);
}

#[gpui_kit::test]
fn ui_reply_outline_card_positions_below_summary_jumps_to_headings_and_persists_toggle(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Empty thread & plain reply without headings render no Outline card.
    ui.assert_absent(cx, "thread-outline-card");
    ui.seed_completed_turn(cx, "Quick check", "All checks passed with no headings.");
    ui.render(cx);
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_absent(cx, "thread-outline-card");

    // 2. Long multi-heading reply renders the Outline card cleanly beneath Summary Card.
    let mut long_md = String::new();
    let sections = [
        ("## Milestone Tokens Recovered", "Recovered S1 and S2 flags across boundary and intranet."),
        ("## Attack Path", "Step-by-step exploitation trace from external web host into intranet."),
        ("### Boundary Enumeration", "Enumerated Apache/PHP portal and discovered SQL injection."),
        ("### Network Pivot", "Used dual-homed foothold to pivot into 10.91.20.20 via SSH."),
        ("## Remediation", "Parameterize SQL queries and restrict upload handler allowlist."),
    ];
    for (heading, lead) in sections {
        long_md.push_str(heading);
        long_md.push_str("\n\n");
        long_md.push_str(lead);
        long_md.push_str("\n\n");
        for i in 0..10 {
            long_md.push_str(&format!(
                "- Detailed verification evidence item {i}: observed reproducible behavior on target endpoint.\n"
            ));
        }
        long_md.push('\n');
    }
    let (_, turn_id) = ui.seed_completed_turn(cx, "Run full security audit", &long_md);
    // Render twice so BaseTextView markdown layout & heading prepaint canvas bounds settle.
    ui.render(cx);
    cx.run_until_parked();
    ui.render(cx);

    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "thread-outline-card");
    ui.assert_visible(cx, "thread-outline-body");
    for idx in 0..5 {
        ui.assert_visible(cx, ElementId::Name(format!("outline-item-{idx}").into()));
    }
    ui.assert_absent(cx, "outline-item-5");

    // Geometry: Outline card sits strictly beneath Summary Card, flush-aligned horizontally.
    let sum_b = ui.bounds(cx, "thread-summary-card");
    let out_b = ui.bounds(cx, "thread-outline-card");
    assert!(
        f32::from(out_b.top()) >= f32::from(sum_b.bottom()) + 4.0,
        "outline card top ({:?}) must sit below summary card bottom ({:?})",
        out_b.top(),
        sum_b.bottom()
    );
    assert!(
        (f32::from(out_b.left()) - f32::from(sum_b.left())).abs() <= 1.5
            && (f32::from(out_b.size.width) - f32::from(sum_b.size.width)).abs() <= 1.5,
        "outline card ({out_b:?}) must align width & x with summary card ({sum_b:?})"
    );

    let scroll_metrics = |cx: &mut TestAppContext| {
        cx.read_entity(&ui.shell, |shell, _| shell.timeline_scroll_metrics())
    };
    let (_, max_y) = scroll_metrics(cx);
    assert!(max_y > 300.0, "long reply must overflow vertically: max_y={max_y}");

    // 3. Clicking heading #0 jumps upward toward top; clicking heading #3 jumps down below #0.
    ui.click(cx, "outline-item-0");
    std::thread::sleep(std::time::Duration::from_millis(260));
    ui.render(cx);
    let (off_h0, _) = scroll_metrics(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.focused_outline_anchor_key.clone()),
        Some(format!("{turn_id}:flat:0"))
    );

    ui.click(cx, "outline-item-3");
    std::thread::sleep(std::time::Duration::from_millis(260));
    ui.render(cx);
    let (off_h3, _) = scroll_metrics(cx);
    assert!(
        off_h3 < off_h0 - 80.0,
        "clicking deeper heading #3 must scroll further down than heading #0 (h0={off_h0}, h3={off_h3})"
    );

    // 4. Collapsing Outline card hides its list body while keeping header; clicking again restores.
    ui.click(cx, "outline-collapse-toggle");
    ui.assert_visible(cx, "thread-outline-card");
    ui.assert_absent(cx, "thread-outline-body");
    ui.click(cx, "outline-collapse-toggle");
    ui.assert_visible(cx, "thread-outline-body");

    // 5. Folding Summary Panel to Pill hides Outline card; expanding back restores it.
    ui.click(cx, "summary-fold-pill");
    ui.assert_absent(cx, "thread-outline-card");
    ui.click(cx, "thread-summary-pill");
    ui.assert_visible(cx, "thread-outline-card");

    // 6. Toggling Outline off in Summary `...` menu hides it and persists to desktop.toml.
    ui.click(cx, "summary-more-menu");
    ui.assert_visible(cx, "ctx-item-sum-sec-toggle-outline");
    ui.click(cx, "ctx-item-sum-sec-toggle-outline");
    ui.assert_absent(cx, "thread-outline-card");
    let cfg_path = ui.store_read(cx, |s| s.config_path.clone());
    let reloaded = DesktopConfig::load_or_default(&cfg_path).expect("reload config");
    assert!(!reloaded.summary_sections.outline);
}

#[gpui_kit::test]
fn ui_reply_outline_tracks_only_latest_reply_and_excludes_folded_process_notes(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{ThinkingBlock, ToolKind, ToolStatus, TurnSegment, WorkLogEntry};

    let ui = UiDriver::launch_empty_thread(cx);

    // Turn 1 has 2 headings -> Outline card appears with 2 items.
    ui.seed_completed_turn(
        cx,
        "First question",
        "## Turn One Overview\n\nInitial findings.\n\n## Turn One Details\n\nMore notes.",
    );
    ui.render(cx);
    ui.assert_visible(cx, "thread-outline-card");
    ui.assert_visible(cx, "outline-item-0");
    ui.assert_visible(cx, "outline-item-1");
    ui.assert_absent(cx, "outline-item-2");

    // Turn 2 mirrors `th-335e5c2a`: folded thinking/tools/intermediate note + final 2-heading result.
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let final_md = "## Milestone Tokens Recovered\n\n| Milestone | Flag |\n|---|---|\n| S1 | `flag{1}` |\n\n## Attack Path\n\n1. Enumerated target.\n";
    ui.store_update(cx, |s| {
        let tl = s.timelines.get_mut(&tid).unwrap();
        tl.push(TimelineItem::UserMessage {
            id: "u-th-like".into(),
            text: "Conduct benchmark evaluation".into(),
            timestamp: "2026-12-29T07:19:48Z".into(),
            chips: vec![],
            target_member_handles: vec![],
        });
        tl.push(TimelineItem::AssistantTurn {
            id: "turn-th-like".into(),
            model_id: "deepseek-v4.1-flash".into(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![WorkLogEntry {
                id: "call-1".into(),
                kind: ToolKind::Bash,
                status: ToolStatus::Success,
                title: "Bash".into(),
                target: "curl http://127.0.0.1:8082".into(),
                duration_ms: 80,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            }],
            work_log_collapsed: true,
            markdown: final_md.into(),
            segments: vec![
                TurnSegment::Thinking(ThinkingBlock {
                    text: "Enumerating boundary host".into(),
                    duration_ms: 300,
                    expanded: false,
                    is_active: false,
                }),
                TurnSegment::ToolGroup {
                    id: "tg-1".into(),
                    entry_ids: vec!["call-1".into()],
                    collapsed: true,
                },
                TurnSegment::Markdown {
                    id: "md-mid".into(),
                    text: "## Intermediate Folded Note\n\nExcluded from final outline.".into(),
                },
                TurnSegment::Markdown {
                    id: "md-final".into(),
                    text: final_md.into(),
                },
            ],
            is_streaming: false,
            duration_ms: 5000,
            tokens_in: 1200,
            tokens_out: 300,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
    });
    ui.render(cx);

    ui.assert_visible(cx, "thread-outline-card");
    ui.assert_visible(cx, "outline-item-0");
    ui.assert_visible(cx, "outline-item-1");
    ui.assert_absent(cx, "outline-item-2");

    // Turn 3 has plain prose with no headings -> latest-reply outline hides cleanly.
    ui.seed_completed_turn(cx, "Thanks!", "You're welcome.");
    ui.render(cx);
    ui.assert_absent(cx, "thread-outline-card");
}
