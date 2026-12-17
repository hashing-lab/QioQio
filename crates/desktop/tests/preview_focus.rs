//! Expand the actual dock into the workspace, not a second document or window.
mod ui_harness;
use gpui_kit::{TestAppContext, px, size};
use qioqio_desktop::domain::RightDockTab;
use ui_harness::UiDriver;

const EXPAND: &str = "dock-file-preview-toggle";

#[gpui_kit::test]
fn preview_focus_restores_source_draft_and_tab_after_menu_and_escape(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.html"), "<h1>Preview</h1>").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.store_update(cx, |s| {
        s.sidebar_open = true;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
    });
    ui.assert_absent(cx, EXPAND);
    ui.store_update(cx, |s| s.open_file_tree_preview("notes.html"));
    ui.set_composer_text(cx, "未发送的草稿");
    ui.click(cx, "ft-preview-source");
    ui.focus_composer(cx);
    let original = ui.store_read(cx, |s| s.active_thread_id.clone());
    let split = ui.bounds(cx, "ws-right-dock");
    ui.click(cx, EXPAND);
    let wide = ui.bounds(cx, "ws-right-dock");
    assert!(wide.left() > px(190.) && wide.left() < split.left() - px(300.));
    assert!((wide.right() - split.right()).abs() < px(2.));
    ui.assert_absent(cx, "cmp-send-circle");
    ui.assert_visible(cx, "ft-preview-source-body");
    ui.click(cx, "dock-add-tab");
    ui.assert_visible(cx, "ctx-item-dock-add-files");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "ctx-item-dock-add-files");
    ui.assert_absent(cx, "cmp-send-circle");
    ui.press(cx, "escape");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_visible(cx, "ft-preview-source-body");
    assert_eq!(ui.bounds(cx, "ws-right-dock"), split);
    assert_eq!(ui.composer_text(cx), "未发送的草稿");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original);
    assert_eq!(
        ui.find(cx, "dock-tab-file-notes.html").selected(),
        Some(true)
    );
    ui.click(cx, EXPAND);
    ui.click(cx, "ft-preview-rendered");
    cx.simulate_window_resize(ui.handle.into(), size(px(1490.), px(900.)));
    ui.render(cx);
    ui.render(cx);
    assert!(ui.bounds(cx, "ws-right-dock").size.width > wide.size.width);
    ui.click(cx, EXPAND);
    assert_eq!(ui.bounds(cx, "ws-right-dock").size.width, split.size.width);
    ui.assert_visible(cx, "ft-preview-document");
    ui.assert_visible(cx, "cmp-send-circle");
}

#[gpui_kit::test]
fn preview_focus_clears_on_close_collapse_and_thread_switch(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("src.rs"), "fn main() {}").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.click(cx, "hdr-toggle-right-dock");
    ui.store_update(cx, |s| s.open_file_tree_preview("src.rs"));
    let original = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.click(cx, EXPAND);
    ui.assert_absent(cx, "cmp-send-circle");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_absent(cx, "ws-right-dock");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.click(cx, EXPAND);
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Other".into()));
    });
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_absent(cx, EXPAND);
    ui.store_update(cx, |s| s.select_thread(&original));
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_visible(cx, "ft-preview-source-body");
    ui.click(cx, EXPAND);
    ui.click(cx, "dock-tab-close-file-src.rs");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_absent(cx, EXPAND);
    ui.assert_absent(cx, "ft-preview-source-body");
}

#[gpui_kit::test]
fn preview_focus_fits_narrow_image_and_diff(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("test.png"),
        [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ],
    )
    .unwrap();
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(680.)));
    ui.store_update(cx, |s| {
        s.add_project_from_path(dir.path());
        s.create_thread(None, Some("Image".into()));
        s.sidebar_open = true;
        s.open_file_tree_preview("test.png");
    });
    let split = ui.bounds(cx, "ft-preview-image");
    ui.click(cx, EXPAND);
    ui.assert_absent(cx, "cmp-send-circle");
    let image = ui.bounds(cx, "ft-preview-image");
    assert!(image.size.width > split.size.width + px(100.));
    assert!(image.right() <= px(1024.) && image.bottom() <= px(680.));
    ui.click(cx, EXPAND);
    ui.assert_visible(cx, "cmp-send-circle");
    ui.store_update(cx, |s| s.right_dock_tab = RightDockTab::Diff);
    ui.assert_absent(cx, EXPAND);
    let dock = ui.bounds(cx, "ws-right-dock");
    ui.click(cx, "dock-diff-review-toggle");
    ui.assert_absent(cx, "cmp-send-circle");
    assert!(ui.bounds(cx, "ws-right-dock").size.width > dock.size.width + px(100.));
    ui.press(cx, "escape");
    assert_eq!(ui.bounds(cx, "ws-right-dock"), dock);
    ui.assert_visible(cx, "cmp-send-circle");
}

#[gpui_kit::test]
fn preview_focus_mention_returns_to_draft_and_leaves_file_open(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.html"), "<h1>Preview</h1>").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.store_update(cx, |s| s.open_file_tree_preview("notes.html"));
    ui.set_composer_text(cx, "待办🙂\n复查");
    ui.click(cx, "ft-preview-source");
    let split = ui.bounds(cx, "ws-right-dock");
    ui.click(cx, EXPAND);
    ui.assert_absent(cx, "cmp-send-circle");
    ui.click(cx, "ft-mention-file");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_visible(cx, "ft-preview-source-body");
    assert_eq!(ui.bounds(cx, "ws-right-dock"), split);
    assert_eq!(
        ui.find(cx, "dock-tab-file-notes.html").selected(),
        Some(true)
    );
    assert_eq!(ui.composer_text(cx), "待办🙂\n复查 @notes.html ");
    assert!(ui.store_read(cx, |s| s.composer_chips.iter().any(|c| {
        c.kind == qioqio_desktop::domain::ContextChipKind::File && c.detail == "notes.html"
    })));
    let chip = ui.store_read(cx, |s| s.composer_chips[0].id.clone());
    let id = |prefix: &str| gpui_kit::ElementId::Name(format!("{prefix}-{chip}").into());
    let reference = ui.bounds(cx, id("cmp-att"));
    let remove = ui.bounds(cx, id("chip-rm"));
    assert!(reference.size.height < px(42.));
    assert!(remove.right() <= reference.right() && remove.bottom() <= reference.bottom());
    // Type immediately, without explicitly focusing the composer.
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "待办🙂\n复查 @notes.html 继续");

    ui.click(cx, id("cmp-att"));
    ui.assert_visible(cx, "att-preview-document");
    ui.click(cx, "att-preview-close");
    ui.click(cx, id("chip-rm"));
    ui.assert_absent(cx, "att-preview-modal");
    ui.assert_absent(cx, id("cmp-att"));
    // Using @ in the already split view retains its original behaviour.
    ui.set_composer_text(cx, "已有空格 ");
    ui.click(cx, "ft-mention-file");
    assert_eq!(ui.composer_text(cx), "已有空格 @notes.html ");
    assert_eq!(ui.bounds(cx, "ws-right-dock"), split);
    ui.assert_visible(cx, "ft-preview-source-body");
}

#[gpui_kit::test]
fn preview_focus_html_source_reaches_line_end_after_expand_and_return(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, InputEvent as _, ScrollDelta, ScrollEvent, point};
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("wide.html"),
        format!("<p>{} END-OF-LINE</p>\n", "W".repeat(250)),
    )
    .unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.store_update(cx, |s| {
        s.sidebar_open = true;
        s.open_file_tree_preview("wide.html");
    });
    ui.click(cx, "ft-preview-source");
    let source = |cx: &mut TestAppContext| ui.bounds(cx, "ft-preview-source-body");
    let panel = |cx: &mut TestAppContext| ui.bounds(cx, "ft-preview-card");
    let assert_at_end = |cx: &mut TestAppContext| {
        let gap = panel(cx).right() - source(cx).right();
        assert!(
            gap >= -px(1.) && gap <= px(42.),
            "line end clipped or scrolled past content: gap={gap:?}"
        );
    };
    let scroll_to_end = |cx: &mut TestAppContext| {
        let card = panel(cx);
        let position = point(card.left() + px(66.), source(cx).top() + px(12.));
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(-10000.), px(0.))),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        })
        .unwrap();
        ui.render(cx);
    };

    let split = panel(cx);
    assert!(source(cx).right() > split.right() + px(180.));
    scroll_to_end(cx);
    assert_at_end(cx);
    ui.click(cx, EXPAND);
    assert!(panel(cx).size.width > split.size.width + px(100.));
    // Expanded viewport should clamp, rather than showing an empty strip at the end.
    assert_at_end(cx);
    ui.press(cx, "escape");
    assert_eq!(panel(cx), split);
    // A narrower pane may expose a different portion of the same line.
    // The user must still be able to scroll all the way to its end.
    scroll_to_end(cx);
    assert_at_end(cx);
}

#[gpui_kit::test]
fn preview_focus_narrow_max_size_composer(cx: &mut TestAppContext) {
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::config::UI_FONT_SIZE_MAX;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "Local preview").unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(680.)));
    ui.store_update(cx, |s| {
        s.add_project_from_path(dir.path());
        s.create_thread(None, Some("Narrow".into()));
        s.sidebar_open = true;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.open_file_tree_preview("note.txt");
        s.set_ui_font_size(UI_FONT_SIZE_MAX);
    });
    ui.set_composer_text(cx, "草稿 Draft");
    for lang in [LanguagePreference::EnUs, LanguagePreference::ZhCn] {
        ui.store_update(cx, |s| s.set_language(lang));
        ui.render(cx);
        ui.assert_visible(cx, "sb-new-thread");
        ui.assert_visible(cx, "ft-preview-source-body");
        let dock = ui.bounds(cx, "ws-right-dock");
        let card = ui.bounds(cx, "cmp-card");
        let ring = ui.bounds(cx, "cmp-ctx-ring-btn");
        let send = ui.bounds(cx, "cmp-send-circle");

        for id in ["cmp-ctx-ring-btn", "cmp-send-circle"] {
            ui.assert_visible(cx, id);
            let b = ui.bounds(cx, id);
            assert!(
                b.size.width > px(0.)
                    && b.size.height > px(0.)
                    && b.top() >= card.top() - px(1.)
                    && b.bottom() <= card.bottom() + px(1.)
                    && b.left() >= card.left() - px(1.)
                    && b.right() <= card.right() + px(1.)
                    && b.right() <= dock.left()
                    && b.bottom() <= px(680.),
                "{lang:?} {id} {b:?} {card:?} {dock:?}"
            );
        }
        assert!(ring.right() <= send.left() || ring.bottom() <= send.top());
        assert_eq!(ui.composer_text(cx), "草稿 Draft");
    }
}

#[gpui_kit::test]
fn preview_expand_stays_reachable_beside_overflowing_tabs(cx: &mut TestAppContext) {
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::config::UI_FONT_SIZE_MAX;
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(680.)));
    ui.store_update(cx, |s| {
        s.add_project_from_path(dir.path());
        s.create_thread(None, Some("Preview".into()));
        s.sidebar_open = true;
        s.set_ui_font_size(UI_FONT_SIZE_MAX);
        for i in 0..8 {
            let name = format!("long-file-title-{i}.rs");
            std::fs::write(dir.path().join(&name), "fn main() {}").unwrap();
            s.open_file_tree_preview(&name);
        }
    });
    for lang in [LanguagePreference::ZhCn, LanguagePreference::EnUs] {
        ui.store_update(cx, |s| s.set_language(lang));
        for expanded in [false, true] {
            ui.render(cx);
            let dock = ui.bounds(cx, "ws-right-dock");
            let button = ui.bounds(cx, EXPAND);
            let add = ui.bounds(cx, "dock-add-tab");
            assert!(button.size.width > px(40.));
            assert!(button.left() >= add.right() && button.right() <= dock.right());
            assert!(add.left() >= dock.left() && button.right() <= px(1024.));
            ui.click(cx, EXPAND);
            assert_eq!(ui.exists(cx, "cmp-send-circle"), expanded);
        }
    }
}
