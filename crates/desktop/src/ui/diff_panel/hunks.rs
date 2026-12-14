//! Unified and split presentation of the selected file's diff hunks.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, h_flex, v_flex};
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
use crate::ui::controls::{ControlSize, ControlTone, action_button};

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

            v_flex()
                .rounded_lg()
                .bg(palette.bg_code)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1()
                        .items_center()
                        .justify_between()
                        .bg(palette.bg_surface)
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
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
                                    action_button(
                                        ElementId::Name(
                                            format!("hunk-copy-{}-{}", file.id, hunk.id).into(),
                                        ),
                                        t(locale, UiText::ActionCopy),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Copy))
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
                                            tr(locale, "Unstage Hunk", "取消暂存块")
                                        } else {
                                            tr(locale, "Stage Hunk", "暂存代码块")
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
                        v_flex().py_1().children(hunk.lines.iter().enumerate().map(|(line_idx, line)| {
                            let (bg, sign, sign_color) = match line.kind {
                                DiffLineKind::Added => {
                                    (palette.diff_add_bg, "+", palette.diff_add_fg)
                                }
                                DiffLineKind::Removed => {
                                    (palette.diff_del_bg, "-", palette.diff_del_fg)
                                }
                                DiffLineKind::Context => {
                                    (gpui_kit::transparent_black(), " ", palette.text_muted)
                                }
                            };
                            let tokens = highlighter
                                .highlight(&file.language, &line.content)
                                .into_iter()
                                .next()
                                .map(|l| l.tokens)
                                .unwrap_or_default();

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
                                .gap_2()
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
                                        .w(px(36.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_color(palette.code_theme.line_number)
                                        .child(
                                            line.old_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(36.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_color(palette.code_theme.line_number)
                                        .child(
                                            line.new_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(10.0))
                                        .flex_shrink_0()
                                        .text_color(sign_color)
                                        .child(sign),
                                )
                                .child(h_flex().flex_1().overflow_hidden().children(
                                    tokens.into_iter().map(|tok| {
                                        div()
                                            .text_color(palette.syntax_color(tok.scope))
                                            .child(tok.text)
                                    }),
                                ))
                        }))
                    }
                    DiffViewMode::Split => {
                        v_flex().py_1().children(hunk.lines.iter().map(|line| {
                            let tokens = highlighter
                                .highlight(&file.language, &line.content)
                                .into_iter()
                                .next()
                                .map(|l| l.tokens)
                                .unwrap_or_default();
                            let left_bg = if line.kind == DiffLineKind::Removed {
                                palette.diff_del_bg
                            } else {
                                gpui_kit::transparent_black()
                            };
                            let right_bg = if line.kind == DiffLineKind::Added {
                                palette.diff_add_bg
                            } else {
                                gpui_kit::transparent_black()
                            };
                            let show_left = line.kind != DiffLineKind::Added;
                            let show_right = line.kind != DiffLineKind::Removed;

                            h_flex()
                                .w_full()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fs(11.0))
                                .line_height(gpui_kit::relative(1.55))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .px_2()
                                        .gap_1p5()
                                        .bg(left_bg)
                                        .border_r_1()
                                        .border_color(palette.border_subtle)
                                        .child(
                                            div()
                                                .w(px(22.0))
                                                .text_right()
                                                .text_color(palette.code_theme.line_number)
                                                .child(
                                                    line.old_line
                                                        .map(|n| n.to_string())
                                                        .unwrap_or_default(),
                                                ),
                                        )
                                        .child(if show_left {
                                            h_flex().overflow_hidden().children(
                                                tokens.clone().into_iter().map(|tok| {
                                                    div()
                                                        .text_color(palette.syntax_color(tok.scope))
                                                        .child(tok.text)
                                                }),
                                            )
                                        } else {
                                            div()
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .px_2()
                                        .gap_1p5()
                                        .bg(right_bg)
                                        .child(
                                            div()
                                                .w(px(22.0))
                                                .text_right()
                                                .text_color(palette.code_theme.line_number)
                                                .child(
                                                    line.new_line
                                                        .map(|n| n.to_string())
                                                        .unwrap_or_default(),
                                                ),
                                        )
                                        .child(if show_right {
                                            h_flex().overflow_hidden().children(
                                                tokens.into_iter().map(|tok| {
                                                    div()
                                                        .text_color(palette.syntax_color(tok.scope))
                                                        .child(tok.text)
                                                }),
                                            )
                                        } else {
                                            div()
                                        }),
                                )
                        }))
                    }
                })
        }))
}
