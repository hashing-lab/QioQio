use super::*;
use std::time::Duration;

fn dock_child_name(ui: &UiDriver, cx: &mut TestAppContext, call: &str) -> String {
    ui.store_read(cx, |s| {
        s.active_timeline().iter().find_map(|item| match item {
            TimelineItem::AssistantTurn { id, work_log, .. }
                if work_log.iter().any(|entry| entry.id == call) =>
            {
                Some(format!("child-{id}-{call}"))
            }
            _ => None,
        })
    })
    .unwrap()
}

fn dock_id(prefix: &str, name: &str) -> gpui_kit::ElementId {
    gpui_kit::ElementId::Name(format!("{prefix}-{name}").into())
}

#[gpui_kit::test]
fn ui_developer_child_demo_opens_read_only_result(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.dev_mock_mode = true;
        s.sidebar_open = false;
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
        s.toggle_right_dock(RightDockTab::Files);
    });
    ui.open_dock_tab(cx, "dev");
    ui.click(cx, "dev-tab-Inject");
    ui.click(cx, "inj-tk-SubAgent");
    ui.click(cx, "inj-ts-Success");
    ui.click(cx, "inj-tool-go");

    let (open, status, summary) = ui.store_read(cx, |s| {
        s.active_timeline().iter().find_map(|item| match item {
            TimelineItem::AssistantTurn { id, work_log, .. } => work_log.iter()
                .find(|entry| entry.id.starts_with("inj-tool-"))
                .map(|entry| (
                    gpui_kit::ElementId::Name(format!("child-open-{id}-{}", entry.id).into()),
                    gpui_kit::ElementId::Name(format!("child-open-status-{id}-{}", entry.id).into()),
                    gpui_kit::ElementId::Name(format!("summary-subagents-{id}-{}", entry.id).into()),
                )),
            _ => None,
        }).unwrap()
    });
    let row = ui.bounds(cx, open.clone());
    let status_bounds = ui.bounds(cx, status.clone());
    assert!(status_bounds.right() < row.right());
    ui.click(cx, status);
    ui.assert_visible(cx, "child-demo-prompt");
    ui.assert_visible(cx, "child-demo-reply");
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_visible(cx, "child-status-completed");
    ui.assert_absent(cx, "child-send");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_absent(cx, "ws-right-dock");

    use gpui_kit::{AppContext as _, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};
    for _ in 0..150 {
        if ui.find(cx, open.clone()).focused() == Some(true) {
            break;
        }
        cx.update_window(ui.handle.into(), |_, window, cx| window.focus_next(cx))
            .expect("advance to the next keyboard stop");
        ui.render(cx);
    }
    assert_eq!(ui.find(cx, open).focused(), Some(true), "delegation row is keyboard reachable");
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let keystroke = Keystroke::parse("enter").unwrap();
        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }), cx);
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    }).expect("activate the keyboard-focused delegation");
    ui.render(cx);
    ui.assert_visible(cx, "child-demo-reply");
    ui.assert_absent(cx, "child-send");

    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_absent(cx, "ws-right-dock");
    ui.click(cx, summary);
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_absent(cx, "child-send");

    ui.set_composer_text(cx, "Unsent parent note");
    let parent_status = ui.store_read(cx, |s| s.active_thread().unwrap().status);
    ui.click(cx, "dock-tab-dev");
    ui.click(cx, "inj-ts-Running");
    ui.click(cx, "inj-tool-go");
    assert_eq!(ui.store_read(cx, |s| s.active_thread().unwrap().status), parent_status);
    let (done, running, running_status) = ui.store_read(cx, |s| {
        let lookup = |status| {
            s.active_timeline().iter().rev().find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. } => work_log.iter()
                    .find(|e| e.id.starts_with("inj-tool-child-demo-") && e.status == status)
                    .map(|e| format!("{id}-{}", e.id)),
                _ => None,
            }).unwrap()
        };
        let done = lookup(qioqio_desktop::domain::ToolStatus::Success);
        let running = lookup(qioqio_desktop::domain::ToolStatus::Running);
        (
            format!("child-{done}"),
            format!("child-{running}"),
            gpui_kit::ElementId::Name(format!("child-open-status-{running}").into()),
        )
    });
    ui.click(cx, running_status);
    ui.assert_visible(cx, "child-demo-prompt");
    ui.assert_absent(cx, "child-demo-reply");
    ui.assert_absent(cx, "child-delegation-result");
    ui.assert_absent(cx, "child-send");
    ui.click(cx, dock_id("dock-tab", &done));
    ui.assert_visible(cx, "child-demo-reply");
    ui.assert_visible(cx, "child-delegation-result");
    let parent = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.focus_composer(cx);
    ui.press(cx, "end");
    ui.click(cx, dock_id("dock-tab-close", &running));
    ui.assert_absent(cx, dock_id("dock-tab", &running));
    assert_eq!(ui.find(cx, dock_id("dock-tab", &done)).selected(), Some(true));
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), parent);
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_absent(cx, "child-send");
    assert_eq!(ui.composer_text(cx), "Unsent parent note");
    ui.input(cx, " 继续🙂");
    assert_eq!(ui.composer_text(cx), "Unsent parent note 继续🙂");
}

#[gpui_kit::test]
fn ui_child_dock_scroll_stays_in_its_own_timeline(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{ToolKind, ToolStatus};

    let ui = UiDriver::launch_with_size(cx, size(px(1040.), px(640.)));
    ui.store_update(cx, |s| {
        s.dev_mock_mode = true;
        s.sidebar_open = false;
        s.set_ui_font_size(20.);
        s.clear_toasts();
    });
    let mut last_user = String::new();
    for turn in 0..12 {
        (last_user, _) = ui.seed_completed_turn(
            cx,
            &format!("Document note {turn}"),
            "Review the sample headings and check the order of the examples.",
        );
    }
    let parent_marker = ElementId::Name(format!("usr-bubble-{last_user}").into());
    let parent_id = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.store_update(cx, |s| {
        s.inject_tool_call(ToolKind::SubAgent, ToolStatus::Success);
        let TimelineItem::AssistantTurn { work_log, .. } =
            s.timelines.get_mut(&parent_id).unwrap().last_mut().unwrap()
        else { panic!("sample turn should be an assistant turn") };
        let item = work_log.last_mut().unwrap();
        item.detail_output = "Example detail that keeps the result longer than the viewport.\n\n".repeat(36);
    });
    let open = ui.store_read(cx, |s| {
        let TimelineItem::AssistantTurn { id, work_log, .. } = s.active_timeline().last().unwrap()
        else { panic!("sample turn should be an assistant turn") };
        ElementId::Name(format!("child-open-{id}-{}", work_log.last().unwrap().id).into())
    });
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    ui.click(cx, open);
    ui.assert_visible(cx, "child-demo-prompt");
    let parent_y = ui.bounds(cx, parent_marker.clone()).top();
    let prompt_y = ui.bounds(cx, "child-demo-prompt").top();

    ui.scroll(cx, "child-timeline", -180.0);
    assert!(ui.bounds(cx, "child-demo-prompt").top() < prompt_y,
        "the wheel should reveal more of the long right-side result");
    assert_eq!(ui.bounds(cx, parent_marker.clone()).top(), parent_y);

    ui.scroll(cx, "child-timeline", 9_000.0);
    assert_eq!(ui.bounds(cx, "child-demo-prompt").top(), prompt_y);
    ui.scroll(cx, "child-timeline", 180.0);
    assert_eq!(ui.bounds(cx, parent_marker).top(), parent_y,
        "scrolling beyond the top of the child must not scroll the parent");
}

#[gpui_kit::test]
fn ui_delegated_conversations_use_the_original_child_channels(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        delegations::configure(s, root.path());
        s.sidebar_open = false;
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
    });
    ui.assert_absent(cx, "child-composer");
    ui.set_composer_text(cx, "Review the documentation.");
    ui.click(cx, "cmp-send-circle");
    assert!(ui.wait_until(cx, Duration::from_secs(8), |s| {
        delegations::entry(s, "legacy").is_some()
    }));
    ui.set_composer_text(cx, "parent draft");
    let index = ui.store_read(cx, |s| delegations::entry(s, "index").unwrap());
    let index_tab = dock_child_name(&ui, cx, "index");
    let terms_tab = dock_child_name(&ui, cx, "terms");
    let legacy_tab = dock_child_name(&ui, cx, "legacy");
    let readonly_tab = dock_child_name(&ui, cx, "readonly");
    let legacy = ui.store_read(cx, |s| delegations::entry(s, "legacy").unwrap());
    let summary = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. }
                    if work_log.iter().any(|e| e.id == "readonly") =>
                {
                    Some(gpui_kit::ElementId::Name(
                        format!("summary-subagents-{id}-readonly").into(),
                    ))
                }
                _ => None,
            })
            .unwrap()
    });
    ui.click(cx, summary);
    ui.assert_visible(cx, "child-timeline");
    ui.assert_absent(cx, "child-send");
    ui.click(cx, dock_id("dock-tab-close", &readonly_tab));
    ui.click(cx, legacy);
    ui.assert_visible(cx, "child-timeline");
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_visible(cx, "child-status-completed");
    ui.assert_absent(cx, "child-send");
    ui.assert_visible(cx, "cmp-card");
    ui.click(cx, "dock-child-view-toggle");
    ui.assert_visible(cx, "child-delegation-result");
    ui.assert_absent(cx, "cmp-card");
    ui.assert_absent(cx, "child-send");
    ui.press(cx, "escape");
    ui.assert_visible(cx, "child-timeline");
    ui.assert_visible(cx, "cmp-card");
    assert_eq!(ui.composer_text(cx), "parent draft");
    ui.click(cx, dock_id("dock-tab-close", &legacy_tab));
    ui.assert_absent(cx, "ws-right-dock");
    ui.click(cx, index.clone());
    ui.assert_visible(cx, "child-composer");
    ui.assert_visible(cx, "ws-right-dock");
    let parent_bubble = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::UserMessage { id, .. } => {
                    Some(gpui_kit::ElementId::Name(format!("usr-bubble-{id}").into()))
                }
                _ => None,
            })
            .unwrap()
    });
    ui.assert_visible(cx, parent_bubble);
    ui.assert_visible(cx, "cmp-card");
    ui.assert_visible(cx, "hdr-toggle-summary");
    ui.assert_absent(cx, "hdr-page-back");
    ui.input(cx, "Index first");
    ui.open_dock_tab(cx, "files");
    ui.assert_absent(cx, "child-timeline");
    ui.assert_visible(cx, "cmp-card");
    ui.assert_visible(cx, "ws-right-dock");
    assert_eq!(ui.composer_text(cx), "parent draft");
    std::fs::write(root.path().join("README.md"), "Documentation index").unwrap();
    ui.store_update(cx, |s| s.open_file_tree_preview("README.md"));
    ui.assert_visible(cx, dock_id("dock-tab", "file-README.md"));
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone())
            .as_deref(),
        Some("Documentation index")
    );
    ui.click(cx, dock_id("dock-tab-close", "file-README.md"));
    ui.assert_absent(cx, dock_id("dock-tab", "file-README.md"));
    ui.click(cx, "dock-tab-close-files");
    ui.assert_absent(cx, "dock-tab-files");
    ui.click(cx, dock_id("dock-tab", &index_tab));
    ui.assert_visible(cx, "child-timeline");
    ui.open_dock_tab(cx, &terms_tab);
    ui.input(cx, "Keep names");
    ui.assert_visible(cx, dock_id("dock-tab", &terms_tab));
    ui.click(cx, dock_id("dock-tab", &index_tab));
    ui.assert_visible(cx, dock_id("dock-tab-close", &terms_tab));
    ui.click(cx, dock_id("dock-tab-close", &terms_tab));
    ui.assert_absent(cx, dock_id("dock-tab", &terms_tab));
    ui.assert_visible(cx, "child-timeline");
    assert_eq!(ui.composer_text(cx), "parent draft");
    ui.press(cx, "enter");
    assert!(ui.wait_until(cx,Duration::from_secs(6),|s|s.active_timeline().iter().any(|it|matches!(
        it,TimelineItem::AssistantTurn { work_log, .. } if work_log.iter().any(|e|e.id=="index" && e.summary.ends_with('2'))))));
    ui.assert_visible(cx, "child-received");
    ui.click(cx, "hdr-toggle-right-dock");
    assert_eq!(ui.composer_text(cx), "parent draft");
    let history = ui.store_read(cx, |s| format!("{:?}", s.active_timeline()));
    assert!(!history.contains("Index first"));
    assert!(ui.store_read(cx, |s| s.active_queued().is_empty()));
    ui.click(cx, index.clone());
    ui.open_dock_tab(cx, &terms_tab);
    ui.assert_absent(cx, "child-received");
    ui.click(cx, "child-send");
    assert!(ui.wait_until(cx, Duration::from_secs(8), |s| {
        !s.is_local_session_busy(s.active_thread_id.as_deref().unwrap())
    }));
    ui.assert_absent(cx, "child-send");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.click(cx, index);
    ui.assert_visible(cx, "child-received");
    ui.assert_absent(cx, "child-send");
    let raw = std::fs::read_to_string(root.path().join("received.jsonl")).unwrap();
    let frames: Vec<serde_json::Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["session_id"], "docs-index-741");
    assert_eq!(frames[0]["message"], "Index first");
    assert_eq!(frames[1]["session_id"], "docs-terms-862");
    assert_eq!(frames[1]["message"], "Keep names");
    assert_ne!(frames[0]["request_id"], frames[1]["request_id"]);

    ui.click(cx, "dock-child-view-toggle");
    ui.assert_absent(cx, "cmp-card");
    ui.assert_visible(cx, "child-received");

    let parent = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Another conversation".into()));
    });
    ui.assert_absent(cx, dock_id("dock-tab", &index_tab));
    ui.assert_absent(cx, "child-received");
    ui.assert_visible(cx, "cmp-card");
    ui.store_update(cx, |s| s.select_thread(&parent));
    ui.assert_visible(cx, dock_id("dock-tab", &index_tab));
    ui.assert_visible(cx, "child-received");
    ui.assert_visible(cx, "cmp-card");
    assert_eq!(ui.composer_text(cx), "parent draft");
}

/// Requires a matching local binary, never a provider or a running daemon.
#[gpui_kit::test]
fn ui_delegated_child_real_native_session(cx: &mut TestAppContext) {
    let Some(binary) = std::env::var_os("QIOQIO_HARNESS_BIN") else {
        assert!(std::env::var_os("QIOQIO_REQUIRE_REAL_HARNESS_E2E").is_none());
        eprintln!("Skipping native child test: QIOQIO_HARNESS_BIN is unset");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("workspace.sqlite");
    let ui = UiDriver::launch_with_disk_db(cx, &db);
    let parent = ui.store_update(cx, |s| {
        s.add_project_from_path(root.path());
        let id = s.create_thread(None, Some("Documents".into()));
        delegations::native(s, root.path(), binary);
        id
    });
    ui.set_composer_text(cx, "Review project documentation.");
    ui.click(cx, "cmp-send-circle");
    let ready = ui.wait_until(cx, Duration::from_secs(15), delegations::ready);
    assert!(
        ready,
        "{:?}",
        ui.store_read(cx, |s| s.active_timeline().to_vec())
    );
    let entry = ui.store_read(cx, |s| delegations::entry(s, "review").unwrap());
    ui.set_composer_text(cx, "Unsent parent draft");
    ui.click(cx, entry.clone());
    ui.assert_visible(cx, "child-send");
    ui.input(cx, "21874");
    ui.assert_visible(cx, "child-send");
    ui.press(cx, "enter");
    assert!(ui.wait_until(cx, Duration::from_secs(20), |s| {
        !s.is_local_session_busy(s.active_thread_id.as_deref().unwrap())
    }));
    assert!(
        ui.exists(cx, "child-received"),
        "Missing receipt: {:?}",
        ui.store_read(cx, |s| s.active_timeline().to_vec())
    );
    ui.assert_absent(cx, "child-send");
    ui.click(cx, "hdr-toggle-right-dock");
    assert_eq!(ui.composer_text(cx), "Unsent parent draft");
    let history = ui.store_read(cx, |s| format!("{:?}", s.active_timeline()));
    assert!(!history.contains("21874"));
    assert!(history.contains("Review complete."), "{history}");
    ui.click(cx, entry);
    ui.assert_visible(cx, "child-received");
    ui.assert_absent(cx, "child-send");

    // Reopen from SQLite in a different DesktopStore with no local session handles.
    let reopened = UiDriver::launch_with_disk_db(cx, &db);
    reopened.store_update(cx, |s| s.select_thread(&parent));
    reopened.render(cx);
    let entry = reopened.store_read(cx, |s| delegations::entry(s, "review").unwrap());
    reopened.click(cx, entry);
    reopened.assert_visible(cx, "child-received");
    reopened.assert_absent(cx, "child-send");
}

#[gpui_kit::test]
fn ui_acp_zcode_subagent_opens_right_dock_tab_with_conversation_and_thinking(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{SummaryPanelMode, ToolKind, ToolStatus, WorkLogEntry};

    let root = tempfile::tempdir().unwrap();
    let zcode_cli = root.path().join("zcode-cli");
    let db_dir = zcode_cli.join("db");
    let agent_dir = zcode_cli
        .join("agents")
        .join("sess_parent")
        .join("agent_pay_01");
    std::fs::create_dir_all(&db_dir).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();

    let output_file = agent_dir.join("output.txt");
    std::fs::write(
        agent_dir.join("metadata.json"),
        serde_json::json!({
            "agentId": "agent_pay_01",
            "childSessionId": "sess_subagent_agent_pay_01",
            "prompt": "Audit Pay.asp and file upload handlers for critical bugs.",
            "outputFile": output_file.to_string_lossy(),
        })
        .to_string(),
    )
    .unwrap();

    let conn = rusqlite::Connection::open(db_dir.join("db.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, last_outcome TEXT, title TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, sequence INTEGER, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, sequence INTEGER, data TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session VALUES ('sess_subagent_agent_pay_01', 'completed', 'Audit Pay')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('m1', 'sess_subagent_agent_pay_01', 100, 1, ?1)",
        [r#"{"role":"user"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('m2', 'sess_subagent_agent_pay_01', 200, 2, ?1)",
        [r#"{"role":"assistant","modelId":"GLM-5.3-Flash"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p1', 'm1', 'sess_subagent_agent_pay_01', 100, 0, ?1)",
        [r#"{"type":"text","text":"Audit Pay.asp and file upload handlers for critical bugs."}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p2', 'm2', 'sess_subagent_agent_pay_01', 200, 1, ?1)",
        [r#"{"type":"reasoning","text":"Checking chak.asp auth check before file upload.","time":{"start":200,"end":1800}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p3', 'm2', 'sess_subagent_agent_pay_01', 210, 2, ?1)",
        [r#"{"type":"tool","tool":"Read","state":{"status":"completed","input":{"file_path":"/repo/chak.asp"},"output":"Response.Write \"denied\" (missing Response.End)"}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p4', 'm2', 'sess_subagent_agent_pay_01', 220, 3, ?1)",
        [r#"{"type":"text","text":"Confirmed auth bypass in chak.asp because Response.End is missing."}"#],
    )
    .unwrap();
    drop(conn);

    let ui = UiDriver::launch_live_workdir(cx, root.path());
    let (_, turn_id) = ui.seed_completed_turn(
        cx,
        "Audit high severity bugs",
        "Delegated three parallel audit subagents.",
    );
    ui.store_update(cx, |s| {
        s.sidebar_open = false;
        s.config.summary_panel_mode = SummaryPanelMode::Expanded;
        let tid = s.active_thread_id.clone().unwrap();
        if let Some(TimelineItem::AssistantTurn { work_log, .. }) = s
            .timelines
            .get_mut(&tid)
            .unwrap()
            .iter_mut()
            .find(|it| it.id() == turn_id)
        {
            work_log.push(WorkLogEntry {
                id: "call_zcode_pay".into(),
                kind: ToolKind::SubAgent,
                title: "Agent: 审计支付与文件操作".into(),
                target: "Explore: 审计支付与文件操作".into(),
                status: ToolStatus::Success,
                duration_ms: 316,
                summary: String::new(),
                detail_output: format!(
                    "Async agent launched successfully.\nagentId: agent_pay_01\noutput_file: {}",
                    output_file.display()
                ),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            });
        }
    });

    let summary_row = ElementId::Name(format!("summary-subagents-{turn_id}-call_zcode_pay").into());
    ui.click(cx, summary_row);
    ui.assert_absent(cx, "summary-subagent-detail-dialog");
    ui.assert_visible(
        cx,
        ElementId::Name(format!("dock-tab-child-{turn_id}-call_zcode_pay").into()),
    );
    ui.assert_visible(cx, "child-page");
    ui.assert_visible(cx, "child-prompt");
    ui.assert_visible(cx, "child-thinking-1");
    ui.assert_visible(cx, "child-thinking-body-1");
    ui.assert_visible(cx, "child-tool-2");
    ui.assert_visible(cx, "child-assistant-3");
    ui.assert_visible(cx, "child-status-completed");
    ui.assert_absent(cx, "child-delegation-result");
    ui.assert_absent(cx, "child-send");

    // Toggle thinking disclosure closed and back open
    ui.click(cx, "child-thinking-hdr-1");
    ui.assert_absent(cx, "child-thinking-body-1");
    ui.click(cx, "child-thinking-hdr-1");
    ui.assert_visible(cx, "child-thinking-body-1");

    // Expand tool output preview on click
    ui.assert_absent(cx, "child-tool-out-2");
    ui.click(cx, "child-tool-2");
    ui.assert_visible(cx, "child-tool-out-2");
}
