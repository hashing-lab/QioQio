use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::interactive::controller::{TranscriptEntry, TranscriptKind};
use crate::interactive::log_sink::strip_ansi_csi;

/// Cached visual representation of a single `TranscriptEntry` at a specific terminal width.
#[derive(Clone, Debug)]
pub struct TranscriptItem {
    pub entry: TranscriptEntry,
    pub collapsed: bool,
    pub collapsible: bool,
    pub(crate) cached_width: u16,
    pub(crate) wrapped_lines: Vec<Line<'static>>,
}

impl TranscriptItem {
    pub fn from_entry(entry: TranscriptEntry) -> Self {
        let collapsible = is_entry_collapsible(&entry);
        Self {
            entry,
            collapsed: collapsible,
            collapsible,
            cached_width: 0,
            wrapped_lines: Vec::new(),
        }
    }

    pub fn cached_width(&self) -> u16 {
        self.cached_width
    }

    pub fn wrapped_lines(&self) -> &[Line<'static>] {
        &self.wrapped_lines
    }

    pub(crate) fn set_wrapped(&mut self, width: u16, lines: Vec<Line<'static>>) {
        self.cached_width = width;
        self.wrapped_lines = lines;
    }
}

/// Visible viewport slice derived in `O(log N)` from `cumulative_rows`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleSlice {
    pub first_item: usize,
    pub skip_lines: usize,
    pub first_row: usize,
    pub end_row: usize,
}

pub(crate) fn is_entry_collapsible(entry: &TranscriptEntry) -> bool {
    match &entry.kind {
        TranscriptKind::ToolResult { .. } => !entry.content.trim().is_empty(),
        TranscriptKind::ToolCall { .. } => {
            entry.content.lines().count() > 4 || entry.content.len() > 240
        }
        TranscriptKind::Compaction { .. } => {
            entry.content.lines().count() > 6 || entry.content.len() > 400
        }
        _ => false,
    }
}

fn entry_badge(entry: &TranscriptEntry) -> (String, Style, Style) {
    let dim = Style::default().fg(Color::DarkGray);
    let body = Style::default();
    match &entry.kind {
        TranscriptKind::User => (
            "[You] ".to_owned(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            body,
        ),
        TranscriptKind::Assistant { model, .. } => {
            let label = if model.trim().is_empty() {
                "[Assistant] ".to_owned()
            } else {
                format!("[Assistant ({model})] ")
            };
            (
                label,
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
                body,
            )
        }
        TranscriptKind::Steering { source } => (
            format!("[Steering:{source}] "),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(Color::Yellow),
        ),
        TranscriptKind::ToolCall { tool_name, .. } => (
            format!("[Tool -> {tool_name}] "),
            Style::default()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD),
            dim,
        ),
        TranscriptKind::ToolResult {
            tool_name,
            is_error,
            duration_ms,
            ..
        } => {
            let status = if *is_error { "ERR" } else { "ok" };
            let color = if *is_error { Color::Red } else { Color::Green };
            (
                format!("[Tool <- {tool_name} {status} {duration_ms}ms] "),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
                if *is_error {
                    Style::default().fg(Color::Red)
                } else {
                    dim
                },
            )
        }
        TranscriptKind::Verification { verifier, passed } => {
            let tag = if *passed { "PASS" } else { "FAIL" };
            let color = if *passed {
                Color::Magenta
            } else {
                Color::Red
            };
            (
                format!("[Verify {verifier}:{tag}] "),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
                body,
            )
        }
        TranscriptKind::HookDecision {
            plugin_id,
            decision,
            ..
        } => (format!("[Hook {plugin_id}:{decision}] "), dim, dim),
        TranscriptKind::Blackboard { op, key } => (
            format!("[BB {op} {key}] "),
            Style::default().fg(Color::Cyan),
            dim,
        ),
        TranscriptKind::Compaction { .. } => (
            "[Compaction] ".to_owned(),
            Style::default().fg(Color::Yellow),
            dim,
        ),
        TranscriptKind::ExternalOutput {
            executor_id,
            stream,
        } => (
            format!("[{executor_id}:{stream}] "),
            Style::default().fg(Color::Blue),
            body,
        ),
        TranscriptKind::System => (
            "[System] ".to_owned(),
            Style::default().fg(Color::Gray),
            Style::default().fg(Color::Gray),
        ),
        TranscriptKind::Error => (
            "[Error] ".to_owned(),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            Style::default().fg(Color::Red),
        ),
    }
}

/// Pre-wraps a single `TranscriptItem` into styled `Line`s using `unicode-width`.
pub fn wrap_transcript_item(item: &mut TranscriptItem, width: u16) {
    let max_w = usize::from(width.max(1));
    let (badge, badge_style, body_style) = entry_badge(&item.entry);
    let cleaned = strip_ansi_csi(&item.entry.content).replace('\t', "    ");

    let display_body = if item.collapsible && item.collapsed {
        let total_lines = cleaned.lines().count().max(1);
        let preview = cleaned
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("(empty)");
        let clipped = clip_to_display_width(preview, max_w.saturating_sub(12).max(16));
        format!("{clipped} [Ctrl+O to expand ({total_lines} lines)]")
    } else {
        cleaned
    };

    let mut out = Vec::new();
    let mut is_first_logical = true;
    for raw_line in display_body.split('\n') {
        let line_text = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut col = 0usize;

        if is_first_logical {
            is_first_logical = false;
            spans.push(Span::styled(badge.clone(), badge_style));
            col = UnicodeWidthStr::width(badge.as_str());
        } else {
            let indent = if max_w > 2 { "  " } else { "" };
            if !indent.is_empty() {
                spans.push(Span::raw(indent.to_owned()));
                col = 2;
            }
        }

        let mut chunk = String::new();
        for ch in line_text.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if col > 0 && col + cw > max_w {
                if !chunk.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut chunk), body_style));
                }
                out.push(Line::from(std::mem::take(&mut spans)));
                let indent = if max_w > 2 { "  " } else { "" };
                if !indent.is_empty() {
                    spans.push(Span::raw(indent.to_owned()));
                    col = 2;
                } else {
                    col = 0;
                }
            }
            chunk.push(ch);
            col = col.saturating_add(cw);
        }

        if !chunk.is_empty() || spans.is_empty() {
            spans.push(Span::styled(chunk, body_style));
        }
        out.push(Line::from(spans));
    }

    if out.is_empty() {
        out.push(Line::from(Span::styled(badge, badge_style)));
    }
    item.set_wrapped(width.max(1), out);
}

pub(crate) fn clip_to_display_width(text: &str, max_cols: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > max_cols {
            out.push_str("...");
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}

pub(crate) fn text_insert_char(buf: &mut String, cursor_byte: &mut usize, ch: char) {
    let pos = (*cursor_byte).min(buf.len());
    buf.insert(pos, ch);
    *cursor_byte = pos + ch.len_utf8();
}

pub(crate) fn text_backspace(buf: &mut String, cursor_byte: &mut usize) {
    if *cursor_byte > 0 && *cursor_byte <= buf.len() {
        let prev = prev_char_boundary(buf, *cursor_byte);
        buf.drain(prev..*cursor_byte);
        *cursor_byte = prev;
    }
}

pub(crate) fn prev_char_boundary(s: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    let mut i = idx.min(s.len()).saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(crate) fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx.saturating_add(1);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}
