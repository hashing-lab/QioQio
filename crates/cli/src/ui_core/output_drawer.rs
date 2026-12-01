//! Pure, rendering-free state machine for the `Ctrl+O` inline inspection drawer.
//!
//! Caches recent full-content `ToolCall` and `Thinking` outputs (without the
//! 8-line scrollback truncation) so frontends can render an inline scrollable
//! drawer directly above the composer while preserving native terminal copy.

use std::collections::VecDeque;

use unicode_width::UnicodeWidthChar;

use crate::interactive::log_sink::strip_ansi_csi;

/// Maximum number of recent full-content entries retained in memory.
pub const MAX_DRAWER_ENTRIES: usize = 16;

/// Strips ANSI escapes / unsafe control characters and wraps text into exact
/// visual rows bounded by `max_cols` display cells so inline renderers can
/// render every row with `NoWrap` and never overflow terminal height.
pub fn wrap_visual_lines(text: &str, max_cols: usize) -> Vec<String> {
    let cap = max_cols.max(8);
    let stripped = strip_ansi_csi(text);
    let mut cleaned = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        match ch {
            '\n' => cleaned.push('\n'),
            '\t' => cleaned.push_str("    "),
            '\r' => {}
            c if c.is_control()
                || matches!(
                    c,
                    '\u{2028}'
                        | '\u{2029}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                ) => {}
            c => cleaned.push(c),
        }
    }

    if cleaned.is_empty() {
        return vec![String::new()];
    }

    let mut rows = Vec::new();
    for raw_line in cleaned.split('\n') {
        if raw_line.is_empty() {
            rows.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut col_width = 0usize;
        for ch in raw_line.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if col_width + cw > cap && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                col_width = 0;
            }
            current.push(ch);
            col_width += cw;
        }
        rows.push(current);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpandableOutputKind {
    ToolCall,
    Thinking,
}

/// One full-text output entry inspectable via `Ctrl+O`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpandableOutputEntry {
    pub id: String,
    pub kind: ExpandableOutputKind,
    pub title: String,
    pub full_content: String,
    pub elapsed_ms: Option<u64>,
    pub is_error: bool,
    pub total_lines: usize,
}

impl ExpandableOutputEntry {
    pub fn new(
        id: impl Into<String>,
        kind: ExpandableOutputKind,
        title: impl Into<String>,
        full_content: impl Into<String>,
        elapsed_ms: Option<u64>,
        is_error: bool,
    ) -> Self {
        let content = full_content.into();
        let total_lines = content.lines().count().max(1);
        Self {
            id: id.into(),
            kind,
            title: title.into(),
            full_content: content,
            elapsed_ms,
            is_error,
            total_lines,
        }
    }
}

/// Pure ring-buffer + scroll/selection state machine for the `Ctrl+O` drawer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputDrawerState {
    entries: VecDeque<ExpandableOutputEntry>,
    open: bool,
    selected_idx: usize,
    scroll_line: usize,
}

impl OutputDrawerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, entry: ExpandableOutputEntry) {
        if self.entries.len() >= MAX_DRAWER_ENTRIES {
            self.entries.pop_front();
            self.selected_idx = self.selected_idx.saturating_sub(1);
        }
        self.entries.push_back(entry);
        if !self.open {
            self.selected_idx = self.entries.len().saturating_sub(1);
            self.scroll_line = 0;
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn selected_index(&self) -> usize {
        self.selected_idx
    }

    pub fn scroll_line(&self) -> usize {
        self.scroll_line
    }

    pub fn active_entry(&self) -> Option<&ExpandableOutputEntry> {
        self.entries.get(self.selected_idx)
    }

    /// Toggles the drawer open/closed. Opening focuses the most recent entry at
    /// line 0; returns the resulting open state.
    pub fn toggle(&mut self) -> bool {
        if self.open {
            self.open = false;
            return false;
        }
        if self.entries.is_empty() {
            return false;
        }
        self.open = true;
        self.selected_idx = self.entries.len().saturating_sub(1);
        self.scroll_line = 0;
        true
    }

    pub fn close(&mut self) -> bool {
        let was_open = self.open;
        self.open = false;
        was_open
    }

    /// `[` — switch to the previous (older) cached output entry.
    pub fn prev_entry(&mut self) -> bool {
        if self.entries.is_empty() || self.selected_idx == 0 {
            return false;
        }
        self.selected_idx -= 1;
        self.scroll_line = 0;
        true
    }

    /// `]` — switch to the next (newer) cached output entry.
    pub fn next_entry(&mut self) -> bool {
        if self.selected_idx + 1 >= self.entries.len() {
            return false;
        }
        self.selected_idx += 1;
        self.scroll_line = 0;
        true
    }

    /// `PgUp` — scroll up by one page.
    pub fn page_up(&mut self, page_lines: usize) {
        let step = page_lines.max(1);
        self.scroll_line = self.scroll_line.saturating_sub(step);
    }

    /// `PgDn` — scroll down by one page, clamped to the last page of the active entry.
    pub fn page_down(&mut self, page_lines: usize) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let step = page_lines.max(1);
        let max_scroll = entry.total_lines.saturating_sub(step);
        self.scroll_line = self.scroll_line.saturating_add(step).min(max_scroll);
    }

    /// Number of wrapped visual rows for the active entry at `max_cols`.
    pub fn active_visual_line_count(&self, max_cols: usize) -> usize {
        self.active_entry()
            .map(|entry| wrap_visual_lines(&entry.full_content, max_cols).len().max(1))
            .unwrap_or(0)
    }

    /// Scrolls up by `lines` visual rows, clamping stale scroll offsets first so
    /// the very first scroll-up press after a resize always moves immediately.
    pub fn scroll_up_wrapped(&mut self, lines: usize, page_lines: usize, max_cols: usize) {
        let total = self.active_visual_line_count(max_cols);
        let max_scroll = total.saturating_sub(page_lines.max(1));
        self.scroll_line = self
            .scroll_line
            .min(max_scroll)
            .saturating_sub(lines.max(1));
    }

    /// Scrolls down by `lines` visual rows, clamped to the last visible page at `max_cols`.
    pub fn scroll_down_wrapped(&mut self, lines: usize, page_lines: usize, max_cols: usize) {
        let total = self.active_visual_line_count(max_cols);
        let max_scroll = total.saturating_sub(page_lines.max(1));
        self.scroll_line = self
            .scroll_line
            .min(max_scroll)
            .saturating_add(lines.max(1))
            .min(max_scroll);
    }

    /// Scrolls up by one page of visual rows at `max_cols`.
    pub fn page_up_wrapped(&mut self, page_lines: usize, max_cols: usize) {
        self.scroll_up_wrapped(page_lines.max(1), page_lines, max_cols);
    }

    /// Scrolls down by one page of visual rows at `max_cols`.
    pub fn page_down_wrapped(&mut self, page_lines: usize, max_cols: usize) {
        self.scroll_down_wrapped(page_lines.max(1), page_lines, max_cols);
    }

    /// Jumps to the first visual row of the active entry.
    pub fn scroll_top(&mut self) {
        self.scroll_line = 0;
    }

    /// Jumps to the last page of visual rows of the active entry at `max_cols`.
    pub fn scroll_bottom_wrapped(&mut self, page_lines: usize, max_cols: usize) {
        let total = self.active_visual_line_count(max_cols);
        self.scroll_line = total.saturating_sub(page_lines.max(1));
    }

    /// Returns `(visible_lines, first_line_1based, last_line_1based, total_lines)`
    /// for the active entry within a `max_lines` viewport.
    pub fn visible_window(&self, max_lines: usize) -> (Vec<&str>, usize, usize, usize) {
        let Some(entry) = self.active_entry() else {
            return (Vec::new(), 0, 0, 0);
        };
        let all_lines: Vec<&str> = if entry.full_content.is_empty() {
            vec![""]
        } else {
            entry.full_content.lines().collect()
        };
        let total = all_lines.len().max(1);
        let cap = max_lines.max(1);
        let max_scroll = total.saturating_sub(cap);
        let start = self.scroll_line.min(max_scroll);
        let end = (start + cap).min(total);
        let slice = all_lines[start..end].to_vec();
        (slice, start + 1, end, total)
    }

    /// Returns `(visible_visual_lines, first_row_1based, last_row_1based, total_visual_rows)`
    /// pre-wrapped to `max_cols` display columns so each returned string fits on
    /// strictly one terminal row.
    pub fn visible_window_wrapped(
        &self,
        max_lines: usize,
        max_cols: usize,
    ) -> (Vec<String>, usize, usize, usize) {
        let Some(entry) = self.active_entry() else {
            return (Vec::new(), 0, 0, 0);
        };
        let wrapped = wrap_visual_lines(&entry.full_content, max_cols);
        let total = wrapped.len().max(1);
        let cap = max_lines.max(1);
        let max_scroll = total.saturating_sub(cap);
        let start = self.scroll_line.min(max_scroll);
        let end = (start + cap).min(total);
        (wrapped[start..end].to_vec(), start + 1, end, total)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.open = false;
        self.selected_idx = 0;
        self.scroll_line = 0;
    }
}
