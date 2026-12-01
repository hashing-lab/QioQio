//! Zero-box Flexbox renderers for committed [`SemanticBlock`]s and the live
//! streaming region (breathing thinking indicator, streaming Markdown, active
//! tool spinners, and `Ctrl+O` expandable recent tool details).

use iocraft::prelude::*;

use crate::ui_core::{NoticeLevel, SemanticBlock, ToolCallStatus, TurnPhase, wrap_visual_lines};
use crate::ui_iocraft::banner::render_startup_banner_element;
use crate::ui_iocraft::context_view::render_context_inspector_block;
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
/// Safety ceiling on visual lines rendered per expanded tool/thinking block in
/// `Ctrl+O` detailed transcript mode so multi-megabyte outputs never stall layout.
pub const MAX_EXPANDED_DETAIL_LINES: usize = 400;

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
/// ready to be pushed into the transcript pane.
pub fn render_semantic_block(
    block: &SemanticBlock,
    max_width: usize,
    expand_details: bool,
) -> AnyElement<'static> {
    render_semantic_block_with_full_output(block, max_width, expand_details, None)
}

/// Renders a committed [`SemanticBlock`], optionally substituting full
/// untruncated tool output when `expand_details` (`Ctrl+O` detailed transcript
/// mode) is active.
pub fn render_semantic_block_with_full_output(
    block: &SemanticBlock,
    max_width: usize,
    expand_details: bool,
    full_tool_output: Option<&str>,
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
        } => render_thinking_block(
            content,
            *elapsed_ms,
            *collapsed_by_default && !expand_details,
            max_width,
        ),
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
            full_tool_output,
            max_width,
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
        SemanticBlock::ContextInspectorBlock(data) => {
            render_context_inspector_block(data, max_width)
        }
        SemanticBlock::WelcomeBannerBlock {
            app_name,
            version,
            workdir,
            model_id,
            scenario_id,
        } => render_startup_banner_element(
            app_name,
            version,
            workdir,
            model_id,
            scenario_id,
            max_width,
        ),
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
    max_width: usize,
) -> AnyElement<'static> {
    let summary = match elapsed_ms {
        Some(ms) => format!("{THINKING_GLYPH} Thought for {}", format_elapsed_ms(ms)),
        None => format!("{THINKING_GLYPH} Thought"),
    };

    if collapsed {
        let has_body = !content.trim().is_empty();
        let mut spans = vec![MixedTextContent::new(summary).color(COLOR_MUTED).italic()];
        if has_body {
            spans.push(
                MixedTextContent::new(" (ctrl+o to expand)")
                    .color(COLOR_DIM)
                    .italic(),
            );
        }
        return element! {
            View(margin_bottom: 1) {
                MixedText(contents: spans, wrap: TextWrap::Wrap)
            }
        }
        .into_any();
    }

    let body_width = max_width.saturating_sub(4).max(16);
    let wrapped = wrap_visual_lines(content, body_width);
    let shown = wrapped.len().min(MAX_EXPANDED_DETAIL_LINES);
    let omitted = wrapped.len().saturating_sub(shown);
    let mut body_rows: Vec<AnyElement<'static>> = wrapped
        .into_iter()
        .take(shown)
        .map(|line| {
            let text = if line.is_empty() { " ".to_owned() } else { line };
            element! {
                View(padding_left: 1) {
                    MixedText(
                        wrap: TextWrap::NoWrap,
                        contents: vec![
                            MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(ACCENT_CODE),
                            MixedTextContent::new(text).color(COLOR_MUTED).italic(),
                        ],
                    )
                }
            }
            .into_any()
        })
        .collect();
    if omitted > 0 {
        body_rows.push(
            element! {
                View(padding_left: 1) {
                    MixedText(
                        wrap: TextWrap::NoWrap,
                        contents: vec![
                            MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_DIM),
                            MixedTextContent::new(format!("… +{omitted} more lines truncated for display"))
                                .color(COLOR_DIM)
                                .italic(),
                        ],
                    )
                }
            }
            .into_any(),
        );
    }

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            MixedText(
                contents: vec![
                    MixedTextContent::new(summary)
                        .color(ACCENT_CODE)
                        .italic()
                        .weight(Weight::Bold),
                    MixedTextContent::new(" · expanded").color(COLOR_DIM).italic(),
                ],
                wrap: TextWrap::Wrap,
            )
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
    full_tool_output: Option<&str>,
    max_width: usize,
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

    if expanded {
        let body_width = max_width.saturating_sub(5).max(16);
        let (visual_lines, logical_total, upstream_hidden) = match full_tool_output {
            Some(raw) if !raw.is_empty() => {
                let logical = raw.lines().count().max(1);
                (wrap_visual_lines(raw, body_width), logical, 0usize)
            }
            _ => {
                let joined = preview_lines.join("\n");
                let visual = if preview_lines.is_empty() {
                    Vec::new()
                } else {
                    wrap_visual_lines(&joined, body_width)
                };
                (visual, preview_lines.len().saturating_add(hidden_line_count), hidden_line_count)
            }
        };
        if logical_total > TOOL_PREVIEW_VISIBLE_LINES {
            header_spans.push(
                MixedTextContent::new(format!(" · {logical_total} lines")).color(COLOR_DIM),
            );
        }
        let shown = visual_lines.len().min(MAX_EXPANDED_DETAIL_LINES);
        let display_omitted = visual_lines.len().saturating_sub(shown);
        let bar_color = if is_error { COLOR_ERROR } else { ACCENT_CODE };
        let line_color = if is_error { COLOR_ERROR } else { COLOR_TEXT };
        let mut body_rows: Vec<AnyElement<'static>> = Vec::with_capacity(shown + 1);
        for line in visual_lines.into_iter().take(shown) {
            let text = if line.is_empty() { " ".to_owned() } else { line };
            body_rows.push(
                element! {
                    View(padding_left: 2) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(bar_color),
                                MixedTextContent::new(text).color(line_color),
                            ],
                        )
                    }
                }
                .into_any(),
            );
        }
        let extra_hidden = display_omitted.saturating_add(upstream_hidden);
        if extra_hidden > 0 {
            let hint = if display_omitted > 0 {
                format!("… +{extra_hidden} more lines truncated for display")
            } else {
                format!("… +{extra_hidden} lines truncated upstream")
            };
            body_rows.push(
                element! {
                    View(padding_left: 2) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_DIM),
                                MixedTextContent::new(hint).color(COLOR_DIM).italic(),
                            ],
                        )
                    }
                }
                .into_any(),
            );
        }
        return element! {
            View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
                MixedText(contents: header_spans)
                #(body_rows)
            }
        }
        .into_any();
    }

    let shown = preview_lines.len().min(TOOL_PREVIEW_VISIBLE_LINES);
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
        let hint = format!("… +{folded_total} lines (Ctrl+O to expand)");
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
    /// True while `Ctrl+O` Detailed Transcript Mode is active (expands all
    /// thinking & tool blocks in-place and shows deeper live thinking lines).
    pub detailed_transcript: bool,
    /// Count of expandable thinking/tool blocks currently in the transcript.
    pub expandable_count: usize,
}

/// Renders the compact 1-line Claude Code / Codex-style mode indicator shown
/// right above the composer while `Ctrl+O` Detailed Transcript Mode is active.
pub fn render_detailed_transcript_bar(
    expandable_count: usize,
    max_width: usize,
) -> AnyElement<'static> {
    let w = max_width.max(24);
    let count_part = if expandable_count > 0 {
        format!(" ({expandable_count} expanded)")
    } else {
        String::new()
    };
    let tail = " · PgUp/PgDn scroll · Alt+[/] jump · ^O/Esc collapse";
    let prefix = " ▸ Detailed transcript";
    let used = prefix.chars().count() + count_part.chars().count();
    let rem = w.saturating_sub(used);
    let tail_clipped: String = if tail.chars().count() <= rem {
        tail.to_owned()
    } else if rem >= 16 {
        " · ^O/Esc collapse".to_owned()
    } else {
        String::new()
    };

    let mut spans = vec![
        MixedTextContent::new(prefix)
            .color(ACCENT_PRIMARY)
            .weight(Weight::Bold),
    ];
    if !count_part.is_empty() {
        spans.push(MixedTextContent::new(count_part).color(ACCENT_CODE));
    }
    if !tail_clipped.is_empty() {
        spans.push(MixedTextContent::new(tail_clipped).color(COLOR_DIM));
    }
    element! {
        View(width: w as u32) {
            MixedText(contents: spans, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

/// Renders the transient live streaming section (breathing thinking status,
/// capped tail of live streaming output, and spinning active tool calls).
///
/// Every row uses pre-wrapped `TextWrap::NoWrap` and strict line caps so the
/// bottom live viewport NEVER exceeds terminal height or triggers `iocraft`'s
/// full-screen `ClearType::Purge` scrollback wipe.
pub fn render_live_stream_element(live: &LiveStreamView, max_width: usize) -> AnyElement<'static> {
    let w = max_width.max(20);
    let mut sections: Vec<AnyElement<'static>> = Vec::new();
    let spinner = SPINNER_FRAMES[live.spinner_tick % SPINNER_FRAMES.len()];

    if matches!(live.turn_phase, TurnPhase::Thinking) || !live.thinking_text.is_empty() {
        let elapsed_str = format_elapsed_ms(live.thinking_elapsed_ms);
        let pulse_color = if (live.spinner_tick / 3).is_multiple_of(2) {
            ACCENT_PRIMARY
        } else {
            COLOR_MUTED
        };
        let header = if live.detailed_transcript {
            format!("{THINKING_GLYPH} Thinking... ({elapsed_str})")
        } else {
            format!("{THINKING_GLYPH} Thinking... ({elapsed_str}) (ctrl+o to expand)")
        };
        let thinking_tail_cap = if live.detailed_transcript { 8 } else { 2 };
        let preview_lines: Vec<String> =
            wrap_visual_lines(&live.thinking_text, w.saturating_sub(4).max(12))
                .into_iter()
                .filter(|l| !l.trim().is_empty())
                .rev()
                .take(thinking_tail_cap)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();

        sections.push(
            element! {
                View(width: w as u32) {
                    Text(content: header, color: pulse_color, italic: true, wrap: TextWrap::NoWrap)
                }
            }
            .into_any(),
        );
        for line in preview_lines {
            sections.push(
                element! {
                    View(padding_left: 2, width: w as u32) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_DIM),
                                MixedTextContent::new(line).color(COLOR_MUTED).italic(),
                            ],
                        )
                    }
                }
                .into_any(),
            );
        }
    }

    if !live.streaming_markdown.is_empty() {
        // Keep transient live streaming tail compact (full Markdown is rendered
        // cleanly to native scrollback via `stdout.println` on `CommitBlock`).
        let wrapped = wrap_visual_lines(&live.streaming_markdown, w.saturating_sub(1).max(12));
        let start = wrapped.len().saturating_sub(6);
        for line in &wrapped[start..] {
            let content = if line.is_empty() { " ".to_owned() } else { line.clone() };
            sections.push(
                element! {
                    View(width: w as u32) {
                        Text(content: content, color: COLOR_TEXT, wrap: TextWrap::NoWrap)
                    }
                }
                .into_any(),
            );
        }
    }

    let max_active_tools = 3usize;
    for tool in live.active_tools.iter().take(max_active_tools) {
        let label = format_tool_call_label(&tool.tool_name, &tool.concise_title);
        let clipped = wrap_visual_lines(&label, w.saturating_sub(3).max(12))
            .into_iter()
            .next()
            .unwrap_or_default();
        sections.push(
            element! {
                View(width: w as u32) {
                    MixedText(
                        wrap: TextWrap::NoWrap,
                        contents: vec![
                            MixedTextContent::new(format!("{spinner} ")).color(ACCENT_PRIMARY),
                            MixedTextContent::new(clipped).color(COLOR_TEXT).weight(Weight::Bold),
                        ],
                    )
                }
            }
            .into_any(),
        );
    }
    if live.active_tools.len() > max_active_tools {
        let more = live.active_tools.len() - max_active_tools;
        sections.push(
            element! {
                View(width: w as u32) {
                    Text(
                        content: format!("  … +{more} active tool(s)"),
                        color: COLOR_DIM,
                        italic: true,
                        wrap: TextWrap::NoWrap,
                    )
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
                View(width: w as u32) {
                    MixedText(
                        wrap: TextWrap::NoWrap,
                        contents: vec![
                            MixedTextContent::new(format!("{spinner} ")).color(ACCENT_PRIMARY),
                            MixedTextContent::new(label).color(COLOR_MUTED).italic(),
                        ],
                    )
                }
            }
            .into_any(),
        );
    }

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            #(sections)
        }
    }
    .into_any()
}
