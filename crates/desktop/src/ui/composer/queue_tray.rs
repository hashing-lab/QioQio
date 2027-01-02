use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::QueuedMessage;
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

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
/// - **纠偏 / Steer** (`q-steer-{id}`, Native runtime while active): injects the queued message
///   mid-turn without cancelling the active run or subagents.
/// - **打断发送 / Interrupt & Send** (or **立即发送 / Send now** when idle) (`q-send-{id}`):
///   interrupts any active generation quietly and sends this message immediately (disabled while
///   context compaction is in flight).
/// - **退回输入框 / Return to composer** (`q-rm-{id}`): removes the item from the queue and
///   restores its text + attachments back into the composer textarea rather than silently deleting.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_queue_tray(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    queued: Vec<QueuedMessage>,
    compacting: bool,
    palette: &DesktopPalette,
    locale: Locale,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let total = queued.len();
    let (generating, supports_mid_run_steer) = {
        let store = &app_state.read(cx).store;
        let active = store.active_thread();
        let generating = active.is_some_and(|thread| thread.status.is_active_work());
        let backend = active
            .map(|thread| thread.agent_backend)
            .unwrap_or(store.active_agent_backend);
        (generating, backend == AgentBackend::Native)
    };
    let steer_btn_label = tr(locale, "Steer", "纠偏");
    let steer_tip = tr(
        locale,
        "Inject steering mid-turn without cancelling active run or subagents (Native runtime)",
        "向运行中回合无损插入纠偏指令，不中断当前任务与子代理（Native 运行时）",
    );
    let send_btn_label = if generating {
        tr(locale, "Interrupt and send", "打断发送")
    } else {
        tr(locale, "Send now", "立即发送")
    };
    let send_label = if compacting {
        tr(
            locale,
            "Waiting for context compaction to finish",
            "等待上下文压缩完成后再发送",
        )
    } else if generating {
        tr(
            locale,
            "Interrupt current turn and send now",
            "立即打断当前运行中的回合，并立刻发出这条消息",
        )
    } else {
        tr(locale, "Send now", "立即发送")
    };
    let restore_label = tr(locale, "Return to composer", "退回输入框");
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

    let list_max_h = 140.0 * (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);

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
                            crate::ui::controls::inline_label(
                                tr(locale, "Queued", "排队中"),
                                palette.fonts.micro,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary),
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
                .max_h(px(list_max_h))
                .overflow_y_scrollbar()
                .px_1p5()
                .pb_1p5()
                .gap_0p5()
                .children(queued.into_iter().enumerate().map(|(idx, qm)| {
                    let qid_steer = qm.id.clone();
                    let qid_send = qm.id.clone();
                    let qid_restore = qm.id.clone();
                    let st_steer = app_state.clone();
                    let st_send = app_state.clone();
                    let st_restore = app_state.clone();
                    let inp_restore = composer_input.clone();
                    let chip_count = qm.chips.len();
                    let is_scheduled = qm.schedule_id.is_some();
                    let parsed_schedule = is_scheduled
                        .then(|| crate::domain::parse_scheduled_trigger_prompt(&qm.text))
                        .flatten();
                    let full_text = parsed_schedule
                        .as_ref()
                        .map(|p| format!("{} — {}", p.title, p.body))
                        .unwrap_or_else(|| qm.text.clone());
                    let can_steer_item = generating
                        && !compacting
                        && !is_scheduled
                        && supports_mid_run_steer
                        && !full_text.trim().is_empty();
                    let show_full_tooltip = full_text.chars().count() > 28;
                    let display_text = if let Some(ref sched) = parsed_schedule {
                        sched.title.clone()
                    } else if full_text.trim().is_empty() && chip_count > 0 {
                        tr(locale, "(Attachments only)", "（仅附件）").to_owned()
                    } else {
                        full_text.lines().collect::<Vec<_>>().join(" ")
                    };
                    let cancel_sched_label = tr(locale, "Cancel queued run", "取消排队运行");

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
                                .child(if is_scheduled {
                                    div()
                                        .flex_shrink_0()
                                        .child(
                                            Icon::new(LucideIcon::Clock)
                                                .size(palette.icon(11.5))
                                                .text_color(palette.accent),
                                        )
                                        .into_any_element()
                                } else if total > 1 {
                                    div()
                                        .w(px(17.0))
                                        .h(px(17.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(palette.bg_surface)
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
                                            .items_center()
                                            .gap_0p5()
                                            .child(
                                                Icon::new(LucideIcon::File)
                                                    .size(palette.icon(10.5))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                crate::ui::controls::inline_label(
                                                    chip_count.to_string(),
                                                    palette.fonts.micro,
                                                    palette,
                                                )
                                                .text_color(palette.text_muted),
                                            ),
                                    )
                                }),
                        )
                        // Compact inline actions: Steer (Native active run), Interrupt & Send / Send now, Return to composer.
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .when(can_steer_item, |row| {
                                    row.child(
                                        action_button(
                                            ElementId::Name(format!("q-steer-{}", qm.id).into()),
                                            steer_btn_label,
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .px_2()
                                        .accessibility_label(steer_tip)
                                        .tooltip(steer_tip)
                                        .on_click(move |_, _, cx| {
                                            st_steer.update(cx, |s, cx| {
                                                s.steer_queued_message_now(qid_steer.clone(), cx);
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        ElementId::Name(format!("q-send-{}", qm.id).into()),
                                        send_btn_label,
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .px_2()
                                    .disabled(compacting)
                                    .accessibility_label(send_label)
                                    .tooltip(send_label)
                                    .when(!compacting, |button| {
                                        button.on_click(move |_, _, cx| {
                                            st_send.update(cx, |s, cx| {
                                                s.send_queued_message_now(qid_send.clone(), cx);
                                            });
                                        })
                                    }),
                                )
                                .child(if is_scheduled {
                                    icon_button(
                                        ElementId::Name(format!("q-rm-{}", qm.id).into()),
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(cancel_sched_label)
                                    .tooltip(cancel_sched_label)
                                    .on_click(move |_, _, cx| {
                                        st_restore.update(cx, |s, cx| {
                                            s.cancel_queued_scheduled_message(
                                                qid_restore.clone(),
                                                cx,
                                            );
                                        });
                                    })
                                    .into_any_element()
                                } else {
                                    icon_button(
                                        ElementId::Name(format!("q-rm-{}", qm.id).into()),
                                        LucideIcon::Undo2,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(restore_label)
                                    .tooltip(restore_label)
                                    .on_click(move |_, window, cx| {
                                        let restored = st_restore.update(cx, |s, cx| {
                                            let qm = s.store.take_queued_message(&qid_restore)?;
                                            // While browsing history, the textarea is showing a
                                            // previous submission rather than the unsent draft.
                                            let draft = s.store.prompt_history_draft.take();
                                            s.store.reset_prompt_history_navigation();
                                            s.store.dismiss_composer_popup();
                                            s.store.restore_queued_chips(qm.chips);
                                            cx.notify();
                                            Some((qm.text, draft))
                                        });
                                        if let Some((text, draft)) = restored {
                                            let content = draft.unwrap_or_else(|| inp_restore.read(cx).content());
                                            let current = super::expanded_paste_text(&content);
                                            let merged = merge_restored_prompt(&current, &text);
                                            inp_restore.update(cx, |inp, cx| {
                                                set_textarea_history_end(inp, merged, window, cx);
                                                inp.focus_handle(cx).focus(window, cx);
                                            });
                                        }
                                    })
                                    .into_any_element()
                                }),
                        )
                        .test_support()
                })),
        )
}
