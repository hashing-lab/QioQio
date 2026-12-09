use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::QueuedMessage;
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::T3Palette;

use super::set_textarea_history_end;

/// Merges a queued message's text back into the composer input without discarding any draft the
/// user may have already started typing.
#[must_use]
pub(crate) fn merge_restored_prompt(existing_draft: &str, restored_text: &str) -> String {
    let draft_trimmed = existing_draft.trim();
    let restored_trimmed = restored_text.trim();
    if restored_trimmed.is_empty() {
        existing_draft.to_owned()
    } else if draft_trimmed.is_empty() {
        restored_text.to_owned()
    } else {
        format!("{restored_text}\n{existing_draft}")
    }
}

/// Renders the refined docked queue tray seated flush above the composer card.
///
/// Each queued message provides:
/// - **立即发送 / Send now** (`q-send-{id}`): interrupts any active generation quietly and sends
///   this message immediately (disabled while context compaction is in flight).
/// - **退回输入框 / Move back to composer** (`q-rm-{id}`): removes the item from the queue and
///   restores its text + attachments back into the composer textarea rather than silently deleting.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_queue_tray(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    queued: Vec<QueuedMessage>,
    compacting: bool,
    palette: &T3Palette,
    locale: Locale,
    _window: &mut Window,
    _cx: &App,
) -> impl IntoElement {
    let total = queued.len();
    let tray_bg = if palette.is_dark {
        palette.bg_surface_elevated
    } else {
        palette.bg_sidebar
    };
    let border_col = if palette.is_dark {
        palette.border_subtle
    } else {
        palette.border.opacity(0.6)
    };

    v_flex()
        .id("cmp-queue-tray")
        .mx_3()
        .rounded_t_xl()
        .bg(tray_bg)
        .border_x_1()
        .border_t_1()
        .border_color(border_col)
        .overflow_hidden()
        .test_support()
        // Compact tray header
        .child(
            h_flex()
                .px_3()
                .pt_2()
                .pb_1()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Layers)
                                .size(palette.icon(12.0))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(tr(locale, "Queued", "排队中")),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(0.5))
                                .rounded_full()
                                .bg(palette.accent_soft)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.accent)
                                .child(total.to_string()),
                        ),
                )
                .when(compacting, |hdr| {
                    hdr.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "Sends after compaction",
                                "压缩完成后自动发送",
                            )),
                    )
                }),
        )
        // Scrollable queued message rows
        .child(
            v_flex()
                .id("cmp-queue-list")
                .max_h(px(140.0))
                .overflow_y_scrollbar()
                .px_1p5()
                .pb_1p5()
                .gap_0p5()
                .children(queued.into_iter().enumerate().map(|(idx, qm)| {
                    let qid_send = qm.id.clone();
                    let qid_restore = qm.id.clone();
                    let st_send = app_state.clone();
                    let st_restore = app_state.clone();
                    let inp_restore = composer_input.clone();
                    let chip_count = qm.chips.len();
                    let full_text = qm.text.clone();
                    let show_full_tooltip = full_text.chars().count() > 64;
                    let display_text = if full_text.trim().is_empty() && chip_count > 0 {
                        tr(locale, "(Attachments only)", "（仅附件）").to_owned()
                    } else {
                        full_text.lines().collect::<Vec<_>>().join(" ")
                    };

                    h_flex()
                        .id(ElementId::Name(format!("q-row-{}", qm.id).into()))
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .rounded_lg()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        // Left order marker + truncated text + attachment badge
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(if total > 1 {
                                    div()
                                        .w(px(17.0))
                                        .h(px(17.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(palette.bg_surface)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child((idx + 1).to_string())
                                        .into_any_element()
                                } else {
                                    div()
                                        .flex_shrink_0()
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(11.5))
                                                .text_color(palette.text_muted),
                                        )
                                        .into_any_element()
                                })
                                .child(
                                    div()
                                        .id(ElementId::Name(format!("q-text-{}", qm.id).into()))
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .when(show_full_tooltip, |el| {
                                            let tip = full_text.clone();
                                            el.tooltip(move |window, cx| {
                                                Tooltip::new(tip.clone()).build(window, cx)
                                            })
                                        })
                                        .child(display_text),
                                )
                                .when(chip_count > 0, |row| {
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded_sm()
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .items_center()
                                            .gap_0p5()
                                            .child(
                                                Icon::new(LucideIcon::File)
                                                    .size(palette.icon(10.5))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(chip_count.to_string()),
                                            ),
                                    )
                                }),
                        )
                        // Right compact action group: [立即发送] [× 退回输入框]
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .id(ElementId::Name(format!("q-send-{}", qm.id).into()))
                                        .h(px(22.0))
                                        .px_2()
                                        .rounded_md()
                                        .items_center()
                                        .gap_1()
                                        .bg(palette.bg_surface)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(if compacting {
                                            palette.text_muted
                                        } else {
                                            palette.text_secondary
                                        })
                                        .when(compacting, |el| el.opacity(0.55))
                                        .when(!compacting, |el| {
                                            el.cursor_pointer().hover(|s| {
                                                s.bg(palette.accent_soft)
                                                    .border_color(palette.accent.opacity(0.45))
                                                    .text_color(palette.accent)
                                            })
                                        })
                                        .tooltip(move |window, cx| {
                                            let msg = if compacting {
                                                tr(
                                                    locale,
                                                    "Waiting for context compaction to finish",
                                                    "等待上下文压缩完成后再发送",
                                                )
                                            } else {
                                                tr(
                                                    locale,
                                                    "Interrupt current turn and send now",
                                                    "中断当前生成并立即发送",
                                                )
                                            };
                                            Tooltip::new(msg).build(window, cx)
                                        })
                                        .when(!compacting, |el| {
                                            el.on_click(move |_, _, cx| {
                                                let id = qid_send.clone();
                                                st_send.update(cx, |s, cx| {
                                                    s.send_queued_message_now(id, cx);
                                                });
                                            })
                                        })
                                        .child(
                                            Icon::new(LucideIcon::ArrowUp)
                                                .size(palette.icon(11.0))
                                                .text_color(if compacting {
                                                    palette.text_muted
                                                } else {
                                                    palette.accent
                                                }),
                                        )
                                        .child(tr(locale, "Send now", "立即发送"))
                                        .test_support(),
                                )
                                .child(
                                    h_flex()
                                        .id(ElementId::Name(format!("q-rm-{}", qm.id).into()))
                                        .cursor_pointer()
                                        .size(px(22.0))
                                        .rounded_md()
                                        .items_center()
                                        .justify_center()
                                        .text_color(palette.text_muted)
                                        .hover(|s| {
                                            s.bg(palette.bg_surface)
                                                .text_color(palette.text_primary)
                                        })
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tr(
                                                locale,
                                                "Move back to composer",
                                                "移回输入框编辑",
                                            ))
                                            .build(window, cx)
                                        })
                                        .on_click(move |_, window, cx| {
                                            let id = qid_restore.clone();
                                            let taken = st_restore.update(cx, |s, cx| {
                                                let item = s.store.take_queued_message(&id);
                                                if let Some(ref qm) = item {
                                                    s.store.restore_queued_chips(qm.chips.clone());
                                                }
                                                cx.notify();
                                                item
                                            });
                                            if let Some(qm) = taken {
                                                let current =
                                                    inp_restore.read(cx).value().to_string();
                                                let merged =
                                                    merge_restored_prompt(&current, &qm.text);
                                                inp_restore.update(cx, |inp, cx| {
                                                    set_textarea_history_end(
                                                        inp, merged, window, cx,
                                                    );
                                                    inp.focus_handle(cx).focus(window, cx);
                                                });
                                            }
                                        })
                                        .child(
                                            Icon::new(LucideIcon::X)
                                                .size(palette.icon(12.5))
                                                .text_color(palette.text_muted),
                                        )
                                        .test_support(),
                                ),
                        )
                        .test_support()
                })),
        )
}
