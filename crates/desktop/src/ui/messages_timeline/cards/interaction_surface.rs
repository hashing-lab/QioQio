//! Common GPUI presentation for interactive cards. No action policy or mutation lives here.
use super::*;
use gpui_kit::Focusable as _;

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
    composer_input: &Entity<TextareaState>,
    palette: &DesktopPalette,
    locale: Locale,
    state: Entity<(bool, Option<(String, usize)>)>,
    window: &Window,
    cx: &App,
) -> (Option<AnyElement>, bool) {
    let store = &app_state.read(cx).store;
    let pending: Vec<_> = store
        .active_timeline()
        .iter()
        .filter(|item| is_pending_dock_item(item))
        .cloned()
        .collect();
    if pending.is_empty() {
        return (None, false);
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
    let current_ask_meta = match current {
        TimelineItem::AskUserCard {
            multi_select,
            options,
            selected_ids,
            submitted: false,
            ..
        } => Some((*multi_select, !options.is_empty(), selected_ids.len())),
        _ => None,
    };
    let fused_ask_composer = !is_collapsed && current_ask_meta.is_some();
    let input_focused =
        fused_ask_composer && composer_input.read(cx).focus_handle(cx).is_focused(window);

    let navigate = |direction, label: &'static str, glyph: &'static str, index: usize| {
        let state = state.clone();
        let st_nav = app_state.clone();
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
            let tid = target_id.clone();
            state.update(cx, |(_, selection), cx| {
                *selection = Some((tid.clone(), index));
                cx.notify();
            });
            st_nav.update(cx, |s, cx| {
                s.store.pending_dock_selected_id = Some(tid);
                cx.notify();
            });
        })
    };
    let toggle_state = state.clone();
    let st_toggle = app_state.clone();
    let heading = if fused_ask_composer && count == 1 {
        tr(locale, "Clarification", "待回复").to_owned()
    } else {
        match locale {
            Locale::EnUs => format!("Pending · {count}"),
            Locale::ZhCn => format!("待处理 · {count} 项"),
        }
    };
    let swap = if is_collapsed {
        tr(locale, "Expand", "展开")
    } else {
        tr(locale, "Collapse", "收起")
    };
    let waiting_accent = palette.session_waiting_accent();

    let el = v_flex()
        .id("pending-dock")
        .w_full()
        .min_w_0()
        .when(!fused_ask_composer, gpui_kit::Styled::mb_2p5)
        .rounded_2xl()
        .overflow_hidden()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(if input_focused {
            palette.border_focus
        } else {
            palette.border_subtle
        })
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .pl_4()
                .pr_2()
                .py_1p5()
                .gap_2()
                .bg(palette.bg_surface)
                .when(!is_collapsed, |hdr| {
                    hdr.border_b_1()
                        .border_color(palette.border_subtle.opacity(0.7))
                })
                .child(
                    h_flex()
                        .items_center()
                        .min_w_0()
                        .gap_1p5()
                        .when(current_ask_meta.is_some(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(15.0))
                                    .rounded_full()
                                    .bg(waiting_accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        gpui_kit::svg()
                                            .data(crate::ui::brand_icons::AGENT_WAITING_QUESTION_SVG)
                                            .size(px(10.5))
                                            .text_color(palette.bg_surface),
                                    ),
                            )
                        })
                        .child(
                            inline_label(heading, palette.fonts.xs, palette)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_secondary),
                        )
                        .when_some(current_ask_meta, |row, (is_multi, has_opts, selected_count)| {
                            row.when(has_opts, |r| {
                                let (meta_text, meta_color) = if is_multi && selected_count > 0 {
                                    (
                                        match locale {
                                            Locale::EnUs => format!("{selected_count} selected"),
                                            Locale::ZhCn => format!("已选 {selected_count} 项"),
                                        },
                                        palette.accent,
                                    )
                                } else if is_multi {
                                    (
                                        tr(locale, "Multi-select", "可多选").to_owned(),
                                        palette.text_muted,
                                    )
                                } else {
                                    (
                                        tr(locale, "Single choice", "单选").to_owned(),
                                        palette.text_muted,
                                    )
                                };
                                r.child(
                                    inline_label("·", palette.fonts.xs, palette)
                                        .flex_shrink_0()
                                        .text_color(palette.text_muted.opacity(0.55)),
                                )
                                .child(
                                    inline_label(meta_text, palette.fonts.xs, palette)
                                        .flex_shrink_0()
                                        .when(is_multi && selected_count > 0, |el| {
                                            el.font_weight(gpui_kit::FontWeight::MEDIUM)
                                        })
                                        .text_color(meta_color),
                                )
                            })
                        }),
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
                    .px_2()
                    .on_click(move |_, _, cx| {
                        let next_collapsed = toggle_state.update(cx, |(collapsed, _), cx| {
                            *collapsed = !*collapsed;
                            cx.notify();
                            *collapsed
                        });
                        st_toggle.update(cx, |s, cx| {
                            s.store.pending_dock_collapsed = next_collapsed;
                            cx.notify();
                        });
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
                    multi_select,
                    options,
                    submitted: false,
                    ..
                } => Some(render_ask_user_fused_composer_footer(
                    app_state,
                    composer_input,
                    id,
                    *multi_select,
                    !options.is_empty(),
                    input_focused,
                    palette,
                    locale,
                )),
                _ => None,
            };
            dock.child(
                v_flex()
                    .id("pending-dock-scroll")
                    .w_full()
                    .min_w_0()
                    .max_h(px(
                        (f32::from(window.viewport_size().height) * 0.40).clamp(130.0, 340.0),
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
                            custom_note,
                            submitted,
                            participant,
                        } => Some(render_ask_user_card_ex(
                            app_state,
                            id,
                            question,
                            options,
                            selected_ids,
                            *multi_select,
                            custom_note,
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
                        .pt_2p5()
                        .pb_3()
                        .border_t_1()
                        .border_color(palette.border_subtle.opacity(0.75))
                        .bg(palette.bg_surface)
                        .child(footer)
                        .test_support(),
                )
            })
        })
        .test_support()
        .into_any_element();

    (Some(el), fused_ask_composer)
}
