use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::base::input::Position;
use crate::ui::context_menu::{
    ContextMenuBuilder, open_context_menu, with_input_edit_context_menu,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    DiffFile, DiffLineKind, DiffScope, DiffViewMode, FileChangeStatus, ToastLevel,
};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{AppState, app_state::ReviewLineAnchor};
use crate::theme::DesktopPalette;
use crate::ui::preview_scroll::code_viewport;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
};

pub fn render_diff_panel(
    app_state: &Entity<AppState>,
    filter_input: &Entity<InputState>,
    review_note: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let branch_name = store
        .git_branches
        .first()
        .cloned()
        .or_else(|| {
            store
                .active_thread()
                .map(|t| t.workspace_strategy.short_badge_for(locale))
        })
        .unwrap_or_else(|| "main".to_owned());
    let all_files = store.active_diffs().to_vec();
    let scope = store.diff_scope.clone();
    let mode = store.diff_view_mode;
    let filter_q = store.diff_filter.trim().to_ascii_lowercase();
    let selected_id = store.selected_diff_file_id.clone();
    let highlighter = store.highlighter.clone();

    let latest_checkpoint = all_files.iter().filter_map(|f| f.checkpoint_turn).max();
    let mut scoped_files = all_files;
    if let DiffScope::Checkpoint(turn) = scope {
        scoped_files.retain(|f| f.checkpoint_turn == Some(turn));
    }
    let has_scoped_files = !scoped_files.is_empty();
    if !filter_q.is_empty() {
        scoped_files.retain(|f| f.path.to_ascii_lowercase().contains(&filter_q));
    }
    let visible_files = scoped_files;
    let (empty_title, empty_sub) = if has_scoped_files && !filter_q.is_empty() {
        (
            tr(locale, "No matching files", "没有匹配的文件"),
            tr(locale, "Try a different file name or clear the filter.", "换个文件名，或清空筛选。"),
        )
    } else if matches!(scope, DiffScope::Checkpoint(_)) {
        (
            tr(locale, "No file diff recorded for this checkpoint", "此检查点没有可用的文件差异"),
            tr(locale, "Switch the scope to see working tree changes.", "切换范围可查看工作区改动。"),
        )
    } else {
        (t(locale, UiText::DiffEmptyTitle), t(locale, UiText::DiffEmptySub))
    };

    let active_file = selected_id
        .as_deref()
        .and_then(|id| visible_files.iter().find(|f| f.id == id))
        .or_else(|| visible_files.first())
        .cloned();

    let total_add: usize = visible_files.iter().map(|f| f.added).sum();
    let total_del: usize = visible_files.iter().map(|f| f.removed).sum();

    let st_mode_seg = app_state.clone();
    let st_scope = app_state.clone();
    let st_refresh = app_state.clone();
    let st_git = app_state.clone();
    let st_branch = app_state.clone();

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .bg(palette.bg_canvas)
        // Diff Toolbar (two compact rows so narrow dock widths never overlap diffstat/actions)
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .px_3()
                .pt_1p5()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .overflow_hidden()
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .child(
                                            action_button(
                                                "diff-branch-btn",
                                                branch_name,
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .min_w_0()
                                            .max_w_full()
                                            .overflow_hidden()
                                            .icon(Icon::new(LucideIcon::GitBranch))
                                            .on_click(move |_, _, cx| {
                                                st_branch.update(cx, |s, cx| {
                                                    s.store.git_modal_open = true;
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                                .child(
                                    action_button(
                                        "diff-scope-cycle",
                                        scope.label_for(locale),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .flex_shrink_0()
                                    .on_click(move |_, _, cx| {
                                        st_scope.update(cx, |s, cx| {
                                            s.store.diff_scope = match s.store.diff_scope {
                                                DiffScope::Uncommitted => latest_checkpoint
                                                    .map(DiffScope::Checkpoint)
                                                    .unwrap_or(DiffScope::BranchVsMain),
                                                DiffScope::Checkpoint(_) => DiffScope::BranchVsMain,
                                                DiffScope::BranchVsMain => DiffScope::Uncommitted,
                                            };
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                        .child(
                            h_flex()
                                .id("diff-toolbar-stat")
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .text_size(palette.fs(11.0))
                                .child(
                                    div()
                                        .text_color(palette.diff_add_fg)
                                        .child(format!("+{total_add}")),
                                )
                                .child(
                                    div()
                                        .text_color(palette.diff_del_fg)
                                        .child(format!("-{total_del}")),
                                )
                                .test_support(),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(segmented_control(
                            "diff-mode-seg",
                            vec![
                                SegmentedOption {
                                    id: ElementId::Name("diff-mode-unified".into()),
                                    label: tr(locale, "Unified", "单栏").into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("diff-mode-split".into()),
                                    label: tr(locale, "Split", "双栏").into(),
                                    icon: None,
                                },
                            ],
                            usize::from(mode == DiffViewMode::Split),
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                let next_mode = if idx == 0 {
                                    DiffViewMode::Unified
                                } else {
                                    DiffViewMode::Split
                                };
                                st_mode_seg.update(cx, |s, cx| {
                                    s.store.diff_view_mode = next_mode;
                                    cx.notify();
                                });
                            },
                        ))
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    icon_button(
                                        "diff-refresh-btn",
                                        LucideIcon::RefreshCw,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(t(locale, UiText::DiffRefreshTooltip))
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, |s, cx| {
                                            s.refresh_live_git_diff(cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "diff-commit-btn",
                                        t(locale, UiText::DiffCommitBtn),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_git.update(cx, |s, cx| {
                                            s.store.git_modal_open = true;
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                ),
        )
        // Diff Filter Row
        .child(
            div()
                .id("diff-filter-row")
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(with_input_edit_context_menu(
                    Input::new(filter_input).small(),
                    filter_input,
                    app_state,
                ))
                .test_support(),
        )
        // Changed Files List
        .when(!visible_files.is_empty(), |col| {
            col.child(
                v_flex()
                    .px_2()
                    .py_1()
                    .gap_0p5()
                    .h(palette.fs(30.) * visible_files.len().min(4) as f32 + px(8.))
                    .flex_shrink_0()
                    .overflow_y_scrollbar()
                    .id("diff-changed-files")
                    .children(visible_files.iter().map(|file| {
                    let is_sel = active_file.as_ref().is_some_and(|af| af.id == file.id);
                    let fid_sel = file.id.clone();
                    let fid_stage = file.id.clone();
                    let fid_ctx_stage = file.id.clone();
                    let path_copy = file.path.clone();
                    let is_staged = file.staged;
                    let st_sel = app_state.clone();
                    let st_stage = app_state.clone();
                    let st_ctx = app_state.clone();
                    let badge_color = match file.status {
                        FileChangeStatus::Modified => palette.warning,
                        FileChangeStatus::Added => palette.success,
                        FileChangeStatus::Deleted => palette.danger,
                        FileChangeStatus::Renamed => palette.purple,
                    };

                    h_flex()
                        .id(ElementId::Name(format!("df-item-{}", file.id).into()))
                        .cursor_pointer()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .min_w_0()
                        .flex_shrink_0()
                        .bg(if is_sel && visible_files.len() > 1 {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            let id = fid_sel.clone();
                            st_sel.update(cx, |s, cx| {
                                s.store.selected_diff_file_id = Some(id);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .text_color(badge_color)
                                        .child(file.status.badge()),
                                )
                                .child(crate::ui::file_icons::render_file_type_icon(
                                    &file.path,
                                    palette.icon(13.0),
                                    palette,
                                ))
                                .child(
                                    crate::ui::controls::inline_label(
                                        file.path.clone(),
                                        palette.fonts.xs,
                                        palette,
                                    )
                                    .text_color(palette.text_primary)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .min_w_0()
                                    .truncate(),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.diff_add_fg)
                                        .child(format!("+{}", file.added)),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.diff_del_fg)
                                        .child(format!("-{}", file.removed)),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name(format!("df-stg-{}", file.id).into()))
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .hover(|style| style.bg(palette.bg_row_active))
                                        .text_size(palette.fs(10.0))
                                        .text_color(if file.staged {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        })
                                        .on_click(move |_, _, cx| {
                                            let id = fid_stage.clone();
                                            st_stage.update(cx, |s, cx| {
                                                s.toggle_diff_file_staged_live(id, cx);
                                            });
                                        })
                                        .child(if file.staged {
                                            t(locale, UiText::DiffStaged)
                                        } else {
                                            t(locale, UiText::DiffStage)
                                        }),
                                ),
                        )
                        .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            let st_s = st_ctx.clone();
                            let st_c = st_ctx.clone();
                            let st_r = st_ctx.clone();
                            let fid = fid_ctx_stage.clone();
                            let p_copy = path_copy.clone();
                            let menu = ContextMenuBuilder::new("diff-file-menu")
                                .item(
                                    "diff-stage",
                                    if is_staged {
                                        tr(locale, "Unstage", "取消暂存")
                                    } else {
                                        tr(locale, "Stage", "暂存")
                                    },
                                    Some(LucideIcon::Check),
                                    move |_, cx| {
                                        let id = fid.clone();
                                        st_s.update(cx, |s, cx| {
                                            s.toggle_diff_file_staged_live(id, cx);
                                        });
                                    },
                                )
                                .item(
                                    "diff-copy-path",
                                    tr(locale, "Copy path", "复制路径"),
                                    Some(LucideIcon::Copy),
                                    move |_, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            p_copy.clone(),
                                        ));
                                        st_c.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied file path", "已复制文件路径"),
                                                Some(p_copy.clone()),
                                            );
                                            cx.notify();
                                        });
                                    },
                                )
                                .separator()
                                .item(
                                    "diff-refresh",
                                    tr(locale, "Refresh", "刷新"),
                                    Some(LucideIcon::RefreshCw),
                                    move |_, cx| {
                                        st_r.update(cx, |s, cx| {
                                            s.refresh_live_git_diff(cx);
                                        });
                                    },
                                );
                            open_context_menu(&st_ctx, ev.position, menu, window, cx);
                        })
                        .test_support()
                })),
            )
        })
        .when_some(store.review_line.as_ref().filter(|anchor| anchor.is_current(store)), |panel, anchor| {
            panel.child(render_review_note(app_state, review_note, composer_input, anchor, locale, palette))
        })
        // Hunk Diff Viewport or Codex Empty State
        .child(match active_file {
            Some(file) => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .min_w_0()
                .gap_2()
                .overflow_y_scrollbar()
                .id("diff-hunks-scroll")
                .child(render_diff_file_hunks(
                    app_state,
                    &file,
                    review_note,
                    store.active_thread_id.as_deref(),
                    &scope,
                    mode,
                    &highlighter,
                    locale,
                    palette,
                ))
                .into_any_element(),
            None => v_flex()
                .id("diff-empty-state")
                .flex_1()
                .min_h_0()
                .w_full()
                .px_6()
                .py_12()
                .gap_2()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(36.0))
                        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(LucideIcon::FileDiff)
                                .size(palette.icon(17.0))
                                .text_color(palette.text_muted),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .text_center()
                        .child(empty_title),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .text_center()
                        .child(empty_sub),
                )
                .test_support()
                .into_any_element(),
        })
}

fn render_diff_file_hunks(
    app_state: &Entity<AppState>,
    file: &DiffFile,
    review_note: &Entity<InputState>,
    thread_id: Option<&str>,
    scope: &DiffScope,
    mode: DiffViewMode,
    highlighter: &SyntaxHighlighter,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    v_flex()
        .gap_3()
        .children(file.hunks.iter().map(|hunk| {
            let fid = file.id.clone();
            let hid = hunk.id.clone();
            let st_hunk = app_state.clone();
            let st_hunk_cp = app_state.clone();
            let hunk_copy_text = hunk
                .lines
                .iter()
                .map(|l| match l.kind {
                    DiffLineKind::Added => format!("+{}", l.content),
                    DiffLineKind::Removed => format!("-{}", l.content),
                    DiffLineKind::Context => format!(" {}", l.content),
                })
                .collect::<Vec<_>>()
                .join("\n");
            let hunk_ctx_text = hunk_copy_text.clone();

            let view_id = format!("diff-code-{}-{}", file.id, hunk.id);
            let code_line = |line: &crate::domain::DiffLine| {
                let highlights = highlighter.highlight_byte_ranges(&file.language, &line.content)
                    .into_iter().map(|(range, scope)| {
                        (range, gpui_kit::HighlightStyle {
                            color: Some(palette.syntax_color(scope)),
                            ..Default::default()
                        })
                    });
                gpui_kit::StyledText::new(line.content.clone()).with_highlights(highlights)
            };
            v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .bg(palette.code_theme.bg)
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1()
                        .items_center()
                        .justify_between()
                        .bg(palette.bg_sidebar)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(hunk.header.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    icon_button(
                                        ElementId::Name(
                                            format!("hunk-copy-{}-{}", file.id, hunk.id).into(),
                                        ),
                                        LucideIcon::Copy,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(t(locale, UiText::ActionCopy))
                                    .accessibility_label(t(locale, UiText::ActionCopy))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            hunk_copy_text.clone(),
                                        ));
                                        st_hunk_cp.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied diff hunk", "已复制代码差异块"),
                                                None,
                                            );
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("hunk-stg-{}-{}", file.id, hunk.id).into(),
                                        ),
                                        if hunk.staged {
                                            tr(locale, "Unstage", "取消暂存")
                                        } else {
                                            tr(locale, "Stage", "暂存")
                                        },
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let f = fid.clone();
                                        let h = hid.clone();
                                        st_hunk.update(cx, |s, cx| {
                                            s.toggle_hunk_staged_live(f, h, cx);
                                        });
                                    }),
                                ),
                        ),
                )
                .child(match mode {
                    DiffViewMode::Unified => {
                        code_viewport(ElementId::Name(format!("{view_id}-unified").into()), palette, false,
                            v_flex().min_w_full().flex_none().pb_3().pt_1()
                            .children(hunk.lines.iter().enumerate().map(|(line_idx, line)| {
                            let (bg, sign, sign_color) = match line.kind {
                                DiffLineKind::Added => {
                                    (palette.diff_add_bg.opacity(0.78), "+", palette.diff_add_fg)
                                }
                                DiffLineKind::Removed => {
                                    (palette.diff_del_bg.opacity(0.78), "-", palette.diff_del_fg)
                                }
                                DiffLineKind::Context => {
                                    (gpui_kit::transparent_black(), " ", palette.text_muted)
                                }
                            };
                            let st_line_cp = app_state.clone();
                            let line_copy = line.content.clone();
                            let hunk_ctx = hunk_ctx_text.clone();
                            let review_note = review_note.clone();
                            let anchor = thread_id.map(|thread_id| ReviewLineAnchor {
                                thread_id: thread_id.to_owned(), scope: scope.clone(),
                                file: file.id.clone(), hunk: hunk.id.clone(), path: file.path.clone(), line: line.clone(),
                            });
                            h_flex()
                                .id(ElementId::Name(
                                    format!(
                                        "diff-uline-{}-{}-{line_idx}",
                                        file.id,
                                        hunk.id,
                                    )
                                    .into(),
                                ))
                                .px_2()
                                .py(px(1.0))
                                .gap_1()
                                .whitespace_nowrap().flex_shrink_0().bg(bg)
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fs(11.5))
                                .line_height(gpui_kit::relative(1.55))
                                .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                                    cx.stop_propagation();
                                    let l_txt = line_copy.clone();
                                    let h_txt = hunk_ctx.clone();
                                    let st_l = st_line_cp.clone();
                                    let st_h = st_line_cp.clone();
                                    let menu = ContextMenuBuilder::new("diff-hunk-menu")
                                        .item(
                                            "diff-copy-line",
                                            tr(locale, "Copy line", "复制行"),
                                            Some(LucideIcon::Copy),
                                            move |_, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    l_txt.clone(),
                                                ));
                                                st_l.update(cx, |s, cx| {
                                                    s.store.push_toast(
                                                        ToastLevel::Info,
                                                        tr(locale, "Copied line", "已复制代码行"),
                                                        None,
                                                    );
                                                    cx.notify();
                                                });
                                            },
                                        )
                                        .item(
                                            "diff-copy-hunk",
                                            tr(locale, "Copy hunk", "复制差异块"),
                                            Some(LucideIcon::Files),
                                            move |_, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    h_txt.clone(),
                                                ));
                                                st_h.update(cx, |s, cx| {
                                                    s.store.push_toast(
                                                        ToastLevel::Info,
                                                        tr(
                                                            locale,
                                                            "Copied diff hunk",
                                                            "已复制代码差异块",
                                                        ),
                                                        None,
                                                    );
                                                    cx.notify();
                                                });
                                            },
                                        );
                                    let menu = if let Some(anchor) = anchor.clone()
                                        && anchor.is_current(&st_line_cp.read(cx).store)
                                    {
                                        let state = st_line_cp.clone();
                                        let input = review_note.clone();
                                        menu.separator().item(
                                            "diff-review-line", tr(locale, "Comment on this line…", "评论此行…"), None,
                                            move |window, cx| {
                                                if !anchor.is_current(&state.read(cx).store) { return; }
                                                input.update(cx, |i, cx| i.set_value("", window, cx));
                                                state.update(cx, |s, cx| {
                                                    s.store.review_line = Some(anchor.clone());
                                                    cx.notify();
                                                });
                                            },
                                        )
                                    } else { menu };
                                    open_context_menu(&st_line_cp, ev.position, menu, window, cx);
                                })
                                .test_support()
                                .child(
                                    div()
                                        .w(palette.fs(23.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_color(palette.text_muted)
                                        .child(
                                            line.old_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(palette.fs(23.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_color(palette.text_muted)
                                        .child(
                                            line.new_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(palette.fs(16.0)).pl_1()
                                        .flex_shrink_0()
                                        .text_color(sign_color)
                                        .child(sign),
                                )
                                .child(div().flex_shrink_0().child(code_line(line)))
                        }))).into_any_element()
                    }
                    DiffViewMode::Split => {
                        // One independent horizontal viewport per side; each logical line
                        // reserves the same height on both sides, including blank cells.
                        h_flex().w_full().min_w_0().items_start().children(
                            [false, true].into_iter().map(|right| {
                                let side = if right { "new" } else { "old" };
                                div().flex_1().min_w_0()
                                    .when(right, |v| v.border_l_1().border_color(palette.border_subtle))
                                    .child(code_viewport(ElementId::Name(format!("{view_id}-{side}").into()), palette, false,
                                        v_flex().min_w_full().flex_none().pt_1().pb_3()
                                    .children(hunk.lines.iter().enumerate().map(|(index, line)| {
                                        let visible = !matches!((right, line.kind),
                                            (false, DiffLineKind::Added) | (true, DiffLineKind::Removed));
                                        let number = if right { line.new_line } else { line.old_line };
                                        let bg = match (right, line.kind) {
                                            (true, DiffLineKind::Added) => palette.diff_add_bg.opacity(0.78),
                                            (false, DiffLineKind::Removed) => palette.diff_del_bg.opacity(0.78),
                                            _ => gpui_kit::transparent_black(),
                                        };
                                        h_flex()
                                            .id(ElementId::Name(format!("{view_id}-{side}-{index}").into()))
                                            .test_support()
                                            .h(palette.fs(20.0)).flex_shrink_0()
                                            .font_family(palette.mono_font_family)
                                            .text_size(palette.fs(11.5)).whitespace_nowrap()
                                            .bg(bg).px_2().gap_1p5()
                                            .child(div().w(palette.fs(23.)).text_right().flex_shrink_0()
                                                .text_color(palette.text_muted)
                                                .child(number.map(|n| n.to_string()).unwrap_or_default()))
                                            .when(visible, |row| row.child(div().flex_shrink_0().child(code_line(line))))
                                    }))))
                            })
                        ).into_any_element()
                    }
                })
        }))
}

fn render_review_note(
    app: &Entity<AppState>, note: &Entity<InputState>, composer: &Entity<TextareaState>,
    anchor: &ReviewLineAnchor, locale: Locale, palette: &DesktopPalette,
) -> impl IntoElement {
    let cancel = app.clone();
    let app = app.clone();
    let note_for_save = note.clone();
    let composer = composer.clone();
    let anchor = anchor.clone();
    let line_label = anchor.line.new_line.map(|line| format!("L{line}"))
        .or_else(|| anchor.line.old_line.map(|line| format!("old L{line}")))
        .unwrap_or_else(|| "—".into());
    v_flex().id("diff-review-note").w_full().gap_2().p_3()
        .border_b_1().border_color(palette.border_subtle)
        .child(div().truncate().text_size(palette.fonts.sm)
            .child(format!("{}: {line_label}", anchor.path)))
        .child(Input::new(note).cleanable(false))
        .child(h_flex().justify_end().gap_2()
            .child(action_button("diff-review-cancel", tr(locale, "Cancel", "取消"),
                ControlTone::Ghost, ControlSize::Compact, palette)
                .on_click(move |_, _, cx| cancel.update(cx, |s, cx| {
                    s.store.review_line = None;
                    cx.notify();
                })))
            .child(action_button("diff-review-draft", tr(locale, "Add to draft", "加入对话草稿"),
                ControlTone::Primary, ControlSize::Compact, palette)
                .on_click(move |_, window, cx| {
                    if !anchor.is_current(&app.read(cx).store) { return; }
                    let value = note_for_save.read(cx).value();
                    let body: String = value.trim().chars().take(1024).collect();
                    if body.is_empty() { return; }
                    let comment = format!("{} {}:{line_label}\n{body}",
                        tr(locale, "Review feedback for", "审阅意见："), anchor.path);
                    composer.update(cx, |input, cx| {
                        let draft = input.value().to_string();
                        let mut lines = draft.split('\n');
                        let mut last = lines.next().unwrap_or_default();
                        let mut row = 0u32;
                        for line in lines { row += 1; last = line; }
                        input.set_cursor_position(Position::new(row, last.encode_utf16().count() as u32), window, cx);
                        input.insert(if draft.is_empty() { comment } else { format!("\n\n{comment}") }, window, cx);
                    });
                    app.update(cx, |s, cx| {
                        s.store.review_line = None;
                        s.store.diff_review_expanded = false;
                        cx.notify();
                    });
                })))
        .test_support()
}
