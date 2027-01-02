//! Schedule actions must remain reachable at large text sizes and never dispatch on cancel.
use super::UiDriver;
use gpui_kit::{AppContext as _, TestAppContext, px, size};
use qioqio_desktop::domain::{
    ScheduleRunRecord, ScheduleRunStatus, ScheduleSessionMode, ScheduleWorkMode, ScheduledTask,
};
use qioqio_desktop::state::PrimaryMode;

fn fixture(cx: &mut TestAppContext) -> UiDriver {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(920.), px(680.)));
    let _ = ui.wait_until(cx, std::time::Duration::from_secs(5), |s| {
        !s.runtime_consistency_checking
    });
    ui.store_update(cx, |s| {
        s.config.use_in_memory_db = true;
        s.http_client.configure_gateway(None);
        s.runtime_consistency = None;
        s.set_ui_font_size(20.);
        let mut task: ScheduledTask = serde_json::from_value(serde_json::json!({
            "id": "review",
            "title": "Weekly review of the workspace and open tasks",
            "prompt": "List the open tasks",
            "enabled": false,
            "trigger": { "kind": "interval", "everySecs": 600 }
        }))
        .unwrap();
        task.last_status = ScheduleRunStatus::Failed;
        task.last_error = Some("Project not found".into());
        s.upsert_local_schedule(task);
        s.open_schedules_page();
    });
    ui
}

#[gpui_kit::test]
fn schedule_confirmations_and_error_details(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    ui.click(cx, "sched-error-review");
    ui.assert_visible(cx, "sched-dialog-description");
    ui.click(cx, "sched-error-copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
        Some("Project not found")
    );
    ui.click(cx, "sched-error-close");
    ui.click(cx, "sched-row-run-review");
    ui.assert_visible(cx, "sched-run-confirm");
    let name = ui.bounds(cx, "sched-dialog-title");
    assert!(name.size.height >= px(20.));
    assert!(name.bottom() <= ui.bounds(cx, "sched-dialog-description").top());
    ui.click(cx, "sched-run-cancel");
    assert!(ui.store_read(cx, |s| s.active_schedule_turns.is_empty()));
    ui.click(cx, "sched-row-menu-review");
    ui.click(cx, "ctx-item-schedule-delete");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "sched-delete-confirm");
    ui.assert_visible(cx, "sched-row-review");
    ui.click(cx, "sched-row-menu-review");
    ui.click(cx, "ctx-item-schedule-delete");
    ui.click(cx, "sched-delete-confirm");
    ui.assert_absent(cx, "sched-row-review");
}

#[gpui_kit::test]
fn schedule_popover_toggle_and_editor_at_large_font(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let before = ui.store_read(cx, |s| s.config.schedule_failure_notices);
    ui.click(cx, "sched-notices-menu");
    ui.click(cx, "schedule-notice-failures");
    assert_ne!(
        before,
        ui.store_read(cx, |s| s.config.schedule_failure_notices)
    );
    ui.assert_visible(cx, "sched-notices-panel");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "sched-notices-panel");
    ui.click(cx, "sched-toggle-review");
    assert!(ui.store_read(cx, |s| {
        s.scheduled_tasks
            .iter()
            .any(|t| t.id == "review" && t.enabled)
    }));
    ui.click(cx, "sched-row-menu-review");
    ui.click(cx, "ctx-item-schedule-edit");
    ui.click(cx, "sched-kind-cron");
    ui.click(cx, "sched-advanced");
    ui.assert_visible(cx, "sched-preview");
    ui.assert_visible(cx, "sched-preview-2");
    cx.update_window(ui.handle.into(), |_, window, cx| {
        ui.shell
            .read(cx)
            .schedule_max_runs_input()
            .update(cx, |field, cx| field.set_value("1", window, cx));
    })
    .expect("set run limit");
    ui.render(cx);
    ui.assert_visible(cx, "sched-preview-0");
    ui.assert_absent(cx, "sched-preview-1");
    let save = ui.bounds(cx, "sched-save-btn");
    assert!(save.bottom() <= px(680.) && save.right() <= px(920.));
    ui.scroll(cx, "sched-fields-scroll", -900.);
    assert_eq!(ui.bounds(cx, "sched-save-btn"), save);
    ui.click(cx, "sched-cancel-edit");
    ui.assert_visible(cx, "sched-row-review");
}

#[gpui_kit::test]
fn schedule_stale_dialog_guard_and_busy_run_dispatch(cx: &mut TestAppContext) {
    let ui = fixture(cx);

    // 1. Stale Run confirmation must block dispatch if task changed while dialog was open.
    ui.click(cx, "sched-row-run-review");
    ui.assert_visible(cx, "sched-run-confirm");
    ui.store_update(cx, |s| {
        if let Some(mut task) = s.scheduled_tasks.iter().find(|t| t.id == "review").cloned() {
            task.updated_at_ms += 1_000;
            s.upsert_local_schedule(task);
        }
    });
    ui.render(cx);
    ui.click(cx, "sched-run-confirm");
    assert!(ui.store_read(cx, |s| s.active_schedule_turns.is_empty()));
    ui.click(cx, "sched-run-cancel");
    ui.assert_absent(cx, "sched-run-confirm");

    // 2. Stale Delete confirmation must block deletion if task changed while dialog was open.
    ui.click(cx, "sched-row-menu-review");
    ui.click(cx, "ctx-item-schedule-delete");
    ui.assert_visible(cx, "sched-delete-confirm");
    ui.store_update(cx, |s| {
        if let Some(mut task) = s.scheduled_tasks.iter().find(|t| t.id == "review").cloned() {
            task.updated_at_ms += 1_000;
            s.upsert_local_schedule(task);
        }
    });
    ui.render(cx);
    ui.click(cx, "sched-delete-confirm");
    assert!(ui.store_read(cx, |s| s.scheduled_tasks.iter().any(|t| t.id == "review")));
    ui.click(cx, "sched-delete-cancel");
    ui.assert_absent(cx, "sched-delete-confirm");

    // 3. Fresh Run confirmation dispatches and disables repeat Run clicks while busy.
    ui.click(cx, "sched-row-run-review");
    ui.assert_visible(cx, "sched-run-confirm");
    ui.click(cx, "sched-run-confirm");
    ui.assert_absent(cx, "sched-run-confirm");
    assert!(ui.store_read(cx, |s| !s.active_schedule_turns.is_empty()));
    assert_eq!(
        ui.store_read(cx, |s| s
            .scheduled_tasks
            .iter()
            .find(|t| t.id == "review")
            .map(|t| t.last_status)),
        Some(ScheduleRunStatus::Running)
    );
    ui.click(cx, "sched-row-run-review");
    ui.assert_absent(cx, "sched-run-confirm");
}

#[gpui_kit::test]
fn schedule_row_menu_toggle_open_thread_and_empty_state(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().expect("active thread"));
    ui.store_update(cx, |s| {
        if let Some(task) = s.scheduled_tasks.iter_mut().find(|t| t.id == "review") {
            task.thread_id = Some(tid.clone());
            task.session_mode = Some(ScheduleSessionMode::ReuseThread);
        }
        let mut isolated: ScheduledTask = serde_json::from_value(serde_json::json!({
            "id": "isolated",
            "title": "Fresh chat patrol",
            "prompt": "Check release notes",
            "enabled": true,
            "sessionMode": "new_thread_each_run",
            "trigger": { "kind": "interval", "everySecs": 900 }
        }))
        .unwrap();
        isolated.thread_id = Some(tid.clone());
        s.upsert_local_schedule(isolated);
        s.open_schedules_page();
    });
    ui.render(cx);

    ui.assert_visible(cx, "sched-row-open-thread-review");
    ui.assert_absent(cx, "sched-row-open-thread-isolated");

    // Toggle via context menu flips enabled state.
    ui.click(cx, "sched-row-menu-review");
    ui.assert_visible(cx, "ctx-item-schedule-open-thread");
    ui.click(cx, "ctx-item-schedule-toggle");
    assert!(ui.store_read(cx, |s| {
        s.scheduled_tasks
            .iter()
            .any(|t| t.id == "review" && t.enabled)
    }));

    // Open chat via context menu switches to Workspace and selects the bound thread.
    ui.click(cx, "sched-row-menu-review");
    ui.click(cx, "ctx-item-schedule-open-thread");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), Some(tid.clone()));

    // Open chat via direct row icon also navigates back to the bound thread.
    ui.click(cx, "sb-schedules");
    ui.click(cx, "sched-row-open-thread-review");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), Some(tid));

    // Empty state renders cleanly when all schedules are removed.
    ui.store_update(cx, |s| {
        s.scheduled_tasks.clear();
        s.open_schedules_page();
    });
    ui.render(cx);
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "sched-row-review");
}

#[gpui_kit::test]
fn schedule_editor_presets_invalid_preview_conversation_and_work_mode(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().expect("active thread"));

    // Clicking task title opens edit view; Back arrow returns to task list.
    ui.click(cx, "sched-title-review");
    ui.assert_visible(cx, "schedule-editor");
    assert_eq!(
        ui.store_read(cx, |s| s.schedule_draft.editing_id.clone()),
        Some("review".to_owned())
    );
    ui.click(cx, "schedules-up");
    ui.assert_visible(cx, "schedule-plans");
    ui.assert_absent(cx, "schedule-editor");

    // Create new task exercising presets, invalid preview, thread picker, Textarea, and work mode.
    ui.click(cx, "sched-new-manual");
    ui.assert_visible(cx, "schedule-editor");
    ui.click(cx, "sched-preset-1h");
    ui.assert_visible(cx, "sched-preview-0");
    ui.assert_visible(cx, "sched-preview-2");
    let preset_val = cx
        .update_window(ui.handle.into(), |_, _, cx| {
            ui.shell
                .read(cx)
                .schedule_trigger_input()
                .read(cx)
                .value()
                .to_string()
        })
        .unwrap();
    assert_eq!(preset_val, "1h");

    // Sub-minute interval triggers inline preview error (no upcoming run rows).
    cx.update_window(ui.handle.into(), |_, window, cx| {
        ui.shell
            .read(cx)
            .schedule_trigger_input()
            .update(cx, |field, cx| field.set_value("10s", window, cx));
    })
    .expect("set invalid interval");
    ui.render(cx);
    ui.assert_visible(cx, "sched-preview");
    ui.assert_absent(cx, "sched-preview-0");

    // Restore valid preset, choose Existing thread scope, fill multiline instructions & Plan mode.
    ui.click(cx, "sched-preset-30m");
    ui.assert_visible(cx, "sched-preview-0");
    ui.click(cx, "sched-scope-thread");
    ui.assert_visible(cx, "sched-target-thread-picker");
    ui.click(cx, "sched-target-thread-picker");
    ui.click(cx, format!("ctx-item-sched-target-{tid}"));
    ui.scroll(cx, "sched-fields-scroll", -600.);
    ui.click(cx, "sched-advanced");
    ui.scroll(cx, "sched-fields-scroll", -600.);
    ui.click(cx, "sched-mode-plan");

    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        shell
            .read(cx)
            .schedule_title_input()
            .update(cx, |i, cx| i.set_value("Multiline Patrol", window, cx));
        shell
            .read(cx)
            .schedule_prompt_input()
            .update(cx, |i, cx| i.set_value("Check status\nSummarize diffs", window, cx));
        shell
            .read(cx)
            .schedule_max_runs_input()
            .update(cx, |i, cx| i.set_value("2", window, cx));
    })
    .expect("populate schedule form");
    ui.render(cx);
    ui.click(cx, "sched-save-btn");
    ui.assert_visible(cx, "schedule-plans");

    let created = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.title == "Multiline Patrol")
                .cloned()
        })
        .expect("saved schedule");
    assert_eq!(created.prompt, "Check status\nSummarize diffs");
    assert_eq!(created.work_mode, ScheduleWorkMode::Plan);
    assert_eq!(created.max_runs, Some(2));
    assert_eq!(created.thread_id.as_deref(), Some(tid.as_str()));
    assert_eq!(
        created.effective_session_mode(),
        ScheduleSessionMode::ReuseThread
    );
}

#[gpui_kit::test]
fn schedule_notices_readme_toggle_and_history_copy_buttons(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let now = chrono::Utc::now().timestamp_millis();
    let project_id = ui.store_update(cx, |s| {
        let pid = s
            .active_project()
            .map(|p| p.id.clone())
            .expect("active project");
        if let Some(project) = s.projects.iter_mut().find(|p| p.id == pid) {
            project.root_path = "/tmp/qioqio-schedule-test-project".into();
        }
        s.schedule_local_recent_runs.push(ScheduleRunRecord {
            id: "run-fail".into(),
            schedule_id: "review".into(),
            started_at_ms: now - 30_000,
            finished_at_ms: Some(now - 25_000),
            status: ScheduleRunStatus::Failed,
            executor: "Desktop".into(),
            trigger_origin: None,
            summary: None,
            error: Some("Workspace path moved".into()),
        });
        s.schedule_local_recent_runs.push(ScheduleRunRecord {
            id: "run-ok".into(),
            schedule_id: "review".into(),
            started_at_ms: now - 15_000,
            finished_at_ms: Some(now - 10_000),
            status: ScheduleRunStatus::Succeeded,
            executor: "Desktop".into(),
            trigger_origin: None,
            summary: Some("All checks green".into()),
            error: None,
        });
        pid
    });
    ui.render(cx);

    // Toggle README change notices for the active local project.
    let had_readme = ui.store_read(cx, |s| s.config.readme_notice_projects.contains(&project_id));
    ui.click(cx, "sched-notices-menu");
    ui.assert_visible(cx, "schedule-notice-readme");
    ui.click(cx, "schedule-notice-readme");
    assert_ne!(
        had_readme,
        ui.store_read(cx, |s| s.config.readme_notice_projects.contains(&project_id))
    );
    ui.press(cx, "escape");

    // Verify history detail copy buttons copy error and summary text cleanly.
    ui.click(cx, "schedule-history-tab");
    ui.assert_visible(cx, "schedule-recent-runs");
    ui.click(cx, "sched-run-details-run-fail");
    ui.click(cx, "sched-copy-error-run-fail");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
        Some("Workspace path moved")
    );
    ui.click(cx, "sched-run-details-run-ok");
    ui.click(cx, "sched-copy-summary-run-ok");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
        Some("All checks green")
    );
}

#[gpui_kit::test]
fn paused_once_edit_ai_fill_cancel_and_guided_mode_dismiss(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let past_ms = chrono::Utc::now().timestamp_millis() - 3_600_000;
    let tid = ui.store_update(cx, |s| {
        s.scheduled_tasks.push(ScheduledTask {
            id: "paused-once".into(),
            project_id: s.active_project().map(|p| p.id.clone()).unwrap_or_default(),
            project_root: None,
            thread_id: s.active_thread_id.clone(),
            session_dir: None,
            session_mode: Some(ScheduleSessionMode::ReuseThread),
            title: "Completed One-Off".into(),
            prompt: "Run once".into(),
            trigger: qioqio_desktop::domain::ScheduleTrigger::Once { run_at_ms: past_ms },
            work_mode: ScheduleWorkMode::Act,
            enabled: false,
            tz_offset_secs: 0,
            next_run_at_ms: None,
            last_run_at_ms: Some(past_ms),
            active_run_id: None,
            last_status: ScheduleRunStatus::Succeeded,
            last_error: None,
            run_count: 1,
            max_runs: Some(1),
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: past_ms - 60_000,
            updated_at_ms: past_ms,
        });
        s.active_thread_id.clone().expect("active thread")
    });
    ui.render(cx);

    // 1. Open paused past Once schedule in editor, verify enabled switch is present and Save succeeds without failing past-time validation.
    ui.click(cx, "sched-title-paused-once");
    ui.assert_visible(cx, "schedule-editor");
    ui.assert_visible(cx, "sched-editor-enabled-switch");

    // 2. Simulate AI fill in-flight: clicking the same button cancels it immediately and re-enables Save.
    ui.scroll(cx, "sched-fields-scroll", -600.);
    ui.click(cx, "sched-advanced");
    ui.scroll(cx, "sched-fields-scroll", -600.);
    ui.store_update(cx, |s| {
        s.schedule_draft.nl_in_flight = true;
    });
    ui.render(cx);
    ui.click(cx, "sched-nl-parse-btn");
    assert!(!ui.store_read(cx, |s| s.schedule_draft.nl_in_flight));

    // Save the paused past Once schedule cleanly.
    ui.click(cx, "sched-save-btn");
    ui.assert_visible(cx, "schedule-plans");

    // 3. Enter conversational guided mode and verify clicking the `×` dismisses the tag cleanly.
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Workspace;
        s.schedule_guided_threads.insert(tid.clone());
    });
    ui.render(cx);
    ui.assert_visible(cx, "cmp-schedule-mode-tag");
    ui.click(cx, "cmp-schedule-mode-dismiss");
    assert!(!ui.store_read(cx, |s| s.schedule_guided_threads.contains(&tid)));
}

#[gpui_kit::test]
fn queue_tray_scheduled_item_hides_steer_and_cancel_reports_failed(cx: &mut TestAppContext) {
    let ui = fixture(cx);
    let now = chrono::Utc::now().timestamp_millis();
    let tid = ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        s.primary_mode = PrimaryMode::Workspace;
        s.upsert_local_schedule(ScheduledTask {
            id: "sched-q".into(),
            project_id: s.active_project().map(|p| p.id.clone()).unwrap_or_default(),
            project_root: None,
            thread_id: Some(tid.clone()),
            session_dir: None,
            session_mode: Some(ScheduleSessionMode::ReuseThread),
            title: "Queued Check".into(),
            prompt: "Verify build".into(),
            trigger: qioqio_desktop::domain::ScheduleTrigger::Interval { every_secs: 600 },
            work_mode: ScheduleWorkMode::Plan,
            enabled: true,
            tz_offset_secs: 0,
            next_run_at_ms: Some(now + 600_000),
            last_run_at_ms: Some(now),
            active_run_id: Some("local-run-q1".into()),
            last_status: ScheduleRunStatus::Queued,
            last_error: None,
            run_count: 1,
            max_runs: None,
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: now - 10_000,
            updated_at_ms: now,
        });
        s.queued_messages.entry(tid.clone()).or_default().push(
            qioqio_desktop::domain::QueuedMessage {
                id: "q-sched-1".into(),
                text: "[Scheduled task: Queued Check]\nVerify build".into(),
                created_at: "09:00".into(),
                chips: Vec::new(),
                schedule_id: Some("sched-q".into()),
                schedule_run_id: Some("local-run-q1".into()),
                work_mode_override: Some(qioqio_desktop::domain::WorkMode::Plan),
            },
        );
        tid
    });
    ui.render(cx);

    ui.assert_visible(cx, "q-row-q-sched-1");
    ui.assert_absent(cx, "q-steer-q-sched-1");
    ui.assert_visible(cx, "q-rm-q-sched-1");

    // Cancelling the queued scheduled item removes it and marks the local schedule run Failed.
    ui.click(cx, "q-rm-q-sched-1");
    assert!(ui.store_read(cx, |s| {
        s.queued_messages.get(&tid).is_none_or(Vec::is_empty)
    }));
    let task = ui
        .store_read(cx, |s| {
            s.scheduled_tasks
                .iter()
                .find(|t| t.id == "sched-q")
                .cloned()
        })
        .expect("task");
    assert_eq!(task.last_status, ScheduleRunStatus::Failed);
    assert!(task.active_run_id.is_none());
}
