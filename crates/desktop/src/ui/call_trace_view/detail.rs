use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use crate::domain::{
    CallTraceDetailTab, ExternalTraceEntry, JsonViewMode, LlmCallTraceEntry,
    ToolTraceEntry, TraceSearchHit, TraceSearchIndex, extract_dialogue_blocks_from_json,
    format_duration_compact, format_local_datetime, format_role_label, format_trace_tokens,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::code_view::{
    JsonViewerAction, JsonViewerDispatch, JsonViewerStateRef, render_json_card,
    render_smart_payload_card,
};
use crate::ui::controls::{
    ControlSize, ControlTone, QuietCopyButton, empty_state, status_label,
};

use super::detail_request::{render_request_tab, render_tools_tab};
use super::dialogue_blocks::{
    BlockSearchHighlight, render_dialogue_block_card, render_markdown_or_highlighted,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_llm_detail(
    app_state: &Entity<AppState>,
    call: &LlmCallTraceEntry,
    active_tab: CallTraceDetailTab,
    sys_expanded: bool,
    expanded_msgs: &HashSet<usize>,
    expand_all_msgs: bool,
    expanded_tools: &HashSet<String>,
    search_index: &TraceSearchIndex,
    active_hit: Option<&TraceSearchHit>,
    all_blocks_collapsed: bool,
    toggled_blocks: &HashSet<String>,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let usage = call.usage();
    let finish_label = call
        .response
        .as_ref()
        .map(|r| format!("{:?}", r.finish_reason))
        .unwrap_or_else(|| {
            if call.has_error() {
                "Error".to_owned()
            } else {
                "—".to_owned()
            }
        });
    let tools_count = if !call.request.tools.is_empty() {
        call.request.tools.len()
    } else {
        call.request.visible_tools.len()
    };

    let summary_header = v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px_5()
        .pt_4()
        .pb_3()
        .gap_2()
        .border_b_1()
        .border_color(pal.border_subtle)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.accent)
                                .child(format!("#{:02}", call.seq)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(pal.fonts.body)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(call.effective_model().to_owned()),
                        )
                        .child({
                            let mut meta = vec![format_role_label(&call.role, locale)];
                            if !call.provider_id.is_empty() {
                                meta.push(call.provider_id.clone());
                            }
                            meta.push(
                                if call.stream {
                                    tr(locale, "stream", "流式")
                                } else {
                                    tr(locale, "sync", "同步")
                                }
                                .to_owned(),
                            );
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_secondary)
                                .child(format!("· {}", meta.join(" · ")))
                        }),
                )
                .child(status_label(
                    finish_label,
                    if call.has_error() {
                        pal.danger
                    } else {
                        pal.success
                    },
                    if call.has_error() {
                        pal.danger
                    } else {
                        pal.success
                    },
                    pal,
                )),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_x_4()
                .gap_y_1()
                .child(kv_inline(
                    tr(locale, "Time", "时间"),
                    format_local_datetime(call.finished_at.unwrap_or(call.started_at)),
                    pal,
                ))
                .when_some(call.ttft_ms, |row, ttft| {
                    row.child(kv_inline("TTFT", format_duration_compact(ttft), pal))
                })
                .child(kv_inline(
                    tr(locale, "Duration", "耗时"),
                    format_duration_compact(call.duration_ms),
                    pal,
                ))
                .child(kv_inline(
                    tr(locale, "Tokens", "Token"),
                    match locale {
                        Locale::ZhCn => format!(
                            "{} 输入 / {} 输出{}",
                            format_trace_tokens(usage.input_tokens),
                            format_trace_tokens(usage.output_tokens),
                            call.cache_hit_percent()
                                .map(|p| format!(" · 缓存 {p}%"))
                                .unwrap_or_default()
                        ),
                        Locale::EnUs => format!(
                            "{} in / {} out{}",
                            format_trace_tokens(usage.input_tokens),
                            format_trace_tokens(usage.output_tokens),
                            call.cache_hit_percent()
                                .map(|p| format!(" · {p}% cache"))
                                .unwrap_or_default()
                        ),
                    },
                    pal,
                ))
                .when(usage.reasoning_tokens > 0, |row| {
                    row.child(kv_inline(
                        tr(locale, "Reasoning", "思考"),
                        format_trace_tokens(usage.reasoning_tokens),
                        pal,
                    ))
                })
                .when(!call.request.prefix_hash.is_empty(), |row| {
                    let short_hash: String = call.request.prefix_hash.chars().take(10).collect();
                    row.child(kv_inline(
                        tr(locale, "Prefix", "前缀哈希"),
                        short_hash,
                        pal,
                    ))
                }),
        )
        .when(call.is_summary_fallback, |col| {
            col.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .bg(pal.warning_soft)
                    .child(
                        Icon::new(LucideIcon::Info)
                            .size(pal.icon(13.5))
                            .text_color(pal.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.text_secondary)
                            .child(tr(
                                locale,
                                "Reconstructed from events.jsonl metadata (legacy session). New live turns automatically record full prompts and reasoning in llm_trace.jsonl.",
                                "该条记录来自旧会话 events.jsonl 摘要（未含完整提示词原文）。新发起的实时对话会自动将完整请求与响应写入 llm_trace.jsonl。",
                            )),
                    ),
            )
        });

    let tab_bar = h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .flex_shrink_0()
        .px_5()
        .gap_4()
        .border_b_1()
        .border_color(pal.border_subtle)
        .children(CallTraceDetailTab::ALL.into_iter().enumerate().map(|(ix, tab)| {
            let selected = tab == active_tab;
            let st = app_state.clone();
            let label = match tab {
                CallTraceDetailTab::Tools => format!("{} ({tools_count})", tab.label_for(locale)),
                _ => tab.label_for(locale).to_owned(),
            };
            div()
                .id(ElementId::Name(format!("trace-detail-tab-{ix}").into()))
                .cursor_pointer()
                .py_2p5()
                .border_b_2()
                .border_color(if selected {
                    pal.accent
                } else {
                    gpui_kit::transparent_black()
                })
                .text_size(pal.fonts.xs)
                .font_weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if selected {
                    pal.text_primary
                } else {
                    pal.text_muted
                })
                .hover(|s| if selected { s } else { s.text_color(pal.text_secondary) })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.set_call_trace_detail_tab(tab);
                        cx.notify();
                    });
                })
                .child(label)
                .test_support()
        }));

    let body_content: AnyElement = match active_tab {
        CallTraceDetailTab::Request => render_request_tab(
            app_state,
            call,
            sys_expanded,
            expanded_msgs,
            expand_all_msgs,
            locale,
            pal,
        ),
        CallTraceDetailTab::Response => render_response_tab(
            app_state,
            call,
            search_index,
            active_hit,
            json_state,
            json_dispatch,
            locale,
            pal,
        ),
        CallTraceDetailTab::Tools => render_tools_tab(
            app_state,
            call,
            expanded_tools,
            json_state,
            json_dispatch,
            locale,
            pal,
        ),
        CallTraceDetailTab::RawJson => render_raw_json_tab(
            app_state,
            &call.id,
            &call.raw_json,
            call.finished_at.unwrap_or(call.started_at),
            search_index,
            active_hit,
            all_blocks_collapsed,
            toggled_blocks,
            json_state,
            json_dispatch,
            locale,
            pal,
        ),
    };

    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(pal.bg_canvas)
        .child(summary_header)
        .child(tab_bar)
        .child(
            v_flex()
                .id("trace-detail-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_5()
                .gap_4()
                .child(body_content),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_response_tab(
    app_state: &Entity<AppState>,
    call: &LlmCallTraceEntry,
    search_index: &TraceSearchIndex,
    active_hit: Option<&TraceSearchHit>,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let mut col = v_flex().w_full().min_w_0().gap_3p5();

    if let Some(ref err) = call.error {
        let err_copy = err.clone();
        col = col.child(
            v_flex()
                .w_full()
                .rounded_lg()
                .bg(pal.danger_soft)
                .border_1()
                .border_color(pal.danger.opacity(0.45))
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(LucideIcon::TriangleAlert)
                                        .size(pal.icon(14.0))
                                        .text_color(pal.danger),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.danger)
                                        .child(tr(locale, "Model Call Error", "模型调用错误")),
                                ),
                        )
                        .child(
                            QuietCopyButton::new(
                                "trace-copy-resp-err",
                                tr(locale, "Copy", "复制"),
                                err_copy,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                pal,
                            )
                            .with_scope(&call.id),
                        ),
                )
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_primary)
                        .child(err.clone()),
                ),
        );
    }

    let Some(ref resp) = call.response else {
        if call.error.is_none() {
            col = col.child(empty_state(tr(
                locale,
                "No response captured.",
                "未捕获到响应数据。",
            )));
        }
        return col.into_any_element();
    };

    if let Some(ref reasoning) = resp.reasoning_content
        && !reasoning.is_empty()
    {
        let bkey = format!("{}:out-thinking", call.id);
        let search_ctx = (!search_index.query.is_empty()).then(|| BlockSearchHighlight {
            query: &search_index.query,
            hit_count: search_index.hits_for_block(&bkey),
            active_match_index: active_hit
                .filter(|h| h.block_key == bkey)
                .map(|h| h.match_index_in_block),
        });
        col = col.child(
            v_flex()
                .w_full()
                .min_w_0()
                .map(|surface| crate::ui::controls::style_surface_card(surface, pal))
                .border_l_2()
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(pal.border_subtle)
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.accent)
                                .child(tr(locale, "Thinking", "思考过程")),
                        )
                        .child(
                            QuietCopyButton::new(
                                "trace-copy-resp-reasoning",
                                tr(locale, "Copy", "复制"),
                                reasoning.clone(),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                pal,
                            )
                            .with_scope(&call.id),
                        ),
                )
                .child(div().w_full().min_w_0().p_3().child(
                    render_markdown_or_highlighted(
                        app_state,
                        &format!("detail-think-{}", call.id),
                        reasoning,
                        search_ctx,
                        locale,
                        pal,
                    ),
                )),
        );
    }

    let content_text = if resp.content.is_empty() && !resp.tool_calls.is_empty() {
        tr(
            locale,
            "(Empty text content — model emitted tool calls below)",
            "（无正文文本 — 模型本轮仅发起了下方工具调用）",
        )
        .to_owned()
    } else {
        resp.content.clone()
    };
    let reply_bkey = format!("{}:out-reply", call.id);
    let reply_search = (!search_index.query.is_empty()).then(|| BlockSearchHighlight {
        query: &search_index.query,
        hit_count: search_index.hits_for_block(&reply_bkey),
        active_match_index: active_hit
            .filter(|h| h.block_key == reply_bkey)
            .map(|h| h.match_index_in_block),
    });
    col = col.child(
        v_flex()
            .w_full()
            .min_w_0()
            .map(|surface| crate::ui::controls::style_surface_card(surface, pal))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(pal.border_subtle)
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(pal.text_primary)
                            .child(tr(locale, "Assistant reply", "模型回复正文")),
                    )
                    .child(
                        QuietCopyButton::new(
                            "trace-copy-resp-content",
                            tr(locale, "Copy", "复制"),
                            content_text.clone(),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            pal,
                        )
                        .with_scope(&call.id),
                    ),
            )
            .child(div().w_full().min_w_0().p_3().child(
                render_markdown_or_highlighted(
                    app_state,
                    &format!("detail-reply-{}", call.id),
                    &content_text,
                    reply_search,
                    locale,
                    pal,
                ),
            )),
    );

    if !resp.tool_calls.is_empty() {
        col = col.child(
            div()
                .text_size(pal.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(pal.text_primary)
                .child(match locale {
                    Locale::ZhCn => format!("工具调用 ({})", resp.tool_calls.len()),
                    Locale::EnUs => format!("Tool calls ({})", resp.tool_calls.len()),
                }),
        );
        for (i, tc) in resp.tool_calls.iter().enumerate() {
            let pretty = serde_json::to_string_pretty(&tc.arguments)
                .unwrap_or_else(|_| tc.arguments.to_string());
            col = col.child(render_json_card(
                &format!("resp-tc-{}-{i}", call.id),
                &format!("{} · {}", tc.name, tc.call_id.as_str()),
                &pretty,
                Some(&tc.arguments),
                false,
                false,
                false,
                json_state,
                json_dispatch.clone(),
                locale,
                pal,
            ));
        }
    }

    col.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_raw_json_tab(
    app_state: &Entity<AppState>,
    call_id: &str,
    raw_json: &str,
    fallback_ts: chrono::DateTime<chrono::Utc>,
    search_index: &TraceSearchIndex,
    active_hit: Option<&TraceSearchHit>,
    all_blocks_collapsed: bool,
    toggled_blocks: &HashSet<String>,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let dialogue_blocks = extract_dialogue_blocks_from_json(call_id, raw_json, fallback_ts);
    let has_dialogue = dialogue_blocks.is_some();

    let mode_bar = has_dialogue.then(|| {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(tr(
                        locale,
                        "Switch between syntax-highlighted JSON, interactive tree, or rendered dialogue:",
                        "可在语法高亮代码、交互折叠树与「JSON 对话直渲染」之间切换：",
                    )),
            )
            .child(
                h_flex()
                    .p(px(2.0))
                    .gap(px(2.0))
                    .rounded_md()
                    .bg(pal.bg_surface)
                    .border_1()
                    .border_color(pal.border_subtle)
                    .children(JsonViewMode::WITH_DIALOGUE.into_iter().map(|m| {
                        let active = json_state.mode == m;
                        let d = json_dispatch.clone();
                        div()
                            .id(ElementId::Name(
                                format!("raw-json-mode-{call_id}-{m:?}").into(),
                            ))
                            .cursor_pointer()
                            .px_2()
                            .py(px(2.0))
                            .rounded_sm()
                            .bg(if active {
                                pal.accent_soft
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .text_size(pal.fonts.micro)
                            .font_weight(if active {
                                gpui_kit::FontWeight::SEMIBOLD
                            } else {
                                gpui_kit::FontWeight::NORMAL
                            })
                            .text_color(if active { pal.accent } else { pal.text_muted })
                            .on_click(move |_, _, cx| {
                                (d)(JsonViewerAction::SetMode(m), cx);
                            })
                            .child(m.label_for(locale))
                            .test_support()
                    })),
            )
    });

    let body: AnyElement = if json_state.mode == JsonViewMode::Dialogue
        && let Some(blocks) = dialogue_blocks
    {
        let is_collapsed = |k: &str| {
            if toggled_blocks.contains(k) {
                !all_blocks_collapsed
            } else {
                all_blocks_collapsed
            }
        };
        v_flex()
            .id(ElementId::Name(format!("raw-json-dialogue-{call_id}").into()))
            .w_full()
            .min_w_0()
            .gap_2p5()
            .children(blocks.iter().map(|blk| {
                let search_ctx = (!search_index.query.is_empty()).then(|| BlockSearchHighlight {
                    query: &search_index.query,
                    hit_count: crate::domain::find_case_insensitive_ranges(
                        &blk.content,
                        &search_index.query,
                    )
                    .len(),
                    active_match_index: active_hit
                        .filter(|h| h.block_key == blk.block_key)
                        .map(|h| h.match_index_in_block),
                });
                render_dialogue_block_card(
                    app_state,
                    blk,
                    is_collapsed(&blk.block_key),
                    search_ctx,
                    locale,
                    pal,
                )
            }))
            .test_support()
            .into_any_element()
    } else {
        render_json_card(
            &format!("raw-{call_id}"),
            tr(locale, "Raw Trace Record", "原始轨迹记录"),
            raw_json,
            None,
            false,
            false,
            false,
            json_state,
            json_dispatch,
            locale,
            pal,
        )
    };

    v_flex()
        .id("trace-raw-json-body")
        .w_full()
        .min_w_0()
        .gap_2p5()
        .when_some(mode_bar, gpui_kit::ParentElement::child)
        .child(body)
        .test_support()
        .into_any_element()
}

pub(super) fn render_tool_detail(
    tool: &ToolTraceEntry,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let args_str = serde_json::to_string_pretty(&tool.arguments)
        .unwrap_or_else(|_| tool.arguments.to_string());
    let output_str = tool.output.clone().unwrap_or_else(|| {
        tr(locale, "(No tool result recorded yet)", "（尚未记录工具返回结果）").to_owned()
    });
    let dur = tool
        .duration_ms
        .map(format_duration_compact)
        .unwrap_or_else(|| "—".to_owned());

    v_flex()
        .id("trace-detail-scroll")
        .size_full()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_5()
        .gap_4()
        .bg(pal.bg_canvas)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .pb_3()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Wrench)
                                .size(pal.icon(15.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.body)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_primary)
                                .child(tool.tool_name.clone()),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_muted)
                                .child(format!("· {}", tool.call_id)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .font_family(pal.mono_font_family)
                                .text_color(pal.text_secondary)
                                .child(dur),
                        )
                        .child(status_label(
                            if tool.is_error {
                                tr(locale, "Error", "错误")
                            } else {
                                tr(locale, "OK", "正常")
                            },
                            if tool.is_error { pal.danger } else { pal.success },
                            if tool.is_error { pal.danger } else { pal.success },
                            pal,
                        )),
                ),
        )
        .child(render_json_card(
            &format!("tool-args-{}", tool.id),
            tr(locale, "Arguments", "调用参数"),
            &args_str,
            Some(&tool.arguments),
            false,
            false,
            false,
            json_state,
            json_dispatch.clone(),
            locale,
            pal,
        ))
        .child(render_smart_payload_card(
            &format!("tool-out-{}", tool.id),
            tr(locale, "Output", "返回输出"),
            &output_str,
            "text",
            false,
            json_state,
            json_dispatch,
            locale,
            pal,
        ))
        .into_any_element()
}

pub(super) fn render_external_detail(
    ev: &ExternalTraceEntry,
    json_state: JsonViewerStateRef<'_>,
    json_dispatch: JsonViewerDispatch,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .id("trace-detail-scroll")
        .size_full()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_5()
        .gap_4()
        .bg(pal.bg_canvas)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .pb_3()
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(meta_chip(
                            &ev.kind_badge,
                            if ev.is_error { pal.danger } else { pal.accent },
                            if ev.is_error {
                                pal.danger_soft
                            } else {
                                pal.accent_soft
                            },
                            pal,
                        ))
                        .child(
                            div()
                                .text_size(pal.fonts.body)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(ev.title.clone()),
                        ),
                )
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .font_family(pal.mono_font_family)
                        .text_color(pal.text_muted)
                        .child(format_local_datetime(ev.timestamp)),
                ),
        )
        .child(render_smart_payload_card(
            &format!("ext-body-{}", ev.id),
            tr(locale, "Payload", "内容"),
            &ev.body,
            "text",
            false,
            json_state,
            json_dispatch.clone(),
            locale,
            pal,
        ))
        .child(render_json_card(
            &format!("ext-raw-{}", ev.id),
            tr(locale, "Raw Event JSON", "原始事件 JSON"),
            &ev.raw_json,
            None,
            false,
            false,
            false,
            json_state,
            json_dispatch,
            locale,
            pal,
        ))
        .into_any_element()
}

pub(super) fn meta_chip(label: &str, fg: gpui_kit::Hsla, bg: gpui_kit::Hsla, pal: &DesktopPalette) -> AnyElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.5))
        .rounded_sm()
        .bg(bg)
        .text_size(pal.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .font_family(pal.mono_font_family)
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

pub(super) fn kv_inline(key: &str, value: String, pal: &DesktopPalette) -> AnyElement {
    h_flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .text_size(pal.fonts.micro)
                .text_color(pal.text_muted)
                .child(format!("{key}:")),
        )
        .child(
            div()
                .text_size(pal.fonts.micro)
                .font_family(pal.mono_font_family)
                .text_color(pal.text_secondary)
                .child(value),
        )
        .into_any_element()
}
