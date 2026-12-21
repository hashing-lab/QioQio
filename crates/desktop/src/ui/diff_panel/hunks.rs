//! Unified and split presentation of the selected file's diff hunks.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::domain::{DiffFile, DiffLineKind, DiffScope, DiffViewMode, ToastLevel};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::syntax::SyntaxHighlighter;
use crate::state::{AppState, app_state::ReviewLineAnchor};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_diff_file_hunks(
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
        .w_full()
        .min_w_0()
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
                    DiffViewMode::Unified => v_flex()
                        .id(ElementId::Name(format!("{view_id}-unified").into()))
                        .w_full()
                        .min_w_0()
                        .py_1()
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
                                .w_full()
                                .min_w_0()
                                .min_h(palette.fs(18.0))
                                .items_start()
                                .px_2()
                                .py(px(1.0))
                                .gap_1()
                                .bg(bg)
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
                                        .whitespace_nowrap()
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
                                        .whitespace_nowrap()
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
                                        .w(palette.fs(16.0))
                                        .pl_1()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_color(sign_color)
                                        .child(sign),
                                )
                                .child(div().flex_1().min_w_0().child(code_line(line)))
                        }))
                        .into_any_element(),
                    DiffViewMode::Split => {
                        // Render paired rows so soft-wrapped code keeps both sides vertically aligned.
                        v_flex()
                            .id(ElementId::Name(format!("{view_id}-split").into()))
                            .w_full()
                            .min_w_0()
                            .py_1()
                            .children(hunk.lines.iter().enumerate().map(|(index, line)| {
                                h_flex().w_full().min_w_0().items_stretch().children(
                                    [false, true].into_iter().map(|right| {
                                        let side = if right { "new" } else { "old" };
                                        let visible = !matches!(
                                            (right, line.kind),
                                            (false, DiffLineKind::Added)
                                                | (true, DiffLineKind::Removed)
                                        );
                                        let number = if right {
                                            line.new_line
                                        } else {
                                            line.old_line
                                        };
                                        let bg = match (right, line.kind) {
                                            (true, DiffLineKind::Added) => {
                                                palette.diff_add_bg.opacity(0.78)
                                            }
                                            (false, DiffLineKind::Removed) => {
                                                palette.diff_del_bg.opacity(0.78)
                                            }
                                            _ => gpui_kit::transparent_black(),
                                        };
                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("{view_id}-{side}-{index}").into(),
                                            ))
                                            .test_support()
                                            .flex_1()
                                            .min_w_0()
                                            .min_h(palette.fs(20.0))
                                            .items_start()
                                            .when(right, |v| {
                                                v.border_l_1().border_color(palette.border_subtle)
                                            })
                                            .font_family(palette.mono_font_family)
                                            .text_size(palette.fs(11.5))
                                            .line_height(gpui_kit::relative(1.55))
                                            .bg(bg)
                                            .px_2()
                                            .py(px(1.0))
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(palette.fs(23.0))
                                                    .text_right()
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_color(palette.text_muted)
                                                    .child(
                                                        number
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .when(visible, |row| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .child(code_line(line)),
                                                )
                                            })
                                    }),
                                )
                            }))
                            .into_any_element()
                    }
                })
        }))
}
