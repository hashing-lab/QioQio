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
    ui.assert_absent(cx, "child-send");
    ui.click(cx, dock_id("dock-tab-close", &legacy_tab));
    ui.assert_visible(cx, "dock-empty");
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
    ui.click(cx, "dock-close");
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
    ui.click(cx, "dock-close");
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

    let parent = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Another conversation".into()));
    });
    ui.assert_absent(cx, dock_id("dock-tab", &index_tab));
    ui.assert_absent(cx, "child-received");
    ui.store_update(cx, |s| s.select_thread(&parent));
    ui.assert_visible(cx, dock_id("dock-tab", &index_tab));
    ui.assert_visible(cx, "child-received");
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
    ui.click(cx, "dock-close");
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
