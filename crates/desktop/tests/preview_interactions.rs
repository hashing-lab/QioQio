//! Isolated GPUI regressions for the file and change viewers.
mod ui_harness;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, InputEvent as _, ScrollDelta, ScrollEvent, TestAppContext, point, px, size,
};
use qioqio_desktop::domain::{
    DiffFile, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffViewMode, FileChangeStatus,
    RightDockTab,
};
use ui_harness::UiDriver;

#[gpui_kit::test]
fn preview_unified_and_split_rows_soft_wrap_within_panel(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1120.), px(760.)));
    ui.store_update(cx, |s| {
        let thread = s.active_thread_id.clone().unwrap();
        s.diffs.insert(
            thread,
            vec![DiffFile {
                id: "wide".into(),
                path: "sample.rs".into(),
                staged: false,
                language: "rust".into(),
                added: 1,
                removed: 0,
                checkpoint_turn: None,
                status: FileChangeStatus::Modified,
                hunks: vec![DiffHunk {
                    id: "start".into(),
                    staged: false,
                    header: "@@".into(),
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(17),
                            new_line: Some(17),
                            content: "let short = 1;".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(18),
                            content: format!("let end = \"{} END\";", "x".repeat(210)),
                        },
                    ],
                }],
            }],
        );
        s.diff_scope = DiffScope::Uncommitted;
        s.diff_view_mode = DiffViewMode::Unified;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Diff;
        s.selected_diff_file_id = Some("wide".into());
    });
    let panel = ui.bounds(cx, "ws-right-dock");
    let short_row = ui.bounds(cx, "diff-uline-wide-start-0");
    let wrapped_row = ui.bounds(cx, "diff-uline-wide-start-1");
    assert!(
        wrapped_row.right() <= panel.right() + px(1.),
        "unified row must wrap inside dock: {wrapped_row:?} vs panel={panel:?}"
    );
    assert!(
        wrapped_row.size.height > short_row.size.height * 2.,
        "unified wide line must wrap onto multiple lines: short={short_row:?}, wrapped={wrapped_row:?}"
    );

    // Split mode must wrap within each 50% column and keep blank/populated sibling cells aligned.
    ui.click(cx, "diff-mode-split");
    let split_short_old = ui.bounds(cx, "diff-code-wide-start-old-0");
    let split_short_new = ui.bounds(cx, "diff-code-wide-start-new-0");
    let split_old = ui.bounds(cx, "diff-code-wide-start-old-1");
    let split_new = ui.bounds(cx, "diff-code-wide-start-new-1");
    assert!(
        split_old.right() <= panel.center().x + px(2.),
        "split old cell must fit in left half: {split_old:?} vs panel={panel:?}"
    );
    assert!(
        split_new.right() <= panel.right() + px(1.),
        "split new cell must wrap inside right half: {split_new:?} vs panel={panel:?}"
    );
    assert!(
        split_new.size.height > split_short_new.size.height * 2.,
        "split wide line must wrap onto multiple lines: short={split_short_new:?}, wrapped={split_new:?}"
    );
    assert!(
        (split_old.top() - split_new.top()).abs() <= px(1.)
            && (split_old.size.height - split_new.size.height).abs() <= px(1.),
        "split sibling cells must share row height when one side wraps: old={split_old:?}, new={split_new:?}"
    );
    assert!(
        (split_short_old.top() - split_short_new.top()).abs() <= px(1.),
        "split short row must align: old={split_short_old:?}, new={split_short_new:?}"
    );

    // Ordinary vertical wheel input still scrolls the surrounding diff list cleanly.
    ui.store_update(cx, |s| {
        s.diff_view_mode = DiffViewMode::Unified;
        let thread = s.active_thread_id.clone().unwrap();
        let lines = &mut s.diffs.get_mut(&thread).unwrap()[0].hunks[0].lines;
        let sample_line = lines[0].clone();
        lines.resize(50, sample_line);
    });
    let sample = "diff-uline-wide-start-4";
    let before = ui.bounds(cx, sample);
    let panel = ui.bounds(cx, "ws-right-dock");
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: point(panel.left() + px(55.), before.center().y),
                delta: ScrollDelta::Pixels(point(px(0.), px(-52.))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    ui.render(cx);
    let after = ui.bounds(cx, sample);
    assert!(
        after.top() < before.top() && after.left() == before.left(),
        "vertical wheel: {before:?} -> {after:?}"
    );
}

#[gpui_kit::test]
fn preview_middle_click_closes_only_its_target(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    let root = tempfile::tempdir().unwrap();
    for f in ["a.md", "b.md"] {
        std::fs::write(root.path().join(f), f).unwrap();
    }
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.click(cx, "hdr-toggle-right-dock");
    ui.store_update(cx, |s| {
        s.open_file_tree_preview("a.md");
        s.open_file_tree_preview("b.md");
    });
    let middle = |cx: &mut TestAppContext, id: &'static str| {
        let position = ui.bounds(cx, id).center();
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Middle,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Middle,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })
        .unwrap();
        ui.render(cx);
    };
    ui.focus_composer(cx);
    ui.input(cx, "未发🙂");
    middle(cx, "dock-tab-file-a.md");
    // Closing a background preview must not steal keyboard input from the draft.
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "未发🙂继续");
    ui.assert_absent(cx, "dock-tab-file-a.md");
    assert_eq!(ui.find(cx, "dock-tab-file-b.md").selected(), Some(true));
    ui.click(cx, "dock-tab-files");
    assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
    middle(cx, "dock-tab-files");
    assert_eq!(ui.find(cx, "dock-tab-file-b.md").selected(), Some(true));
    middle(cx, "dock-tab-file-b.md");
    ui.assert_absent(cx, "ws-right-dock");
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").focused(), Some(true));
}

#[gpui_kit::test]
fn preview_keyboard_closes_last_tab_and_focuses_dock_toggle(cx: &mut TestAppContext) {
    check_preview_keyboard_closes_last_tab(cx, false);
}

#[gpui_kit::test]
fn preview_keyboard_closes_last_expanded_tab_and_focuses_dock_toggle(cx: &mut TestAppContext) {
    check_preview_keyboard_closes_last_tab(cx, true);
}

fn check_preview_keyboard_closes_last_tab(cx: &mut TestAppContext, expanded: bool) {
    use gpui_kit::{AppContext as _, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};

    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "Keyboard preview fixture").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.store_update(cx, |s| s.open_file_tree_preview("notes.txt"));
    ui.set_composer_text(cx, "键盘草稿🙂");
    if expanded {
        ui.click(cx, "dock-file-preview-toggle");
        ui.assert_absent(cx, "cmp-send-circle");
    }
    let close = "dock-tab-close-file-notes.txt";
    for _ in 0..150 {
        if ui.find(cx, close).focused() == Some(true) {
            break;
        }
        cx.update_window(ui.handle.into(), |_, window, cx| window.focus_next(cx))
            .expect("advance keyboard focus");
        ui.render(cx);
    }
    assert_eq!(ui.find(cx, close).focused(), Some(true));
    let enter = |cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            let keystroke = Keystroke::parse("enter").unwrap();
            window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }), cx);
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
        }).expect("activate the focused control");
        ui.render(cx);
    };
    enter(cx);
    ui.assert_absent(cx, "ws-right-dock");
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").focused(), Some(true));
    ui.assert_visible(cx, "cmp-send-circle");
    enter(cx);
    ui.assert_visible(cx, "ws-right-dock");
    ui.assert_absent(cx, "dock-tab-file-notes.txt");
    ui.assert_visible(cx, "cmp-send-circle");
    assert_eq!(ui.composer_text(cx), "键盘草稿🙂");
}
