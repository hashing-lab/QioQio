//! Local fixtures only. No browser or agent backend is needed for preview.
mod ui_harness;
use gpui_kit::{TestAppContext, px};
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
    let wrapped = ui.bounds(cx, "ft-preview-source-body");
    let panel = ui.bounds(cx, "ft-preview-card");
    assert!(
        wrapped.right() <= panel.right() + px(1.),
        "file preview source must soft-wrap within panel width: {wrapped:?} in {panel:?}"
    );
    assert!(
        wrapped.size.height > px(40.),
        "long source line must wrap vertically across multiple rows: {wrapped:?}"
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

#[gpui_kit::test]
fn preview_copy_tracks_active_markdown_and_code_without_touching_draft(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let workspace = tempfile::tempdir().unwrap();
    let markdown = "# 摘要🙂\n\n第一行  \n第二行\n\n```text\n  示例\n```\n";
    let code = "// 本地夹具\nfn main() {\n    let label = \"样例\";\n}\n";
    fs::write(workspace.path().join("notes.md"), markdown).unwrap();
    fs::write(workspace.path().join("example.rs"), code).unwrap();
    let ui = UiDriver::launch_live_workdir(cx, workspace.path());
    ui.store_update(cx, |s| {
        s.open_file_tree_preview("example.rs");
        s.open_file_tree_preview("notes.md");
    });
    let draft = "未发送草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.assert_visible(cx, "ft-preview-document");
    let copied = |cx: &mut TestAppContext| cx.read_from_clipboard().and_then(|item| item.text());

    ui.click(cx, "ft-preview-copy");
    assert_eq!(copied(cx).as_deref(), Some(markdown));
    ui.click(cx, "dock-tab-file-example.rs");
    ui.click(cx, "ft-preview-copy");
    assert_eq!(copied(cx).as_deref(), Some(code));
    ui.click(cx, "dock-tab-file-notes.md");
    ui.click(cx, "ft-preview-source");
    ui.assert_visible(cx, "ft-preview-source-body");
    ui.click(cx, "ft-preview-copy");
    assert_eq!(copied(cx).as_deref(), Some(markdown));
    assert_eq!(ui.composer_text(cx), draft);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn preview_toolbar_controls_fit_narrow_dock_at_max_font(cx: &mut TestAppContext) {
    use gpui_kit::size;
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::config::UI_FONT_SIZE_MAX;

    cx.update(|cx| cx.set_reduce_motion(true));
    let workspace = tempfile::tempdir().unwrap();
    let name = "非常长的文件名称-Long-static-html-preview-toolbar-fixture.html";
    let html = "<h1>静态预览🙂</h1>\n<p>Local test fixture</p>";
    fs::write(workspace.path().join(name), html).unwrap();
    let ui = UiDriver::launch_live_workdir(cx, workspace.path());
    cx.simulate_window_resize(ui.handle.into(), size(px(1024.), px(680.)));
    ui.store_update(cx, |s| {
        s.sidebar_open = true;
        s.set_ui_font_size(UI_FONT_SIZE_MAX);
        s.open_file_tree_preview(name);
    });
    let draft = "保留预览旁的草稿🙂";
    ui.set_composer_text(cx, draft);

    for locale in [LanguagePreference::EnUs, LanguagePreference::ZhCn] {
        ui.store_update(cx, |s| s.set_language(locale));
        for (button, body) in [
            ("ft-preview-source", "ft-preview-source-body"),
            ("ft-preview-rendered", "ft-preview-document"),
        ] {
            let toolbar = ui.bounds(cx, "ft-preview-toolbar");
            let dock = ui.bounds(cx, "ws-right-dock");
            assert!(toolbar.left() >= dock.left() && toolbar.right() <= dock.right());
            let mut previous = toolbar.left();
            for id in ["ft-preview-rendered", "ft-preview-source", "ft-mention-file", "ft-preview-copy"] {
                let control = ui.bounds(cx, id);
                assert!(control.left() >= previous && control.right() <= toolbar.right(), "{id}: {control:?} outside {toolbar:?}");
                previous = control.right();
            }
            ui.click(cx, button);
            ui.assert_visible(cx, body);
        }
    }
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn preview_attachment_source_modal_fits_short_window(cx: &mut TestAppContext) {
    use gpui_kit::size;
    use qioqio_desktop::i18n::LanguagePreference;

    cx.update(|cx| cx.set_reduce_motion(true));
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("guide.md");
    let source = (0..100)
        .map(|n| format!("Line {n}: Synthetic desktop preview sample"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, source).unwrap();
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(465.)));
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.add_composer_chip(ContextChipKind::File, "guide.md", path.to_str().unwrap());
    });
    let draft = "短窗口中的草稿🙂";
    ui.set_composer_text(cx, draft);
    let chip_id = ui.store_read(cx, |s| s.composer_chips[0].id.clone());
    ui.click(
        cx,
        gpui_kit::ElementId::Name(format!("cmp-att-{chip_id}").into()),
    );
    ui.click(cx, "att-preview-source");

    let card = ui.bounds(cx, "att-preview-modal");
    let code = ui.bounds(cx, "att-preview-code");
    assert!(ui.exists(cx, "att-preview-source-body"));
    assert!(card.top() >= px(0.) && card.bottom() <= px(465.), "{card:?}");
    assert!(code.top() > card.top() && code.bottom() < card.bottom(), "{code:?} in {card:?}");

    let close = ui.bounds(cx, "att-preview-close");
    assert!(close.top() >= card.top() && close.bottom() <= code.top());
    ui.click(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn file_preview_jumps_and_highlights_line_range_including_deep_lines(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let sol_path = dir.path().join("SwapCall.sol");
    let mut lines = Vec::with_capacity(520);
    lines.push("// SPDX-License-Identifier: UNLICENSED".to_owned());
    lines.push("pragma solidity 0.8.20;".to_owned());
    lines.push("abstract contract SwapCall {".to_owned());
    for i in 4..=520 {
        if (148..=153).contains(&i) {
            lines.push(format!("    // VULNERABLE_MSTORE_LINE_{i}: mstore(add(payload, offset), amt);"));
        } else if (460..=465).contains(&i) {
            lines.push(format!("    // DEEP_AUDIT_LINE_{i}: unchecked balance delta check;"));
        } else {
            lines.push(format!("    uint256 internal slot_{i} = {i};"));
        }
    }
    fs::write(&sol_path, lines.join("\n")).unwrap();

    let ui = UiDriver::launch_with_size(cx, gpui_kit::size(px(1280.), px(760.)));
    ui.store_update(cx, |s| {
        let pid = s.active_thread().unwrap().project_id.clone();
        if let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid) {
            proj.root_path = dir.path().to_string_lossy().into_owned();
        }
        s.open_file_tree_preview_with_lines(
            "SwapCall.sol",
            &[std::ops::RangeInclusive::new(148, 153)],
        );
    });
    // Let BaseTextView's async parser for large files finish and settle one-shot auto-scroll.
    for _ in 0..4 {
        cx.run_until_parked();
        ui.render(cx);
    }

    ui.assert_visible(cx, "ft-preview-line-badge");
    let offset_148 = ui.store_read(cx, |s| {
        s.file_tree_preview_content
            .as_deref()
            .unwrap_or_default()
            .contains("VULNERABLE_MSTORE_LINE_148")
    });
    assert!(offset_148, "loaded preview must contain line 148");

    let body_b = ui.bounds(cx, "ft-preview-source-body");
    let tb_b = ui.bounds(cx, "ft-preview-toolbar");
    let scroll_y_148 = f32::from(body_b.top() - tb_b.bottom());
    assert!(
        scroll_y_148 < -500.0,
        "preview must auto-scroll down to line 148, got top delta {scroll_y_148}, body={body_b:?}, tb={tb_b:?}"
    );

    // Jumping to a deep line beyond the default 400-line cap must expand preview bounds & scroll further.
    ui.store_update(cx, |s| {
        s.open_file_tree_preview_with_lines(
            "SwapCall.sol",
            &[std::ops::RangeInclusive::new(460, 465)],
        );
    });
    for _ in 0..4 {
        cx.run_until_parked();
        ui.render(cx);
    }

    assert!(
        ui.store_read(cx, |s| s
            .file_tree_preview_content
            .as_deref()
            .unwrap_or_default()
            .contains("DEEP_AUDIT_LINE_465")),
        "targeted deep line jump (>400) must load lines through 465"
    );
    ui.assert_visible(cx, "ft-preview-line-badge");
    let scroll_y_460 = f32::from(
        ui.bounds(cx, "ft-preview-source-body").top()
            - ui.bounds(cx, "ft-preview-toolbar").bottom(),
    );
    assert!(
        scroll_y_460 < scroll_y_148 - 1000.0,
        "jumping to line 460 must scroll much deeper than line 148 ({scroll_y_460} vs {scroll_y_148})"
    );

    // Clicking the toolbar line badge after scrolling away snaps back to the highlighted range.
    ui.scroll(cx, "ft-preview-card", 20_000.0);
    let after_manual_scroll_up = f32::from(
        ui.bounds(cx, "ft-preview-source-body").top()
            - ui.bounds(cx, "ft-preview-toolbar").bottom(),
    );
    assert!(
        after_manual_scroll_up > scroll_y_460 + 500.0,
        "manual scroll up should move viewport above line 460"
    );
    ui.click(cx, "ft-preview-line-badge");
    for _ in 0..3 {
        cx.run_until_parked();
        ui.render(cx);
    }
    let after_rejump = f32::from(
        ui.bounds(cx, "ft-preview-source-body").top()
            - ui.bounds(cx, "ft-preview-toolbar").bottom(),
    );
    assert!(
        (after_rejump - scroll_y_460).abs() < 40.0,
        "clicking line badge must snap back to line 460 (got {after_rejump} vs {scroll_y_460})"
    );

    // Re-opening without line numbers clears the highlight badge.
    ui.store_update(cx, |s| {
        s.open_file_tree_preview("SwapCall.sol");
    });
    ui.render(cx);
    ui.assert_absent(cx, "ft-preview-line-badge");
}

#[gpui_kit::test]
fn work_log_read_write_edit_files_open_in_right_dock_including_external_paths(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{
        TimelineItem, ToolKind, ToolStatus, TurnSegment, WorkLogEntry,
    };

    cx.update(|cx| cx.set_reduce_motion(true));
    let root_dir = tempfile::tempdir().unwrap();
    let workspace = root_dir.path().join("workspace");
    let external = root_dir.path().join("external_disclosures");
    fs::create_dir_all(workspace.join("pocs")).unwrap();
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::create_dir_all(&external).unwrap();

    let ext_md = external.join("optimism_asr_v5_1_0_immunefi_draft.md");
    fs::write(&ext_md, "# Optimism ASR Disclosure\n\nExternal markdown body.\n").unwrap();
    let poc_sol = workspace.join("pocs/ASRPoC.t.sol");
    fs::write(&poc_sol, "contract ASRPoC {\n    function test_poc() public {}\n}\n").unwrap();
    let anchor_sol = workspace.join("src/Anchor.sol");
    fs::write(
        &anchor_sol,
        "contract Anchor {\n    uint256 public v1;\n    uint256 public v2;\n}\n",
    )
    .unwrap();

    let ui = UiDriver::launch_live_workdir(cx, &workspace);
    let ext_md_str = ext_md.canonicalize().unwrap().to_string_lossy().into_owned();
    let anchor_abs_with_lines = format!(
        "{}:2-3",
        anchor_sol.canonicalize().unwrap().to_string_lossy()
    );

    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        s.right_dock_open = false;
        s.timelines.insert(
            tid,
            vec![TimelineItem::AssistantTurn {
                id: "t-wl-preview".to_owned(),
                model_id: "glm-5.4".to_owned(),
                agent_backend: None,
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![
                    WorkLogEntry {
                        id: "e-ext-read".to_owned(),
                        kind: ToolKind::Read,
                        title: "read".to_owned(),
                        target: ext_md_str.clone(),
                        status: ToolStatus::Success,
                        duration_ms: 12,
                        summary: String::new(),
                        detail_output: "1:abc| # Optimism ASR Disclosure".to_owned(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "e-ws-write".to_owned(),
                        kind: ToolKind::Write,
                        title: "write".to_owned(),
                        target: "pocs/ASRPoC.t.sol".to_owned(),
                        status: ToolStatus::Success,
                        duration_ms: 18,
                        summary: String::new(),
                        detail_output: "wrote pocs/ASRPoC.t.sol".to_owned(),
                        expanded: false,
                        diff_stats: Some((3, 0)),
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "e-ws-edit".to_owned(),
                        kind: ToolKind::Edit,
                        title: "edit".to_owned(),
                        target: anchor_abs_with_lines.clone(),
                        status: ToolStatus::Success,
                        duration_ms: 14,
                        summary: String::new(),
                        detail_output: "applied 1 edit".to_owned(),
                        expanded: false,
                        diff_stats: Some((1, 1)),
                        delegated_agent: None,
                    },
                ],
                work_log_collapsed: false,
                markdown: "Done.".to_owned(),
                segments: vec![TurnSegment::ToolGroup {
                    id: "grp-0".to_owned(),
                    entry_ids: vec![
                        "e-ext-read".to_owned(),
                        "e-ws-write".to_owned(),
                        "e-ws-edit".to_owned(),
                    ],
                    collapsed: false,
                }],
                is_streaming: false,
                duration_ms: 120,
                tokens_in: 100,
                tokens_out: 20,
                cached_tokens: 0,
                cost_usd: 0.0,
            }],
        );
    });

    // 1. Clicking the Read filename chip opens the external absolute Markdown file in right dock
    //    without expanding the inline card.
    ui.assert_visible(cx, "wl-open-file-t-wl-preview-e-ext-read");
    ui.click(cx, "wl-open-file-t-wl-preview-e-ext-read");
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()),
        Some(ext_md_str.clone())
    );
    assert!(
        ui.store_read(cx, |s| s
            .file_tree_preview_content
            .as_deref()
            .unwrap_or_default()
            .contains("External markdown body.")),
        "external absolute read file must load in right-dock preview"
    );
    ui.assert_visible(cx, "ft-preview-document");
    ui.assert_absent(cx, "wl-card-t-wl-preview-e-ext-read");

    // 2. Clicking the Write filename chip opens the workspace-relative file in right dock.
    ui.click(cx, "wl-open-file-t-wl-preview-e-ws-write");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()),
        Some("pocs/ASRPoC.t.sol".to_owned())
    );
    assert!(
        ui.store_read(cx, |s| s
            .file_tree_preview_content
            .as_deref()
            .unwrap_or_default()
            .contains("contract ASRPoC")),
        "workspace-relative written file must load in right-dock preview"
    );

    // 3. Clicking the Edit filename chip with workspace-absolute path + `:2-3` normalizes to
    //    workspace-relative path and highlights lines 2..=3.
    ui.click(cx, "wl-open-file-t-wl-preview-e-ws-edit");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()),
        Some("src/Anchor.sol".to_owned())
    );
    ui.assert_visible(cx, "ft-preview-line-badge");
    ui.assert_visible(cx, "ft-preview-source-body");

    // 4. Expanding a file row outside its filename chip reveals the inline card with its
    //    dedicated right-panel preview icon button, which also opens the file in the right dock.
    ui.click(cx, "wl-row-t-wl-preview-e-ws-write");
    ui.assert_visible(cx, "wl-card-t-wl-preview-e-ws-write");
    ui.assert_visible(cx, "wl-card-open-file-t-wl-preview-e-ws-write");
    ui.click(cx, "wl-card-open-file-t-wl-preview-e-ws-write");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()),
        Some("pocs/ASRPoC.t.sol".to_owned())
    );
}

#[gpui_kit::test]
fn long_bash_command_card_is_bounded_and_collapses_from_bottom_footer(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{
        TimelineItem, ToolKind, ToolStatus, TurnSegment, WorkLogEntry,
    };

    cx.update(|cx| cx.set_reduce_motion(true));
    let workspace = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, workspace.path());
    let long_cmd = (1..=30)
        .map(|i| format!("echo 'long bash heredoc line {i:02} with extra arguments'"))
        .collect::<Vec<_>>()
        .join("\n");

    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.insert(
            tid,
            vec![TimelineItem::AssistantTurn {
                id: "t-bash-long".to_owned(),
                model_id: "glm-5.4".to_owned(),
                agent_backend: None,
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![
                    WorkLogEntry {
                        id: "e-bash-1".to_owned(),
                        kind: ToolKind::Bash,
                        title: "bash_pty".to_owned(),
                        target: long_cmd.clone(),
                        status: ToolStatus::Success,
                        duration_ms: 850,
                        summary: String::new(),
                        detail_output: "ok".to_owned(),
                        expanded: true,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                    WorkLogEntry {
                        id: "e-bash-2".to_owned(),
                        kind: ToolKind::Bash,
                        title: "bash_pty".to_owned(),
                        target: "forge test -vvv".to_owned(),
                        status: ToolStatus::Running,
                        duration_ms: 0,
                        summary: String::new(),
                        detail_output: String::new(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    },
                ],
                work_log_collapsed: false,
                markdown: String::new(),
                segments: vec![TurnSegment::ToolGroup {
                    id: "grp-bash".to_owned(),
                    entry_ids: vec!["e-bash-1".to_owned(), "e-bash-2".to_owned()],
                    collapsed: false,
                }],
                is_streaming: true,
                duration_ms: 900,
                tokens_in: 100,
                tokens_out: 10,
                cached_tokens: 0,
                cost_usd: 0.0,
            }],
        );
    });

    // Long bash card renders with bounded height and a bottom collapse button.
    ui.assert_visible(cx, "wl-card-t-bash-long-e-bash-1");
    ui.assert_visible(cx, "wl-card-collapse-t-bash-long-e-bash-1");
    ui.assert_visible(cx, "wl-grp-collapse-t-bash-long-grp-bash");
    let card_h = ui.bounds(cx, "wl-card-t-bash-long-e-bash-1").size.height;
    assert!(
        card_h <= px(460.0),
        "30-line bash command card must stay bounded with internal scroll, got {card_h:?}"
    );

    // Clicking the bottom Collapse button folds the card immediately without scrolling up.
    ui.click(cx, "wl-card-collapse-t-bash-long-e-bash-1");
    ui.assert_absent(cx, "wl-card-t-bash-long-e-bash-1");

    // Clicking the bottom group collapse control folds the entire tool group.
    ui.click(cx, "wl-grp-collapse-t-bash-long-grp-bash");
    ui.assert_absent(cx, "wl-row-t-bash-long-e-bash-1");
    ui.assert_absent(cx, "wl-grp-collapse-t-bash-long-grp-bash");
}
