//! Continuous chronological Conversation Stream view for the Call Trace Inspector.
//!
//! Renders all LLM calls directly as readable Input / Output semantic conversation cards
//! (`05 主会话 [工具调用]  IN 53,036 · OUT 279 · 5.80s · 10:50:32`), deduplicating repeated
//! history context across consecutive turns while preserving instant Raw JSON drill-down.

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, div, px, rgb,
};

use crate::domain::{
    CallTraceFilter, DialogueBlock, DialogueBlockKind, FinishBadgeTone, RenderedTraceTurn,
    TraceDisplayOptions, TraceSearchHit, TraceSearchIndex, format_comma_u64,
    format_duration_compact, format_local_hms, format_role_label,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;

use super::dialogue_blocks::{BlockSearchHighlight, render_dialogue_block_card};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_conversation_stream(
    app_state: &Entity<AppState>,
    turns: &[RenderedTraceTurn],
    active_filter: CallTraceFilter,
    selected_item_id: Option<&str>,
    display_opts: TraceDisplayOptions,
    search_index: &TraceSearchIndex,
    active_hit: Option<&TraceSearchHit>,
    all_blocks_collapsed: bool,
    toggled_blocks: &HashSet<String>,
    expanded_history_calls: &HashSet<String>,
    expanded_sys_prefix_calls: &HashSet<String>,
    stream_scroll: &ScrollHandle,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let has_query = !search_index.query.is_empty();
    let visible_turns: Vec<&RenderedTraceTurn> = turns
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
            if !filter_ok {
                return false;
            }
            if has_query && display_opts.only_matched_calls {
                return search_index.hits_for_item(&turn.item_id) > 0;
            }
            true
        })
        .collect();

    if visible_turns.is_empty() {
        return v_flex()
            .id("trace-stream-empty")
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .bg(pal.bg_canvas)
            .child(
                div()
                    .text_size(pal.fonts.sm)
                    .text_color(pal.text_muted)
                    .child(if has_query && display_opts.only_matched_calls {
                        tr(
                            locale,
                            "No calls matched the current search query.",
                            "没有调用记录命中当前搜索关键词。",
                        )
                    } else {
                        tr(
                            locale,
                            "No trace items match the current filter.",
                            "当前筛选条件下没有匹配的调用记录。",
                        )
                    }),
            )
            .test_support()
            .into_any_element();
    }

    let cards: Vec<AnyElement> = visible_turns
        .into_iter()
        .map(|turn| {
            let is_selected = selected_item_id == Some(turn.item_id.as_str());
            render_stream_turn_card(
                app_state,
                turn,
                is_selected,
                display_opts,
                search_index,
                active_hit,
                all_blocks_collapsed,
                toggled_blocks,
                expanded_history_calls.contains(&turn.item_id),
                expanded_sys_prefix_calls.contains(&turn.item_id),
                locale,
                pal,
            )
        })
        .collect();

    div()
        .id("trace-stream-scroll")
        .size_full()
        .min_h_0()
        .min_w_0()
        .bg(pal.bg_canvas)
        .child(
            v_flex()
                .id("trace-stream-scroll-inner")
                .track_scroll(stream_scroll)
                .size_full()
                .min_h_0()
                .min_w_0()
                .overflow_y_scrollbar()
                .p_4()
                .gap_3p5()
                .children(cards),
        )
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_stream_turn_card(
    app_state: &Entity<AppState>,
    turn: &RenderedTraceTurn,
    is_selected: bool,
    display_opts: TraceDisplayOptions,
    search_index: &TraceSearchIndex,
    active_hit: Option<&TraceSearchHit>,
    all_blocks_collapsed: bool,
    toggled_blocks: &HashSet<String>,
    history_expanded: bool,
    sys_prefix_expanded: bool,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let is_block_collapsed = |key: &str| {
        if toggled_blocks.contains(key) {
            !all_blocks_collapsed
        } else {
            all_blocks_collapsed
        }
    };

    let item_hits = search_index.hits_for_item(&turn.item_id);
    let has_active_hit = active_hit.is_some_and(|h| h.item_id == turn.item_id);

    let (badge_fg, badge_bg) = match turn.finish_tone {
        FinishBadgeTone::Success => (pal.success, pal.bg_canvas),
        FinishBadgeTone::Accent => (pal.accent, pal.accent_soft),
        FinishBadgeTone::Warning => (pal.warning, pal.warning_soft),
        FinishBadgeTone::Danger => (pal.danger, pal.danger_soft),
        FinishBadgeTone::Muted => (pal.text_secondary, pal.bg_canvas),
    };

    let border_color = if has_active_hit {
        Hsla::from(rgb(0xF59E0B)).opacity(0.75)
    } else if is_selected {
        pal.accent.opacity(0.65)
    } else if turn.is_error {
        pal.danger.opacity(0.45)
    } else {
        pal.border_subtle
    };

    let role_display = format_role_label(&turn.role, locale);
    let seq_str = format!("{:02}", turn.seq);
    let local_hms = format_local_hms(turn.finished_at);
    let telemetry_str = if turn.is_llm_call {
        format!(
            "IN {}  ·  OUT {}  ·  {}  ·  {}",
            format_comma_u64(turn.input_tokens),
            format_comma_u64(turn.output_tokens),
            format_duration_compact(turn.duration_ms),
            local_hms
        )
    } else if turn.duration_ms > 0 {
        format!("{}  ·  {}", format_duration_compact(turn.duration_ms), local_hms)
    } else {
        local_hms
    };

    let st_jump_json = app_state.clone();
    let jump_item_id = turn.item_id.clone();

    let header_bar = h_flex()
        .w_full()
        .min_w_0()
        .px_3p5()
        .py_2()
        .gap_2()
        .flex_wrap()
        .items_center()
        .justify_between()
        .bg(pal.bg_sidebar)
        .border_b_1()
        .border_color(pal.border_subtle)
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .child(seq_str),
                )
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .child(role_display),
                )
                .child(
                    div()
                        .px_2()
                        .py(px(1.5))
                        .rounded_md()
                        .bg(badge_bg)
                        .border_1()
                        .border_color(pal.border_subtle)
                        .text_size(pal.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(badge_fg)
                        .child(turn.finish_badge(locale)),
                )
                .when(item_hits > 0, |row| {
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
                                Locale::ZhCn => format!("{item_hits} 命中"),
                                Locale::EnUs => format!("{item_hits} hits"),
                            }),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(telemetry_str),
                )
                .child(
                    h_flex()
                        .id(ElementId::Name(
                            format!("trace-stream-raw-{}", turn.item_id).into(),
                        ))
                        .cursor_pointer()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(1.5))
                        .rounded_sm()
                        .bg(pal.bg_surface)
                        .border_1()
                        .border_color(pal.border_subtle)
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            let id = jump_item_id.clone();
                            st_jump_json.update(cx, |s, cx| {
                                s.store.jump_to_call_trace_raw_json(id);
                                cx.notify();
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Code)
                                .size(pal.icon(11.0))
                                .text_color(pal.text_muted),
                        )
                        .child(
                            div()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child("JSON"),
                        )
                        .test_support(),
                ),
        );

    let filter_block = |b: &DialogueBlock| -> bool {
        match b.kind {
            DialogueBlockKind::Thinking => display_opts.show_thinking,
            DialogueBlockKind::ToolCallInput | DialogueBlockKind::ToolResultOutput => {
                display_opts.show_tools
            }
            DialogueBlockKind::SystemPrefix => display_opts.show_system_prefix,
            _ => true,
        }
    };

    let make_search_ctx = |block: &DialogueBlock| -> Option<BlockSearchHighlight<'_>> {
        if search_index.query.is_empty() {
            return None;
        }
        let hc = search_index.hits_for_block(&block.block_key);
        let active_idx = active_hit
            .filter(|h| h.block_key == block.block_key)
            .map(|h| h.match_index_in_block);
        Some(BlockSearchHighlight {
            query: &search_index.query,
            hit_count: hc,
            active_match_index: active_idx,
        })
    };

    let visible_inputs: Vec<&DialogueBlock> =
        turn.input_blocks.iter().filter(|b| filter_block(b)).collect();
    let visible_history: Vec<&DialogueBlock> = turn
        .history_blocks
        .iter()
        .filter(|b| filter_block(b))
        .collect();
    let visible_outputs: Vec<&DialogueBlock> = turn
        .output_blocks
        .iter()
        .filter(|b| filter_block(b))
        .collect();
    let no_visible_io = visible_inputs.is_empty() && visible_outputs.is_empty();

    let show_history_body = display_opts.show_history_context || history_expanded;
    let has_context_pills = !visible_history.is_empty()
        || (display_opts.show_system_prefix && turn.system_prefix_block.is_some());

    let mut body = v_flex().w_full().min_w_0().p_3().gap_3();

    // Context disclosure pills (`前文历史消息` + `系统提示词`)
    if has_context_pills {
        let st_hist = app_state.clone();
        let hist_call_id = turn.item_id.clone();
        let st_sys = app_state.clone();
        let sys_call_id = turn.item_id.clone();

        body = body.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(!visible_history.is_empty(), |row| {
                    let hist_count = visible_history.len();
                    row.child(
                        h_flex()
                            .id(ElementId::Name(
                                format!("trace-hist-toggle-{}", turn.item_id).into(),
                            ))
                            .cursor_pointer()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py(px(2.5))
                            .rounded_md()
                            .bg(pal.bg_canvas)
                            .border_1()
                            .border_color(pal.border_subtle)
                            .hover(|s| s.bg(pal.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                let id = hist_call_id.clone();
                                st_hist.update(cx, |s, cx| {
                                    s.store.toggle_call_trace_history(id);
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(if show_history_body {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(pal.icon(11.5))
                                .text_color(pal.text_muted),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_secondary)
                                    .child(match locale {
                                        Locale::ZhCn => format!("前文历史消息 ({hist_count} 条)"),
                                        Locale::EnUs => format!("Prior history ({hist_count})"),
                                    }),
                            )
                            .test_support(),
                    )
                })
                .when(
                    display_opts.show_system_prefix && turn.system_prefix_block.is_some(),
                    |row| {
                        let chars = turn
                            .system_prefix_block
                            .as_ref()
                            .map_or(0, |b| b.content.chars().count());
                        row.child(
                            h_flex()
                                .id(ElementId::Name(
                                    format!("trace-stream-sys-{}", turn.item_id).into(),
                                ))
                                .cursor_pointer()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py(px(2.5))
                                .rounded_md()
                                .bg(pal.bg_canvas)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    let id = sys_call_id.clone();
                                    st_sys.update(cx, |s, cx| {
                                        s.store.toggle_call_trace_stream_sys_prefix(id);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(if sys_prefix_expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(pal.icon(11.5))
                                    .text_color(pal.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_secondary)
                                        .child(format!("System Prefix ({} chars)", format_comma_u64(chars as u64))),
                                )
                                .test_support(),
                        )
                    },
                ),
        );
    }

    if display_opts.show_system_prefix
        && sys_prefix_expanded
        && let Some(ref sys_blk) = turn.system_prefix_block
    {
        body = body.child(render_dialogue_block_card(
            app_state,
            sys_blk,
            is_block_collapsed(&sys_blk.block_key),
            make_search_ctx(sys_blk),
            locale,
            pal,
        ));
    }

    if show_history_body && !visible_history.is_empty() {
        body = body.child(
            v_flex()
                .w_full()
                .min_w_0()
                .pl_3()
                .gap_2()
                .border_l_2()
                .border_color(pal.border)
                .children(visible_history.into_iter().map(|b| {
                    render_dialogue_block_card(
                        app_state,
                        b,
                        is_block_collapsed(&b.block_key),
                        make_search_ctx(b),
                        locale,
                        pal,
                    )
                })),
        );
    }

    // Input section (`输入`)
    if !visible_inputs.is_empty() {
        body = body.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_secondary)
                        .child(tr(locale, "Input", "输入")),
                )
                .children(visible_inputs.into_iter().map(|b| {
                    render_dialogue_block_card(
                        app_state,
                        b,
                        is_block_collapsed(&b.block_key),
                        make_search_ctx(b),
                        locale,
                        pal,
                    )
                })),
        );
    }

    // Output section (`输出`)
    if !visible_outputs.is_empty() {
        body = body.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_secondary)
                        .child(tr(locale, "Output", "输出")),
                )
                .children(visible_outputs.into_iter().map(|b| {
                    render_dialogue_block_card(
                        app_state,
                        b,
                        is_block_collapsed(&b.block_key),
                        make_search_ctx(b),
                        locale,
                        pal,
                    )
                })),
        );
    }

    if turn.is_summary_fallback && no_visible_io {
        body = body.child(
            div()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(pal.warning_soft)
                .text_size(pal.fonts.xs)
                .text_color(pal.text_secondary)
                .child(tr(
                    locale,
                    "Legacy events.jsonl summary entry (no full dialogue payload captured).",
                    "该条记录来自旧会话 events.jsonl 摘要（未捕获完整对话正文）。",
                )),
        );
    }

    v_flex()
        .id(ElementId::Name(format!("trace-turn-{}", turn.item_id).into()))
        .w_full()
        .min_w_0()
        .rounded_xl()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(border_color)
        .overflow_hidden()
        .child(header_bar)
        .child(body)
        .test_support()
        .into_any_element()
}
