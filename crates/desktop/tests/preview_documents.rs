//! Local fixtures only. No browser or agent backend is needed for preview.
mod ui_harness;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, InputEvent as _, ScrollDelta, ScrollEvent, TestAppContext, point, px,
};
use qioqio_desktop::domain::{ContextChip, ContextChipKind, RightDockTab};
use std::fs;
use ui_harness::UiDriver;

#[gpui_kit::test]
fn preview_documents_switch_in_both_surfaces_and_scroll_source(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("document.HTML");
    let html = format!(
        "<h1>Heading</h1>\n<p>{} final column</p>\n<script>throw 1;</script>\n<a href='about:blank'>inactive</a>",
        "W".repeat(210)
    );
    fs::write(&path, &html).unwrap();
    fs::write(workspace.path().join("readme.md"), "# Markdown\n\n**Body**").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, workspace.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.open_file_tree_preview("document.HTML");
    });
    ui.assert_visible(cx, "ft-preview-document");
    let toolbar = ui.bounds(cx, "ft-preview-toolbar");
    for id in ["ft-preview-source", "ft-mention-file", "ft-preview-copy"] {
        let bounds = ui.bounds(cx, id);
        assert!(bounds.left() >= toolbar.left() && bounds.right() <= toolbar.right());
        assert!((bounds.center().y - toolbar.center().y).abs() <= px(2.));
    }
    assert!(toolbar.size.height < px(44.), "duplicate file header: {toolbar:?}");
    ui.click(cx, "ft-preview-source");
    ui.assert_absent(cx, "ft-preview-document");
    ui.assert_visible(cx, "ft-preview-copy");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()),
        Some(html)
    );
    let initial = ui.bounds(cx, "ft-preview-source-body");
    let panel = ui.bounds(cx, "ft-preview-card");
    assert!(initial.right() > panel.right() + px(180.));
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: point(initial.left() + px(60.), initial.top() + px(14.)),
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
    let end = ui.bounds(cx, "ft-preview-source-body");
    assert!(
        end.left() < initial.left() && end.right() <= panel.right() + px(1.),
        "{initial:?} {end:?} in {panel:?}"
    );
    ui.click(cx, "ft-preview-rendered");
    ui.assert_visible(cx, "ft-preview-document");
    ui.store_update(cx, |s| {
        s.open_attachment_preview(
            ContextChip {
                id: "file".into(),
                label: "document.HTML".into(),
                detail: path.display().to_string(),
                kind: ContextChipKind::File,
            },
            None,
        )
    });
    ui.assert_visible(cx, "att-preview-document");
    ui.click(cx, "att-preview-source");
    ui.assert_visible(cx, "att-preview-source-body");
    ui.click(cx, "att-preview-rendered");
    ui.assert_visible(cx, "att-preview-document");
    ui.click(cx, "att-preview-close");
    ui.assert_visible(cx, "ft-preview-document");
    ui.store_update(cx, |s| s.open_file_tree_preview("readme.md"));
    ui.assert_visible(cx, "ft-preview-document");
    ui.click(cx, "ft-preview-source");
    ui.assert_visible(cx, "ft-preview-source-body");
}

#[gpui_kit::test]
fn preview_documents_classify_bytes_bound_content_and_confine_paths(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("work");
    fs::create_dir(&root).unwrap();
    fs::write(dir.path().join("outside.txt"), "not in workspace").unwrap();
    fs::write(root.join("binary.html"), [0, 1, 0x80, 255]).unwrap();
    fs::write(root.join("code.rs"), "fn main() {}\n".repeat(401)).unwrap();
    fs::write(root.join("wide.txt"), "字".repeat(27000)).unwrap();
    fs::write(
        root.join("image.png"),
        [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ],
    )
    .unwrap();
    let ui = UiDriver::launch_live_workdir(cx, &root);
    let open = |cx: &mut TestAppContext, name| {
        ui.store_update(cx, |s| {
            s.right_dock_open = true;
            s.right_dock_tab = RightDockTab::Files;
            s.open_file_tree_preview(name);
        })
    };
    open(cx, "image.png");
    ui.assert_visible(cx, "ft-preview-image");
    ui.assert_absent(cx, "ft-preview-copy");
    open(cx, "binary.html");
    ui.assert_visible(cx, "ft-preview-binary");
    ui.assert_absent(cx, "ft-preview-document");
    for file in ["gone.txt", "../outside.txt"] {
        open(cx, file);
        ui.assert_visible(cx, "ft-preview-missing");
        ui.assert_absent(cx, "ft-preview-copy");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("outside.txt"), root.join("link.txt")).unwrap();
        open(cx, "link.txt");
        ui.assert_visible(cx, "ft-preview-missing");
    }
    open(cx, "code.rs");
    ui.assert_visible(cx, "ft-preview-notice");
    assert_eq!(
        ui.store_read(cx, |s| s
            .file_tree_preview_content
            .as_ref()
            .unwrap()
            .lines()
            .count()),
        400
    );
    open(cx, "wide.txt");
    ui.assert_visible(cx, "ft-preview-notice");
    assert_eq!(
        ui.store_read(cx, |s| s
            .file_tree_preview_content
            .as_ref()
            .unwrap()
            .chars()
            .count()),
        65536 / 3
    );
}
