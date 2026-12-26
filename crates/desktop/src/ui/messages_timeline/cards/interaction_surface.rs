//! Common GPUI presentation for interactive cards. No action policy or mutation lives here.
use super::*;

pub(super) fn interaction_surface(palette: &DesktopPalette) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .min_w_0()
        .px_4()
        .py_3()
        .gap_2p5()
        .rounded_2xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
}

/// Borderless body used when an interactive card is hosted inside `pending-dock` so it never
/// renders a double nested frame.
pub(super) fn interaction_body() -> gpui_kit::Div {
    v_flex().w_full().min_w_0().px_4().py_3().gap_2p5()
}

pub(super) fn interaction_footer() -> gpui_kit::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .pt_1()
        .gap_2()
        .justify_end()
}

pub(crate) fn is_pending_dock_item(item: &TimelineItem) -> bool {
    matches!(
        item,
        TimelineItem::ApprovalCard {
            resolution: None,
            ..
        } | TimelineItem::AskUserCard {
            submitted: false,
            ..
        }
    )
}

pub(crate) fn render_pending_dock(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    locale: Locale,
    state: Entity<(bool, Option<(String, usize)>)>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    let pending: Vec<_> = store
        .active_timeline()
        .iter()
        .filter(|item| is_pending_dock_item(item))
        .cloned()
        .collect();
    if pending.is_empty() {
        return None;
    }

    fn item_id(item: &TimelineItem) -> &str {
        match item {
            TimelineItem::ApprovalCard { id, .. } | TimelineItem::AskUserCard { id, .. } => id,
            _ => unreachable!("pending list contains only approval and question cards"),
        }
    }

    let (is_collapsed, selected) = state.read(cx);
    let is_collapsed = *is_collapsed;
    let count = pending.len();
    let selected_index = selected.as_ref().map_or(0, |(id, last_index)| {
        pending
            .iter()
            .position(|item| item_id(item) == id)
            .unwrap_or_else(|| (*last_index).min(count - 1))
    });
    let current = &pending[selected_index];
    let navigate = |direction, label: &'static str, glyph: &'static str, index: usize| {
        let state = state.clone();
        let target_id = item_id(&pending[index]).to_owned();
        action_button(
            direction,
            glyph,
            ControlTone::Ghost,
            ControlSize::Compact,
            palette,
        )
        .accessibility_label(label)
        .tooltip(label)
        .on_click(move |_, _, cx| {
            state.update(cx, |(_, selection), cx| {
                *selection = Some((target_id.clone(), index));
                cx.notify();
            })
        })
    };
    let toggle_state = state.clone();
    let heading = match locale {
        Locale::EnUs => format!("Pending · {count}"),
        Locale::ZhCn => format!("待处理 · {count} 项"),
    };
    let swap = if is_collapsed {
        tr(locale, "Expand", "展开")
    } else {
        tr(locale, "Collapse", "收起")
    };

    Some(
        v_flex()
            .id("pending-dock")
            .w_full()
            .min_w_0()
            .mb_2p5()
            .rounded_2xl()
            .overflow_hidden()
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_1p5()
                    .gap_2()
                    .bg(palette.bg_surface_elevated)
                    .when(!is_collapsed, |hdr| {
                        hdr.border_b_1().border_color(palette.border_subtle)
                    })
                    .child(
                        inline_label(heading, palette.fonts.xs, palette)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_secondary),
                    )
                    .when(count > 1 && !is_collapsed, |row| {
                        row.child(
                            h_flex()
                                .items_center()
                                .min_w_0()
                                .gap_1()
                                .child(navigate(
                                    "pending-dock-previous",
                                    tr(locale, "Previous pending item", "上一项待处理"),
                                    "‹",
                                    (selected_index + count - 1) % count,
                                ))
                                .child(
                                    inline_label(
                                        format!("{} / {count}", selected_index + 1),
                                        palette.fonts.xs,
                                        palette,
                                    )
                                    .text_color(palette.text_secondary),
                                )
                                .child(navigate(
                                    "pending-dock-next",
                                    tr(locale, "Next pending item", "下一项待处理"),
                                    "›",
                                    (selected_index + 1) % count,
                                )),
                        )
                    })
                    .child(
                        action_button(
                            "pending-dock-toggle",
                            swap,
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            toggle_state.update(cx, |(is_collapsed, _), cx| {
                                *is_collapsed = !*is_collapsed;
                                cx.notify();
                            })
                        }),
                    ),
            )
            .when(!is_collapsed, |dock| {
                let docked_footer = match current {
                    TimelineItem::ApprovalCard {
                        id,
                        tier,
                        resolution: None,
                        ..
                    } => Some(approval::render_approval_card_footer(
                        app_state,
                        id,
                        *tier,
                        store.supports_session_approval(id),
                        store.supports_session_all_approval(id),
                        palette,
                        locale,
                    )),
                    TimelineItem::AskUserCard {
                        id,
                        submitted: false,
                        ..
                    } => Some(render_ask_user_footer(app_state, id, palette, locale)),
                    _ => None,
                };
                dock.child(
                    v_flex()
                        .id("pending-dock-scroll")
                        .w_full()
                        .min_w_0()
                        .max_h(px(
                            (f32::from(window.viewport_size().height) * 0.38).clamp(120.0, 320.0),
                        ))
                        .overflow_y_scrollbar()
                        .children(match current {
                            TimelineItem::ApprovalCard {
                                id,
                                tier,
                                tool_name,
                                target,
                                preview,
                                reason,
                                resolution,
                                participant,
                            } => Some(render_approval_card_item_ex(
                                app_state,
                                id,
                                *tier,
                                tool_name,
                                target,
                                preview,
                                reason,
                                *resolution,
                                participant.as_ref(),
                                store.supports_session_approval(id),
                                store.supports_session_all_approval(id),
                                true,
                                true,
                                palette,
                                locale,
                            )),
                            TimelineItem::AskUserCard {
                                id,
                                question,
                                options,
                                selected_ids,
                                multi_select,
                                submitted,
                                participant,
                                ..
                            } => Some(render_ask_user_card_ex(
                                app_state,
                                id,
                                question,
                                options,
                                selected_ids,
                                *multi_select,
                                *submitted,
                                participant.as_ref(),
                                true,
                                true,
                                palette,
                                locale,
                            )),
                            _ => None,
                        }),
                )
                .when_some(docked_footer, |dock, footer| {
                    dock.child(
                        div()
                            .id("pending-dock-footer")
                            .w_full()
                            .min_w_0()
                            .px_4()
                            .pt_1p5()
                            .pb_2p5()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_surface)
                            .child(footer)
                            .test_support(),
                    )
                })
            })
            .test_support()
            .into_any_element(),
    )
}
