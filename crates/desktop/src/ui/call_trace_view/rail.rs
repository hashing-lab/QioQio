//! Left chronological sequence rail & filter pills for the Call Trace Inspector.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px, rgb,
};

use crate::domain::{
    CallTraceFilter, CallTraceItem, LlmCallTraceEntry, SessionCallTrace, TraceSearchIndex,
    format_duration_compact, format_local_hms, format_role_label, format_trace_tokens,
};
use crate::i18n::Locale;
use crate::state::AppState;
use crate::theme::DesktopPalette;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_sequence_rail(
    app_state: &Entity<AppState>,
    trace: &SessionCallTrace,
    filtered_items: &[&CallTraceItem],
    active_filter: CallTraceFilter,
    selected_id: Option<&str>,
    search_index: &TraceSearchIndex,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let filter_bar = h_flex()
        .w_full()
        .px_2p5()
        .py_2()
        .gap_1()
        .flex_wrap()
        .border_b_1()
        .border_color(pal.border_subtle)
        .children(CallTraceFilter::ALL.into_iter().enumerate().map(|(ix, flt)| {
            let selected = flt == active_filter;
            let count = trace.count_for_filter(flt);
            let st = app_state.clone();
            div()
                .id(ElementId::Name(format!("trace-flt-{ix}").into()))
                .cursor_pointer()
                .px_2()
                .py(px(3.5))
                .rounded_md()
                .text_size(pal.fonts.micro)
                .font_weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .bg(if selected {
                    pal.accent_soft
                } else {
                    gpui_kit::transparent_black()
                })
                .text_color(if selected {
                    pal.accent
                } else {
                    pal.text_secondary
                })
                .hover(|s| if selected { s } else { s.bg(pal.bg_row_hover) })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.set_call_trace_filter(flt);
                        cx.notify();
                    });
                })
                .child(format!("{} ({count})", flt.label_for(locale)))
                .test_support()
        }));

    let cards: Vec<AnyElement> = filtered_items
        .iter()
        .map(|item| {
            let is_sel = selected_id == Some(item.id());
            let hit_count = search_index.hits_for_item(item.id());
            render_sequence_card(app_state, item, is_sel, hit_count, locale, pal)
        })
        .collect();

    v_flex()
        .size_full()
        .min_h_0()
        .bg(pal.bg_sidebar)
        .border_r_1()
        .border_color(pal.border_subtle)
        .child(filter_bar)
        .child(
            v_flex()
                .id("trace-list-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_2()
                .gap_1p5()
                .children(cards),
        )
        .into_any_element()
}

fn render_sequence_card(
    app_state: &Entity<AppState>,
    item: &CallTraceItem,
    is_selected: bool,
    hit_count: usize,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let item_id = item.id().to_owned();
    let elem_id = ElementId::Name(format!("trace-item-{item_id}").into());
    let st = app_state.clone();

    match item {
        CallTraceItem::LlmCall(call) => render_llm_sequence_card(
            elem_id,
            item_id,
            call,
            is_selected,
            hit_count,
            st,
            locale,
            pal,
        ),
        CallTraceItem::ToolExecution(tool) => {
            let dot_color = if tool.is_error {
                pal.danger
            } else {
                pal.success
            };
            let dur_str = tool
                .duration_ms
                .map(format_duration_compact)
                .unwrap_or_else(|| "…".to_owned());
            h_flex()
                .id(elem_id)
                .cursor_pointer()
                .ml_2p5()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded_md()
                .border_l_2()
                .border_color(if is_selected {
                    pal.accent
                } else {
                    pal.border
                })
                .bg(if is_selected {
                    pal.bg_row_active
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(|s| if is_selected { s } else { s.bg(pal.bg_row_hover) })
                .on_click(move |_, _, cx| {
                    let id = item_id.clone();
                    st.update(cx, |s, cx| {
                        s.store.select_call_trace_item(id);
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(dot_color)
                        .flex_shrink_0(),
                )
                .child(
                    Icon::new(LucideIcon::Wrench)
                        .size(pal.icon(12.0))
                        .text_color(pal.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(pal.fonts.xs)
                        .font_family(pal.mono_font_family)
                        .text_color(if is_selected {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        })
                        .child(tool.tool_name.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .child(dur_str),
                )
                .test_support()
                .into_any_element()
        }
        CallTraceItem::ExternalEvent(ev) => {
            let badge_color = if ev.is_error {
                pal.danger
            } else {
                pal.accent
            };
            v_flex()
                .id(elem_id)
                .cursor_pointer()
                .px_2p5()
                .py_1p5()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(if is_selected {
                    pal.accent
                } else {
                    pal.border_subtle
                })
                .bg(if is_selected {
                    pal.bg_row_active
                } else {
                    pal.bg_surface
                })
                .hover(|s| if is_selected { s } else { s.bg(pal.bg_row_hover) })
                .on_click(move |_, _, cx| {
                    let id = item_id.clone();
                    st.update(cx, |s, cx| {
                        s.store.select_call_trace_item(id);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .font_family(pal.mono_font_family)
                                .text_color(badge_color)
                                .child(ev.kind_badge.clone()),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_muted)
                                .child(format_local_hms(ev.timestamp)),
                        ),
                )
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .text_color(pal.text_secondary)
                        .truncate()
                        .child(ev.title.clone()),
                )
                .test_support()
                .into_any_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_llm_sequence_card(
    elem_id: ElementId,
    item_id: String,
    call: &LlmCallTraceEntry,
    is_selected: bool,
    hit_count: usize,
    st: Entity<AppState>,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let usage = call.usage();
    let tool_calls_len = call.response.as_ref().map_or(0, |r| r.tool_calls.len());
    let status_dot = if call.has_error() {
        pal.danger
    } else if tool_calls_len > 0 {
        pal.accent
    } else {
        pal.success
    };
    let time_str = format_local_hms(call.finished_at.unwrap_or(call.started_at));
    let role_label = format_role_label(&call.role, locale);

    v_flex()
        .id(elem_id)
        .cursor_pointer()
        .w_full()
        .px_2p5()
        .py_2()
        .gap_1()
        .rounded_lg()
        .border_1()
        .border_color(if is_selected {
            pal.accent
        } else if call.has_error() {
            pal.danger.opacity(0.45)
        } else {
            pal.border_subtle
        })
        .bg(if is_selected {
            pal.bg_row_active
        } else {
            pal.bg_surface
        })
        .hover(|s| if is_selected { s } else { s.bg(pal.bg_row_hover) })
        .on_click(move |_, _, cx| {
            let id = item_id.clone();
            st.update(cx, |s, cx| {
                s.store.select_call_trace_item(id);
                cx.notify();
            });
        })
        // Top row: #seq + role + timestamp
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(div().size(px(7.0)).rounded_full().bg(status_dot))
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_primary)
                                .child(format!("{:02}", call.seq)),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(pal.bg_canvas)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child(role_label),
                        ),
                )
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .child(time_str),
                ),
        )
        // Middle row: model name
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(pal.fonts.xs)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(pal.text_primary)
                .child(call.effective_model().to_owned()),
        )
        // Bottom row: tokens + duration + tool/error pill
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(format!(
                            "{}→{} · {}",
                            format_trace_tokens(usage.input_tokens),
                            format_trace_tokens(usage.output_tokens),
                            format_duration_compact(call.duration_ms)
                        )),
                )
                .when(hit_count > 0, |row| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(Hsla::from(rgb(0xF59E0B))
                                .opacity(if pal.is_dark { 0.24 } else { 0.18 }))
                            .text_size(pal.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(if pal.is_dark {
                                Hsla::from(rgb(0xFBBF24))
                            } else {
                                Hsla::from(rgb(0xB45309))
                            })
                            .child(match locale {
                                Locale::ZhCn => format!("{hit_count} 命中"),
                                Locale::EnUs => format!("{hit_count}"),
                            }),
                    )
                })
                .when(call.has_error(), |row| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(pal.danger_soft)
                            .text_size(pal.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(pal.danger)
                            .child("ERR"),
                    )
                })
                .when(!call.has_error() && tool_calls_len > 0, |row| {
                    row.child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(pal.accent_soft)
                            .text_size(pal.fonts.micro)
                            .text_color(pal.accent)
                            .child(match locale {
                                Locale::ZhCn => format!("{tool_calls_len} 工具"),
                                Locale::EnUs => format!("{tool_calls_len} tools"),
                            }),
                    )
                }),
        )
        .test_support()
        .into_any_element()
}
