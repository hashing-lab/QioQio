//! Common GPUI presentation for interactive cards. No action policy or mutation lives here.
use super::*;

pub(super) fn interaction_surface(palette: &DesktopPalette) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .gap_2()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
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
            .mb_2()
            .rounded(palette.controls.radius_md)
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .bg(palette.bg_surface_elevated)
                    .child(
                        inline_label(heading, palette.fonts.xs, palette)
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
                dock.child(
                    div()
                        .id("pending-dock-scroll")
                        .max_h(px(
                            (f32::from(window.viewport_size().height) * 0.36).clamp(112.0, 320.0)
                        ))
                        .overflow_y_scroll()
                        .child(
                            v_flex().min_w_0().children(match current {
                                TimelineItem::ApprovalCard {
                                    id,
                                    tier,
                                    tool_name,
                                    target,
                                    preview,
                                    reason,
                                    resolution,
                                    participant,
                                } => Some(render_approval_card_item(
                                    app_state,
                                    id,
                                    *tier,
                                    tool_name,
                                    target,
                                    preview,
                                    reason,
                                    *resolution,
                                    participant.as_ref(),
                                    palette,
                                    locale,
                                )),
                                TimelineItem::AskUserCard {
                                    id,
                                    question,
                                    options,
                                    selected_ids,
                                    submitted,
                                    participant,
                                    ..
                                } => Some(
                                    render_ask_user_card(
                                        app_state,
                                        id,
                                        question,
                                        options,
                                        selected_ids,
                                        *submitted,
                                        participant.as_ref(),
                                        palette,
                                        locale,
                                    )
                                    .into_any_element(),
                                ),
                                _ => None,
                            }),
                        ),
                )
            })
            .test_support()
            .into_any_element(),
    )
}
