//! Zero-box Flexbox renderers for committed [`SemanticBlock`]s and the live
//! streaming region (breathing thinking indicator, streaming Markdown, active
//! tool spinners, and `Ctrl+O` expandable recent tool details).

use iocraft::prelude::*;

use crate::ui_core::{NoticeLevel, SemanticBlock, ToolCallStatus, TurnPhase};
use crate::ui_iocraft::diff::render_file_diff_element;
use crate::ui_iocraft::markdown::render_markdown_element;
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PILL, ACCENT_PRIMARY, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS,
    COLOR_TEXT, COLOR_WARN, DOT_GLYPH, LEFT_ACCENT_BAR, PROMPT_GLYPH, SPINNER_FRAMES,
    THINKING_GLYPH, USER_PROMPT_BG, format_elapsed_ms, sanitize_terminal_text,
};

/// Maximum preview lines shown inline under a finalized tool-call card before
/// folding behind `… +N lines`.
pub const TOOL_PREVIEW_VISIBLE_LINES: usize = 6;

/// Formats a tool title like `"Read crates/llm/src/lib.rs"` into the concise
/// Claude-Code style `"Read(crates/llm/src/lib.rs)"`.
pub fn format_tool_call_label(tool_name: &str, concise_title: &str) -> String {
    let clean_title = sanitize_terminal_text(concise_title);
    let trimmed = clean_title.trim();
    if let Some((verb, arg)) = trimmed.split_once(' ') {
        let arg = arg.trim();
        if !arg.is_empty() && !verb.contains('(') {
            return format!("{verb}({arg})");
        }
    }
    if trimmed.is_empty() {
        sanitize_terminal_text(tool_name)
    } else {
        trimmed.to_owned()
    }
}

/// Splits text into styled segments where folded paste capsule labels
/// (`[Pasted text #1 · 52 lines]`) receive pill accent styling.
pub fn highlight_paste_capsules(
    text: &str,
    pasted_summaries: &[String],
    base_color: Color,
) -> Vec<MixedTextContent> {
    let clean = sanitize_terminal_text(text);
    if pasted_summaries.is_empty() {
        return vec![MixedTextContent::new(clean).color(base_color)];
    }

    let mut out = Vec::new();
    let mut rest = clean.as_str();
    while !rest.is_empty() {
        let next_match = pasted_summaries
            .iter()
            .filter(|s| !s.is_empty())
            .filter_map(|label| rest.find(label.as_str()).map(|pos| (pos, label.as_str())))
            .min_by_key(|(pos, _)| *pos);

        let Some((pos, label)) = next_match else {
            out.push(MixedTextContent::new(rest).color(base_color));
            break;
        };
        if pos > 0 {
            out.push(MixedTextContent::new(&rest[..pos]).color(base_color));
        }
        out.push(
            MixedTextContent::new(label)
                .color(ACCENT_PILL)
                .weight(Weight::Bold),
        );
        rest = &rest[pos + label.len()..];
    }

    if out.is_empty() {
        out.push(MixedTextContent::new("").color(base_color));
    }
    out
}

/// Renders any committed [`SemanticBlock`] into a zero-box `iocraft` element
/// ready to be pushed into native terminal scrollback.
pub fn render_semantic_block(
    block: &SemanticBlock,
    max_width: usize,
    expand_details: bool,
) -> AnyElement<'static> {
    match block {
        SemanticBlock::UserPromptBlock {
            display_text,
            pasted_summaries,
        } => render_user_prompt_block(display_text, pasted_summaries),
        SemanticBlock::ThinkingBlock {
            content,
            elapsed_ms,
            collapsed_by_default,
        } => render_thinking_block(content, *elapsed_ms, *collapsed_by_default && !expand_details),
        SemanticBlock::ToolCallBlock {
            tool_name,
            concise_title,
            status,
            elapsed_ms,
            preview_lines,
            hidden_line_count,
            is_error,
            ..
        } => render_tool_call_block(
            tool_name,
            concise_title,
            *status,
            *elapsed_ms,
            preview_lines,
            *hidden_line_count,
            *is_error,
            expand_details,
        ),
        SemanticBlock::FileDiffBlock {
            file_path,
            additions,
            deletions,
            hunks,
        } => render_file_diff_element(file_path, *additions, *deletions, hunks, max_width),
        SemanticBlock::AssistantMarkdownBlock { markdown_raw } => {
            element! {
                View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
                    #(render_markdown_element(markdown_raw, max_width))
                }
            }
            .into_any()
        }
        SemanticBlock::SystemNoticeBlock { level, message } => {
            render_system_notice_block(*level, message)
        }
    }
}

fn render_user_prompt_block(display_text: &str, pasted_summaries: &[String]) -> AnyElement<'static> {
    let clean = sanitize_terminal_text(display_text);
    let mut rows: Vec<AnyElement<'static>> = Vec::new();
    for (idx, line) in clean.split('\n').enumerate() {
        let mut spans = Vec::new();
        if idx == 0 {
            spans.push(
                MixedTextContent::new(PROMPT_GLYPH)
                    .color(ACCENT_PRIMARY)
                    .weight(Weight::Bold),
            );
        } else {
            spans.push(MixedTextContent::new("  ").color(COLOR_MUTED));
        }
        spans.extend(highlight_paste_capsules(line, pasted_summaries, COLOR_TEXT));
        rows.push(
            element! {
                MixedText(contents: spans, wrap: TextWrap::Wrap)
            }
            .into_any(),
        );
    }

    // Surface any pasted summary tags not already embedded verbatim in display_text.
    let extra_pills: Vec<&String> = pasted_summaries
        .iter()
        .filter(|label| !label.is_empty() && !clean.contains(label.as_str()))
        .collect();
    if !extra_pills.is_empty() {
        let mut pill_spans = vec![MixedTextContent::new("  ")];
        for (i, label) in extra_pills.iter().enumerate() {
            if i > 0 {
                pill_spans.push(MixedTextContent::new(" "));
            }
            pill_spans.push(
                MixedTextContent::new(sanitize_terminal_text(label))
                    .color(ACCENT_PILL)
                    .weight(Weight::Bold),
            );
        }
        rows.push(
            element! {
                MixedText(contents: pill_spans, wrap: TextWrap::Wrap)
            }
            .into_any(),
        );
    }

    element! {
        View(
            flex_direction: FlexDirection::Column,
            background_color: USER_PROMPT_BG,
            padding_left: 1,
            padding_right: 1,
            margin_top: 1,
            margin_bottom: 1,
        ) {
            #(rows)
        }
    }
    .into_any()
}

fn render_thinking_block(
    content: &str,
    elapsed_ms: Option<u64>,
    collapsed: bool,
) -> AnyElement<'static> {
    let summary = match elapsed_ms {
        Some(ms) => format!("{THINKING_GLYPH} Thought for {}", format_elapsed_ms(ms)),
        None => format!("{THINKING_GLYPH} Thought"),
    };

    if collapsed {
        return element! {
            View(margin_bottom: 1) {
                Text(content: summary, color: COLOR_MUTED, italic: true)
            }
        }
        .into_any();
    }

    let clean = sanitize_terminal_text(content);
    let body_rows: Vec<AnyElement<'static>> = clean
        .lines()
        .map(|line| {
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 1) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                    Text(content: line.to_owned(), color: COLOR_MUTED, italic: true)
                }
            }
            .into_any()
        })
        .collect();

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            Text(content: summary, color: COLOR_MUTED, italic: true)
            #(body_rows)
        }
    }
    .into_any()
}

#[allow(clippy::too_many_arguments)]
fn render_tool_call_block(
    tool_name: &str,
    concise_title: &str,
    status: ToolCallStatus,
    elapsed_ms: Option<u64>,
    preview_lines: &[String],
    hidden_line_count: usize,
    is_error: bool,
    expanded: bool,
) -> AnyElement<'static> {
    let dot_color = match status {
        ToolCallStatus::Success if !is_error => COLOR_SUCCESS,
        _ => COLOR_ERROR,
    };
    let label = format_tool_call_label(tool_name, concise_title);
    let mut header_spans = vec![
        MixedTextContent::new(format!("{DOT_GLYPH} ")).color(dot_color),
        MixedTextContent::new(label)
            .color(COLOR_TEXT)
            .weight(Weight::Bold),
    ];
    if let Some(ms) = elapsed_ms {
        header_spans.push(
            MixedTextContent::new(format!(" ({})", format_elapsed_ms(ms))).color(COLOR_MUTED),
        );
    }

    let visible_cap = if expanded {
        preview_lines.len()
    } else {
        TOOL_PREVIEW_VISIBLE_LINES
    };
    let shown = preview_lines.len().min(visible_cap);
    let folded_total = hidden_line_count.saturating_add(preview_lines.len().saturating_sub(shown));

    let mut body_rows: Vec<AnyElement<'static>> = Vec::with_capacity(shown + 1);
    let line_color = if is_error { COLOR_ERROR } else { COLOR_MUTED };
    for line in &preview_lines[..shown] {
        let clean = sanitize_terminal_text(line);
        body_rows.push(
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 2) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                    View(flex_grow: 1.0_f32, flex_shrink: 1.0_f32) {
                        Text(content: clean, color: line_color, wrap: TextWrap::Wrap)
                    }
                }
            }
            .into_any(),
        );
    }

    if folded_total > 0 {
        let hint = if expanded {
            format!("… +{folded_total} lines truncated upstream")
        } else {
            format!("… +{folded_total} lines (Ctrl+O to expand)")
        };
        body_rows.push(
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 2) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                    Text(content: hint, color: COLOR_DIM, italic: true)
                }
            }
            .into_any(),
        );
    }

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            MixedText(contents: header_spans)
            #(body_rows)
        }
    }
    .into_any()
}

fn render_system_notice_block(level: NoticeLevel, message: &str) -> AnyElement<'static> {
    let (bar_color, text_color) = match level {
        NoticeLevel::Info => (ACCENT_CODE, COLOR_MUTED),
        NoticeLevel::Warn => (COLOR_WARN, COLOR_WARN),
        NoticeLevel::Error => (COLOR_ERROR, COLOR_ERROR),
    };
    let clean = sanitize_terminal_text(message);
    let rows: Vec<AnyElement<'static>> = clean
        .lines()
        .map(|line| {
            element! {
                View(flex_direction: FlexDirection::Row, padding_left: 1) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: bar_color)
                    View(flex_grow: 1.0_f32, flex_shrink: 1.0_f32) {
                        Text(content: line.to_owned(), color: text_color, wrap: TextWrap::Wrap)
                    }
                }
            }
            .into_any()
        })
        .collect();

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            #(rows)
        }
    }
    .into_any()
}

/// Active running tool progress shown in the transient bottom viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveToolEntry {
    pub call_id: String,
    pub tool_name: String,
    pub concise_title: String,
}

/// Transient live-region state rendered immediately above the composer.
#[derive(Clone, Debug, Default)]
pub struct LiveStreamView {
    pub turn_phase: TurnPhase,
    pub spinner_tick: usize,
    pub thinking_elapsed_ms: u64,
    pub thinking_text: String,
    pub streaming_markdown: String,
    pub active_tools: Vec<ActiveToolEntry>,
    pub last_tool_block: Option<SemanticBlock>,
    pub expand_last_tool: bool,
}

/// Renders the transient live streaming section (breathing thinking status,
/// live Markdown delta, spinning active tool calls, and optional `Ctrl+O`
/// expanded recent tool drawer).
pub fn render_live_stream_element(live: &LiveStreamView, max_width: usize) -> AnyElement<'static> {
    let mut sections: Vec<AnyElement<'static>> = Vec::new();

    if live.expand_last_tool
        && let Some(block) = &live.last_tool_block
    {
        sections.push(
            element! {
                View(flex_direction: FlexDirection::Column) {
                    Text(content: "Recent tool detail (Ctrl+O to fold)", color: COLOR_DIM, italic: true)
                    #(render_semantic_block(block, max_width, true))
                }
            }
            .into_any(),
        );
    }

    let spinner = SPINNER_FRAMES[live.spinner_tick % SPINNER_FRAMES.len()];

    if matches!(live.turn_phase, TurnPhase::Thinking) || !live.thinking_text.is_empty() {
        let elapsed_str = format_elapsed_ms(live.thinking_elapsed_ms);
        let pulse_color = if (live.spinner_tick / 3).is_multiple_of(2) {
            ACCENT_PRIMARY
        } else {
            COLOR_MUTED
        };
        let header = format!("{THINKING_GLYPH} Thinking... ({elapsed_str})");
        let preview_lines: Vec<String> = sanitize_terminal_text(&live.thinking_text)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(str::to_owned)
            .collect();
        let preview_rows: Vec<AnyElement<'static>> = preview_lines
            .into_iter()
            .map(|line| {
                element! {
                    View(flex_direction: FlexDirection::Row, padding_left: 2) {
                        Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                        Text(content: line, color: COLOR_MUTED, italic: true, wrap: TextWrap::Wrap)
                    }
                }
                .into_any()
            })
            .collect();

        sections.push(
            element! {
                View(flex_direction: FlexDirection::Column) {
                    Text(content: header, color: pulse_color, italic: true)
                    #(preview_rows)
                }
            }
            .into_any(),
        );
    }

    if !live.streaming_markdown.is_empty() {
        sections.push(render_markdown_element(&live.streaming_markdown, max_width));
    }

    for tool in &live.active_tools {
        let label = format_tool_call_label(&tool.tool_name, &tool.concise_title);
        sections.push(
            element! {
                View(flex_direction: FlexDirection::Row) {
                    Text(content: format!("{spinner} "), color: ACCENT_PRIMARY)
                    Text(content: label, color: COLOR_TEXT, weight: Weight::Bold)
                }
            }
            .into_any(),
        );
    }

    if live.active_tools.is_empty()
        && live.streaming_markdown.is_empty()
        && live.thinking_text.is_empty()
        && matches!(live.turn_phase, TurnPhase::Streaming | TurnPhase::RunningTool)
    {
        let label = if matches!(live.turn_phase, TurnPhase::RunningTool) {
            "Running tool..."
        } else {
            "Generating..."
        };
        sections.push(
            element! {
                View(flex_direction: FlexDirection::Row) {
                    Text(content: format!("{spinner} "), color: ACCENT_PRIMARY)
                    Text(content: label, color: COLOR_MUTED, italic: true)
                }
            }
            .into_any(),
        );
    }

    element! {
        View(flex_direction: FlexDirection::Column) {
            #(sections)
        }
    }
    .into_any()
}
