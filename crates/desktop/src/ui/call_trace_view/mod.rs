//! Full-page LLM Call Trace Inspector (`PrimaryMode::CallTrace`).
//!
//! Keeps the persistent 264px left sidebar visible while dedicating 100% of the main canvas to:
//! - Default **Conversation Stream** view (chronological rendered JSON dialogue turns with
//!   incremental history deduplication, semantic Thinking/Tool Call/Tool Result/Reply cards,
//!   local wall-clock timestamps, and per-block durations)
//! - Single-call **Inspector** view (Request / Response / Tools / Raw JSON `Code | Tree | Dialogue`)
//! - Full-trace inline search bar (`Cmd/Ctrl+F`, `N/M`, `↑`/`↓` jump, auto-expand, inline highlights)
//! - Collapsible left chronological directory rail.

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, Styled as _, Window, div, px,
};

use crate::domain::{
    CallTraceFilter, CallTraceItem, CallTraceViewMode, DialogueBlockKind, SessionCallTrace,
    ToastLevel,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::code_view::{JsonViewerAction, JsonViewerDispatch, JsonViewerStateRef};
use crate::ui::controls::{ControlSize, ControlTone, action_button};

mod detail;
mod detail_request;
mod dialogue_blocks;
mod header;
mod quiet_copy;
mod rail;
mod stream;

use detail::{render_external_detail, render_llm_detail, render_tool_detail};
use header::render_trace_header;
use rail::render_sequence_rail;
use stream::render_conversation_stream;

pub fn render_call_trace_view(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    stream_scroll: &ScrollHandle,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;

    // Consume any pending scroll target before snapshotting read-only inspector state.
    let pending_scroll = app_state.update(cx, |s, _| s.store.take_call_trace_scroll_target());

    let store = &app_state.read(cx).store;
    let locale = store.active_locale();

    let Some(inspector) = store.trace_inspector.as_ref() else {
        return render_missing_inspector(locale, &pal);
    };

    let tid = inspector.thread_id.clone();
    let thread = store.threads.iter().find(|t| t.id == tid);
    let proj_name = thread
        .and_then(|th| store.projects.iter().find(|p| p.id == th.project_id))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "Workspace", "工作区").to_owned());
    let thread_title = thread
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tid.clone());

    let trace = inspector.trace.clone();
    let rendered_turns = inspector.rendered_turns.clone();
    let view_mode = inspector.view_mode;
    let rail_visible = inspector.rail_visible;
    let active_filter = inspector.filter;
    let selected_id = inspector.selected_item_id.clone();
    let detail_tab = inspector.detail_tab;
    let sys_expanded = inspector.system_prefix_expanded;
    let expanded_msgs = inspector.expanded_message_indices.clone();
    let expanded_tools = inspector.expanded_tool_names.clone();
    let expand_all_msgs = inspector.expand_all_messages;
    let search_open = inspector.search_open;
    let search_index = inspector.search_index.clone();
    let active_hit_idx = inspector.active_hit_idx;
    let active_hit = inspector.active_hit().cloned();
    let all_blocks_collapsed = inspector.all_blocks_collapsed;
    let toggled_blocks = inspector.toggled_blocks.clone();
    let expanded_history_calls = inspector.expanded_history_calls.clone();
    let expanded_sys_prefix_calls = inspector.expanded_sys_prefix_calls.clone();
    let display_opts = inspector.display_opts;
    let display_popover_open = inspector.display_popover_open;

    let json_mode = inspector.json_view_mode;
    let json_compact = inspector.json_compact;
    let json_toggled_paths = inspector.json_tree_toggled_paths.clone();
    let json_expand_overrides = inspector.json_tree_expand_overrides.clone();
    let json_expanded_strings = inspector.json_expanded_strings.clone();
    let smart_raw_cards = inspector.smart_raw_cards.clone();
    let json_state = JsonViewerStateRef {
        mode: json_mode,
        compact: json_compact,
        toggled_paths: &json_toggled_paths,
        expand_overrides: &json_expand_overrides,
        expanded_strings: &json_expanded_strings,
        smart_raw_cards: &smart_raw_cards,
    };
    let json_dispatch = call_trace_json_dispatch(app_state);

    // Apply smooth scroll jump inside Conversation Stream when a rail card or search hit was triggered.
    let smooth_state = window.use_keyed_state("call-trace-smooth-scroll", cx, |_, _| {
        (None::<crate::ui::shell::panel_motion::SmoothScrollTo>, 0.0_f32)
    });
    if view_mode == CallTraceViewMode::Stream
        && let Some(ref target_id) = pending_scroll
    {
        let has_query = !search_index.query.is_empty();
        if let Some(pos) = rendered_turns
            .iter()
            .filter(|turn| {
                let filter_ok = match active_filter {
                    CallTraceFilter::All => true,
                    CallTraceFilter::LlmOnly => turn.is_llm_call,
                    CallTraceFilter::ToolsOnly => {
                        !turn.is_llm_call
                            || turn.all_blocks().any(|b| {
                                matches!(
                                    b.kind,
                                    DialogueBlockKind::ToolCallInput
                                        | DialogueBlockKind::ToolResultOutput
                                )
                            })
                    }
                    CallTraceFilter::ErrorsOnly => turn.is_error,
                };
                filter_ok
                    && !(has_query
                        && display_opts.only_matched_calls
                        && search_index.hits_for_item(&turn.item_id) == 0)
            })
            .position(|t| t.item_id == *target_id)
        {
            if let Some((target_y, _)) =
                crate::ui::messages_timeline::compute_timeline_anchor_target(stream_scroll, pos, 16.0)
                && !cx.reduce_motion()
            {
                let cur_off_y = f32::from(stream_scroll.offset().y);
                let cur_max_y = f32::from(stream_scroll.max_offset().y);
                let anim = crate::ui::shell::panel_motion::SmoothScrollTo::to_offset_y(
                    cur_off_y,
                    target_y,
                    cur_max_y,
                    std::time::Instant::now(),
                );
                smooth_state.update(cx, |st, _| {
                    *st = (Some(anim), cur_off_y);
                });
                window.request_animation_frame();
            } else {
                smooth_state.update(cx, |st, _| st.0 = None);
                stream_scroll.scroll_to_item(pos);
            }
        }
    } else if view_mode != CallTraceViewMode::Stream {
        smooth_state.update(cx, |st, _| st.0 = None);
    }

    if view_mode == CallTraceViewMode::Stream {
        let (active_anim, last_y) = *smooth_state.read(cx);
        if let Some(anim) = active_anim {
            let cur_off_y = f32::from(stream_scroll.offset().y);
            let cur_max_y = f32::from(stream_scroll.max_offset().y);
            if (cur_off_y - last_y).abs() > 1.0 {
                smooth_state.update(cx, |st, _| *st = (None, cur_off_y));
            } else {
                let (next_y, finished) =
                    anim.sample(cur_max_y, std::time::Instant::now(), cx.reduce_motion());
                stream_scroll.set_offset(gpui_kit::point(px(0.0), px(next_y)));
                smooth_state.update(cx, |st, _| {
                    *st = (if finished { None } else { Some(anim) }, next_y);
                });
                if !finished {
                    window.request_animation_frame();
                }
            }
        }
    }

    let filtered_items: Vec<&CallTraceItem> = trace
        .items
        .iter()
        .filter(|i| i.matches_filter(active_filter))
        .collect();
    let selected_item: Option<&CallTraceItem> = selected_id
        .as_deref()
        .and_then(|id| filtered_items.iter().copied().find(|i| i.id() == id))
        .or_else(|| filtered_items.last().copied());

    let copy_path = if trace.trace_file_path.is_file() {
        trace.trace_file_path.display().to_string()
    } else if trace.events_file_path.is_file() {
        trace.events_file_path.display().to_string()
    } else {
        trace.trace_file_path.display().to_string()
    };

    let header = render_trace_header(
        app_state,
        search_input,
        &thread_title,
        &proj_name,
        &tid,
        &trace,
        &copy_path,
        view_mode,
        rail_visible,
        search_open,
        &search_index,
        active_hit_idx,
        all_blocks_collapsed,
        display_opts,
        display_popover_open,
        locale,
        &pal,
        window,
    );

    let body: AnyElement = if trace.items.is_empty() {
        render_empty_trace_state(app_state, &trace, locale, &pal)
    } else {
        let main_pane: AnyElement = match view_mode {
            CallTraceViewMode::Stream => render_conversation_stream(
                app_state,
                &rendered_turns,
                active_filter,
                selected_item.map(CallTraceItem::id),
                display_opts,
                &search_index,
                active_hit.as_ref(),
                all_blocks_collapsed,
                &toggled_blocks,
                &expanded_history_calls,
                &expanded_sys_prefix_calls,
                stream_scroll,
                locale,
                &pal,
            ),
            CallTraceViewMode::Detail => match selected_item {
                Some(CallTraceItem::LlmCall(call)) => render_llm_detail(
                    app_state,
                    call,
                    detail_tab,
                    sys_expanded,
                    &expanded_msgs,
                    expand_all_msgs,
                    &expanded_tools,
                    &search_index,
                    active_hit.as_ref(),
                    all_blocks_collapsed,
                    &toggled_blocks,
                    json_state,
                    json_dispatch,
                    locale,
                    &pal,
                ),
                Some(CallTraceItem::ToolExecution(tool)) => {
                    render_tool_detail(tool, json_state, json_dispatch, locale, &pal)
                }
                Some(CallTraceItem::ExternalEvent(ev)) => {
                    render_external_detail(ev, json_state, json_dispatch, locale, &pal)
                }
                None => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .text_color(pal.text_muted)
                            .child(tr(
                                locale,
                                "No trace items match the current filter.",
                                "当前筛选条件下没有匹配的调用记录。",
                            )),
                    )
                    .into_any_element(),
            },
        };

        if rail_visible {
            let left_rail = render_sequence_rail(
                app_state,
                &trace,
                &filtered_items,
                active_filter,
                selected_item.map(CallTraceItem::id),
                &search_index,
                locale,
                &pal,
            );
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    h_resizable("call-trace-split")
                        .child(
                            resizable_panel()
                                .size(px(288.0))
                                .size_range(px(220.0)..px(460.0))
                                .fixed()
                                .child(left_rail),
                        )
                        .child(resizable_panel().child(main_pane)),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(main_pane)
                .into_any_element()
        }
    };

    v_flex()
        .id("call-trace-view-root")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .size_full()
        .overflow_hidden()
        .bg(pal.bg_canvas)
        .child(header)
        .child(body)
        .test_support()
        .into_any_element()
}

fn call_trace_json_dispatch(app_state: &Entity<AppState>) -> JsonViewerDispatch {
    let st = app_state.clone();
    Arc::new(move |action: JsonViewerAction, cx: &mut App| {
        st.update(cx, |s, cx| {
            match action {
                JsonViewerAction::SetMode(m) => s.store.set_call_trace_json_mode(m),
                JsonViewerAction::ToggleCompact => s.store.toggle_call_trace_json_compact(),
                JsonViewerAction::TogglePath(p) => s.store.toggle_call_trace_json_path(p),
                JsonViewerAction::SetExpandAll { card_id, expand } => {
                    s.store.set_call_trace_json_expand_all(card_id, expand);
                }
                JsonViewerAction::ToggleString(k) => s.store.toggle_call_trace_json_string(k),
                JsonViewerAction::ToggleSmartRaw(cid) => s.store.toggle_call_trace_smart_raw(cid),
                JsonViewerAction::NotifyCopied { title, detail } => {
                    s.store.push_toast(ToastLevel::Info, title, detail);
                }
            }
            cx.notify();
        });
    })
}

fn render_empty_trace_state(
    app_state: &Entity<AppState>,
    trace: &SessionCallTrace,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let expected_path = trace.trace_file_path.display().to_string();
    let expected_copy = expected_path.clone();
    let st_refresh = app_state.clone();
    let st_copy = app_state.clone();

    v_flex()
        .id("trace-empty-state")
        .flex_1()
        .items_center()
        .justify_center()
        .p_8()
        .child(
            v_flex()
                .max_w(px(520.0))
                .p_6()
                .gap_3()
                .items_center()
                .map(|surface| crate::ui::controls::style_surface_card(surface, pal))
                .child(
                    Icon::new(LucideIcon::Activity)
                        .size(pal.icon(28.0))
                        .text_color(pal.text_muted),
                )
                .child(
                    div()
                        .text_size(pal.fonts.body)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .child(tr(
                            locale,
                            "No call trace recorded for this session yet",
                            "当前会话尚无持久化调用轨迹",
                        )),
                )
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .text_color(pal.text_secondary)
                        .child(tr(
                            locale,
                            "Send a live turn in this session to automatically capture redacted LLM requests, responses, tool schemas, and latencies.",
                            "在该会话发送一轮实时对话后，系统会自动脱敏记录完整的 LLM 请求、响应、工具定义与耗时信息。",
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(pal.bg_code)
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(expected_path),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .pt_1()
                        .child(
                            action_button(
                                "trace-empty-refresh",
                                tr(locale, "Refresh", "重新检查"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                pal,
                            )
                            .icon(Icon::new(LucideIcon::RefreshCw))
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.store.refresh_call_trace();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "trace-empty-copy",
                                tr(locale, "Copy expected path", "复制轨迹路径"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                pal,
                            )
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    expected_copy.clone(),
                                ));
                                st_copy.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "Copied trace path", "已复制轨迹路径"),
                                        Some(expected_copy.clone()),
                                    );
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}

fn render_missing_inspector(locale: Locale, pal: &DesktopPalette) -> AnyElement {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .bg(pal.bg_canvas)
        .child(crate::ui::controls::empty_state(tr(
            locale,
            "Select a session from the sidebar and choose View call trace.",
            "请在左侧栏右键会话并选择「查看调用轨迹」。",
        )))
        .into_any_element()
}
