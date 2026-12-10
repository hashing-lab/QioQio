//! Zero-box Flexbox renderer for `/context` (`SemanticBlock::ContextInspectorBlock`):
//! renders the overview header, single-line 5-color proportional progress bar,
//! and detailed token breakdown for System Prefix, Tools & MCP, Skills & State,
//! and History & M05 Compression.

use iocraft::prelude::*;

use crate::policy::telemetry::format_compact_tokens;
use crate::ui_core::{
    ContextInspectorData, ContextSegmentKind, allocate_bar_cells, format_thousands,
};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PILL, ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED, COLOR_SUCCESS, COLOR_TEXT,
    COLOR_WARN, DOT_GLYPH, LEFT_ACCENT_BAR, sanitize_terminal_text,
};

fn segment_color(kind: ContextSegmentKind) -> Color {
    match kind {
        ContextSegmentKind::SystemRules => ACCENT_CODE,
        ContextSegmentKind::ToolsMcp => ACCENT_PRIMARY,
        ContextSegmentKind::SkillsBlackboard => ACCENT_PILL,
        ContextSegmentKind::MessagesIo => COLOR_SUCCESS,
        ContextSegmentKind::FreeHeadroom => COLOR_DIM,
    }
}

fn segment_glyph(kind: ContextSegmentKind) -> char {
    match kind {
        ContextSegmentKind::FreeHeadroom => '░',
        _ => '█',
    }
}

/// Renders [`ContextInspectorData`] into a colored zero-box Flexbox element.
pub fn render_context_inspector_block(
    data: &ContextInspectorData,
    max_width: usize,
) -> AnyElement<'static> {
    let w = max_width.max(40);
    let model = sanitize_terminal_text(&data.model_id);
    let pct_color = if data.used_pct >= 80.0 {
        COLOR_WARN
    } else if data.used_pct >= 60.0 {
        ACCENT_PRIMARY
    } else {
        COLOR_SUCCESS
    };

    // 1. Overview header
    let header_spans = vec![
        MixedTextContent::new(format!("{DOT_GLYPH} Context Usage "))
            .color(ACCENT_PRIMARY)
            .weight(Weight::Bold),
        MixedTextContent::new(format!("· {model} · ")).color(COLOR_TEXT),
        MixedTextContent::new(format!(
            "{} / {} tokens",
            format_thousands(data.used_tokens),
            format_thousands(data.window_tokens)
        ))
        .color(COLOR_TEXT)
        .weight(Weight::Bold),
        MixedTextContent::new(format!(" · {:.1}%", data.used_pct))
            .color(pct_color)
            .weight(Weight::Bold),
    ];

    let ceiling_line = format!(
        "Output ceiling: {} ({}) · Free headroom: {} tokens",
        format_compact_tokens(u64::from(data.output_ceiling_tokens)),
        sanitize_terminal_text(&data.output_ceiling_source),
        format_thousands(data.free_headroom_tokens),
    );

    // 2. Single-line multi-color proportional bar across the 5 categories
    let bar_width = w.saturating_sub(6).clamp(24, 60);
    let cells = allocate_bar_cells(&data.segments, data.window_tokens, bar_width);
    let mut bar_spans = Vec::with_capacity(data.segments.len() + 2);
    bar_spans.push(MixedTextContent::new("  ").color(COLOR_DIM));
    for (seg, count) in data.segments.iter().zip(cells.iter()) {
        if *count == 0 {
            continue;
        }
        let chunk: String = std::iter::repeat_n(segment_glyph(seg.kind), *count).collect();
        bar_spans.push(MixedTextContent::new(chunk).color(segment_color(seg.kind)));
    }

    // 3. Five-segment breakdown rows
    let mut seg_rows: Vec<AnyElement<'static>> = Vec::with_capacity(data.segments.len());
    for seg in &data.segments {
        let color = segment_color(seg.kind);
        let swatch = if seg.kind == ContextSegmentKind::FreeHeadroom {
            "░ "
        } else {
            "■ "
        };
        let spans = vec![
            MixedTextContent::new(swatch).color(color),
            MixedTextContent::new(format!("{:<20}", seg.label)).color(COLOR_TEXT),
            MixedTextContent::new(format!("{:>10} tokens", format_thousands(seg.tokens)))
                .color(COLOR_TEXT)
                .weight(Weight::Bold),
            MixedTextContent::new(format!("  ({:>5.1}%)", seg.pct)).color(COLOR_MUTED),
        ];
        seg_rows.push(
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 2) {
                    MixedText(contents: spans, wrap: TextWrap::NoWrap)
                }
            }
            .into_any(),
        );
    }

    // 4. Detailed per-section lines
    let mut detail_rows: Vec<AnyElement<'static>> = Vec::new();
    for (label, tokens, pct) in data.cost_rows() {
        detail_rows.push(element! {
            View(padding_left: 1) {
                Text(content: format!("{label} · {} tokens ({pct:.1}%)", format_thousands(tokens)), color: COLOR_TEXT, wrap: TextWrap::Wrap)
            }
        }.into_any());
    }
    detail_rows.push(element! {
        View(padding_left: 1) {
            Text(content: format!(".spills saved {} bytes of tool output this session", format_thousands(data.spill_saved_bytes)), color: COLOR_MUTED, wrap: TextWrap::Wrap)
        }
    }.into_any());

    // System Prefix
    let cache_text = if data.prefix_cache_stable {
        "KV-cache stable (0 resets)"
    } else {
        "KV-cache reset observed"
    };
    let cache_color = if data.prefix_cache_stable {
        COLOR_SUCCESS
    } else {
        COLOR_WARN
    };
    detail_rows.push(
        element! {
            View(flex_direction: FlexDirection::Row, padding_left: 1) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: ACCENT_CODE)
                MixedText(
                    contents: vec![
                        MixedTextContent::new("System Prefix: ").color(COLOR_TEXT).weight(Weight::Bold),
                        MixedTextContent::new(format!(
                            "static {} + rules {} tokens · ",
                            format_thousands(data.static_system_prefix_tokens),
                            format_thousands(data.project_rules_tokens)
                        )).color(COLOR_MUTED),
                        MixedTextContent::new(cache_text).color(cache_color),
                    ],
                    wrap: TextWrap::Wrap,
                )
            }
        }
        .into_any(),
    );

    // Tools & MCP
    detail_rows.push(
        element! {
            View(flex_direction: FlexDirection::Row, padding_left: 1) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: ACCENT_PRIMARY)
                MixedText(
                    contents: vec![
                        MixedTextContent::new("Tools & MCP: ").color(COLOR_TEXT).weight(Weight::Bold),
                        MixedTextContent::new(format!(
                            "{} visible · built-in {} + MCP {} tokens",
                            data.visible_tool_count,
                            format_thousands(data.builtin_tools_tokens),
                            format_thousands(data.mcp_tools_tokens)
                        )).color(COLOR_MUTED),
                    ],
                    wrap: TextWrap::Wrap,
                )
            }
        }
        .into_any(),
    );
    for grp in &data.mcp_groups {
        let srv = sanitize_terminal_text(&grp.server);
        let st = sanitize_terminal_text(&grp.status);
        detail_rows.push(
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 3) {
                    Text(
                        content: format!(
                            "MCP {srv} [{st}]: {} tools · {} tokens",
                            grp.tool_count,
                            format_thousands(grp.tokens)
                        ),
                        color: COLOR_MUTED,
                        wrap: TextWrap::Wrap,
                    )
                }
            }
            .into_any(),
        );
    }
    if !data.top_tools.is_empty() {
        let top_str: Vec<String> = data
            .top_tools
            .iter()
            .map(|t| {
                let name = sanitize_terminal_text(&t.name);
                match &t.server {
                    Some(srv) => format!(
                        "{name}@{} ({})",
                        sanitize_terminal_text(srv),
                        format_thousands(t.tokens)
                    ),
                    None => format!("{name} ({})", format_thousands(t.tokens)),
                }
            })
            .collect();
        detail_rows.push(
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 3) {
                    Text(
                        content: format!("Top tools: {}", top_str.join(", ")),
                        color: COLOR_DIM,
                        wrap: TextWrap::Wrap,
                    )
                }
            }
            .into_any(),
        );
    }

    // Skills & Blackboard
    detail_rows.push(
        element! {
            View(flex_direction: FlexDirection::Row, padding_left: 1) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: ACCENT_PILL)
                MixedText(
                    contents: vec![
                        MixedTextContent::new("Skills & State: ").color(COLOR_TEXT).weight(Weight::Bold),
                        MixedTextContent::new(format!(
                            "M02 index {} + loaded {} ({} loaded / {} available) · M04 blackboard {} ({} facts)",
                            format_thousands(data.skill_index_tokens),
                            format_thousands(data.loaded_skills_tokens),
                            data.loaded_skills_count,
                            data.available_skills_count,
                            format_thousands(data.blackboard_projection_tokens),
                            data.blackboard_facts_count
                        )).color(COLOR_MUTED),
                    ],
                    wrap: TextWrap::Wrap,
                )
            }
        }
        .into_any(),
    );

    // History & Compression
    let msg_thresh = data
        .compaction_message_threshold
        .map_or_else(|| "off".to_owned(), |n| n.to_string());
    detail_rows.push(
        element! {
            View(flex_direction: FlexDirection::Row, padding_left: 1) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_SUCCESS)
                MixedText(
                    contents: vec![
                        MixedTextContent::new("History & M05: ").color(COLOR_TEXT).weight(Weight::Bold),
                        MixedTextContent::new(format!(
                            "user/asst {} + tool IO {} · msgs {}/{msg_thresh} · autocompact at {}% ({} headroom) · ",
                            format_thousands(data.user_assistant_tokens),
                            format_thousands(data.tool_io_tokens),
                            data.compaction_message_count,
                            data.autocompact_trigger_pct,
                            format_thousands(data.headroom_to_autocompact_tokens)
                        )).color(COLOR_MUTED),
                        MixedTextContent::new(format!("tip: /compact [{}]", data.compaction_target_tokens))
                            .color(ACCENT_CODE),
                    ],
                    wrap: TextWrap::Wrap,
                )
            }
        }
        .into_any(),
    );

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1, width: w as u32) {
            MixedText(contents: header_spans, wrap: TextWrap::Wrap)
            View(padding_left: 2) {
                Text(content: ceiling_line, color: COLOR_MUTED, wrap: TextWrap::Wrap)
            }
            MixedText(contents: bar_spans, wrap: TextWrap::NoWrap)
            #(seg_rows)
            View(flex_direction: FlexDirection::Column, margin_top: 1) {
                #(detail_rows)
            }
        }
    }
    .into_any()
}
