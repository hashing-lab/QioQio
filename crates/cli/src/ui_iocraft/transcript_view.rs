//! Virtualized, zero-rehighlight scrollable transcript pane for the fullscreen
//! split-pane `iocraft` frontend, with live mouse drag text selection, word
//! double-click selection, and automatic clipboard copy (OSC 52 + OS fallback).
//!
//! Committed [`SemanticBlock`]s are rendered offscreen once at the active
//! terminal width into cached `Arc<Canvas>` slices and blitted row-by-row into
//! the upper pane. Scrolling (mouse wheel or keyboard) and drag-selecting text
//! operate on the upper transcript pane while the bottom Composer + `claude-hud`
//! remain permanently docked at the bottom of the terminal.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iocraft::prelude::*;
use unicode_width::UnicodeWidthStr;

use crate::ui_core::SemanticBlock;

/// Maximum committed blocks retained in memory for interactive scrollback.
pub const MAX_TRANSCRIPT_BLOCKS: usize = 400;

/// Selection highlight background tint (crisp, high-contrast over dark themes).
pub(super) const SELECTION_BG: Color = Color::Rgb { r: 58, g: 92, b: 146 };
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);

/// Absolute coordinate `(line, col)` inside the rendered transcript canvas stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TranscriptPos {
    pub line: usize,
    pub col: usize,
}

/// Active mouse drag or word selection inside [`TranscriptBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptSelection {
    pub anchor: TranscriptPos,
    pub focus: TranscriptPos,
    pub dragging: bool,
    /// True when selection was explicitly created by double-clicking a word
    /// (so a single-cell word is still treated as non-empty on release).
    pub word_selected: bool,
}

impl TranscriptSelection {
    pub fn ordered(&self) -> (TranscriptPos, TranscriptPos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn is_non_empty(&self) -> bool {
        self.word_selected || self.anchor != self.focus
    }

    pub fn contains(&self, line: usize, col: usize) -> bool {
        if !self.is_non_empty() {
            return false;
        }
        let (start, end) = self.ordered();
        if line < start.line || line > end.line {
            return false;
        }
        if start.line == end.line {
            col >= start.col && col <= end.col
        } else if line == start.line {
            col >= start.col
        } else if line == end.line {
            col <= end.col
        } else {
            true
        }
    }
}

/// Outcome returned when routing a mouse event against [`TranscriptBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptMouseOutcome {
    Ignored,
    Redraw,
    Copied(usize),
}

/// Cached scrollback buffer storing committed semantic blocks, their
/// pre-rendered offscreen `Canvas`es at `cached_width`, scroll offset, and
/// active mouse text selection.
#[derive(Clone, Default)]
pub struct TranscriptBuffer {
    blocks: Vec<SemanticBlock>,
    canvases: Vec<Arc<Canvas>>,
    full_outputs: HashMap<String, String>,
    expanded: bool,
    cached_width: usize,
    /// Visual lines scrolled UP from the bottom (`0` = pinned to bottom / auto-scroll).
    scroll_from_bottom: usize,
    selection: Option<TranscriptSelection>,
    last_click: Option<(Instant, TranscriptPos)>,
}

impl TranscriptBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Content column width available to committed blocks (reserves 1 col for scrollbar).
    pub fn content_width(total_width: usize) -> usize {
        total_width.saturating_sub(1).max(20)
    }

    pub fn is_empty(&self) -> bool {
        self.canvases.is_empty()
    }

    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn total_lines(&self) -> usize {
        self.canvases.iter().map(|c| c.height()).sum()
    }

    pub fn scroll_from_bottom(&self) -> usize {
        self.scroll_from_bottom
    }

    pub fn is_scrolled_up(&self) -> bool {
        self.scroll_from_bottom > 0
    }

    pub fn selection(&self) -> Option<TranscriptSelection> {
        self.selection
    }

    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| s.is_non_empty())
    }

    pub fn clear_selection(&mut self) -> bool {
        self.selection.take().is_some()
    }

    pub fn canvases_snapshot(&self) -> Vec<Arc<Canvas>> {
        self.canvases.clone()
    }

    /// True while `Ctrl+O` Detailed Transcript Mode is active.
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// Number of committed `ThinkingBlock` + `ToolCallBlock` entries in history.
    pub fn expandable_block_count(&self) -> usize {
        self.blocks.iter().filter(|b| is_expandable_block(b)).count()
    }

    fn full_output_ref(&self, block: &SemanticBlock) -> Option<&str> {
        match block {
            SemanticBlock::ToolCallBlock { call_id, .. } => {
                self.full_outputs.get(call_id).map(String::as_str)
            }
            _ => None,
        }
    }

    /// Returns the cached untruncated output string for a `ToolCallBlock`, if recorded.
    pub fn full_tool_output_for(&self, block: &SemanticBlock) -> Option<String> {
        self.full_output_ref(block).map(str::to_owned)
    }

    /// Caches the full untruncated payload for a tool call so `Ctrl+O` Detailed
    /// Transcript Mode renders complete output in-place.
    pub fn record_full_tool_output(&mut self, call_id: impl Into<String>, content: String) {
        let id = call_id.into();
        self.full_outputs.insert(id.clone(), content);
        if self.expanded && self.cached_width > 0 {
            let cw = self.cached_width;
            for (idx, block) in self.blocks.iter().enumerate() {
                if let SemanticBlock::ToolCallBlock { call_id: bid, .. } = block
                    && *bid == id
                {
                    let full = self.full_outputs.get(&id).map(String::as_str);
                    self.canvases[idx] =
                        Arc::new(render_block_to_canvas_with_options(block, cw, true, full));
                }
            }
        }
    }

    /// Switches between compact and `Ctrl+O` Detailed Transcript Mode, re-rendering
    /// only expandable blocks in-place while preserving bottom auto-scroll.
    pub fn set_expanded(&mut self, expanded: bool, total_width: usize) -> bool {
        if self.expanded == expanded {
            return false;
        }
        self.expanded = expanded;
        self.selection = None;
        let cw = Self::content_width(total_width);
        let width_changed = self.cached_width != 0 && self.cached_width != cw;
        self.cached_width = cw;
        for (idx, block) in self.blocks.iter().enumerate() {
            if width_changed || is_expandable_block(block) {
                let full = self.full_output_ref(block);
                self.canvases[idx] = Arc::new(render_block_to_canvas_with_options(
                    block,
                    cw,
                    self.expanded,
                    full,
                ));
            }
        }
        let max_scroll = self.total_lines();
        self.scroll_from_bottom = self.scroll_from_bottom.min(max_scroll);
        true
    }

    /// Toggles `Ctrl+O` Detailed Transcript Mode and returns the new active state.
    pub fn toggle_expanded(&mut self, total_width: usize) -> bool {
        let next = !self.expanded;
        self.set_expanded(next, total_width);
        self.expanded
    }

    /// Jumps scroll position to the previous (`older == true`) or next (`older == false`)
    /// `ThinkingBlock` / `ToolCallBlock` in chronological transcript history.
    pub fn jump_expandable(&mut self, older: bool, viewport_rows: usize) -> bool {
        let vh = viewport_rows.max(1);
        let total = self.total_lines();
        let max_scroll = total.saturating_sub(vh);
        if max_scroll == 0 {
            return false;
        }
        let cur_top = total
            .saturating_sub(vh)
            .saturating_sub(self.scroll_from_bottom.min(max_scroll));
        let mut cursor = 0usize;
        let mut starts = Vec::new();
        for (block, canvas) in self.blocks.iter().zip(self.canvases.iter()) {
            if is_expandable_block(block) {
                starts.push(cursor);
            }
            cursor += canvas.height();
        }
        let target = if older {
            starts.into_iter().rfind(|&y| y < cur_top)
        } else {
            starts.into_iter().find(|&y| y > cur_top)
        };
        let Some(target_y) = target else {
            return false;
        };
        self.scroll_from_bottom = total
            .saturating_sub(vh)
            .saturating_sub(target_y)
            .min(max_scroll);
        true
    }

    /// Appends a committed block together with its offscreen-rendered `Canvas`.
    pub fn push_rendered(&mut self, block: SemanticBlock, canvas: Arc<Canvas>, width: usize) {
        let cw = Self::content_width(width);
        if self.cached_width != 0 && self.cached_width != cw {
            self.rewrap_for_width(cw);
        } else {
            self.cached_width = cw;
        }
        let added_h = canvas.height();
        if self.blocks.len() >= MAX_TRANSCRIPT_BLOCKS {
            let dropped_h = self.canvases.first().map_or(0, |c| c.height());
            if let SemanticBlock::ToolCallBlock { call_id, .. } = self.blocks.remove(0) {
                self.full_outputs.remove(&call_id);
            }
            self.canvases.remove(0);
            if let Some(sel) = &mut self.selection {
                if sel.anchor.line < dropped_h || sel.focus.line < dropped_h {
                    self.selection = None;
                } else {
                    sel.anchor.line -= dropped_h;
                    sel.focus.line -= dropped_h;
                }
            }
        }
        self.blocks.push(block);
        self.canvases.push(canvas);
        if self.scroll_from_bottom > 0 {
            self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(added_h);
        }
    }

    /// Re-renders cached blocks if the terminal width has changed.
    pub fn ensure_width(&mut self, total_width: usize) {
        let cw = Self::content_width(total_width);
        if self.cached_width != cw && !self.blocks.is_empty() {
            self.selection = None;
            self.rewrap_for_width(cw);
        } else {
            self.cached_width = cw;
        }
    }

    /// Forces a full re-render of all committed blocks at `total_width` (e.g. after `/theme`).
    pub fn rerender_all(&mut self, total_width: usize) {
        let cw = Self::content_width(total_width);
        self.selection = None;
        self.rewrap_for_width(cw);
    }

    fn rewrap_for_width(&mut self, content_w: usize) {
        self.cached_width = content_w;
        self.canvases = self
            .blocks
            .iter()
            .map(|b| {
                let full = self.full_output_ref(b);
                Arc::new(render_block_to_canvas_with_options(
                    b,
                    content_w,
                    self.expanded,
                    full,
                ))
            })
            .collect();
    }

    /// Scrolls UP toward older messages by `lines`, clamped to the top of history.
    pub fn scroll_up(&mut self, lines: usize, viewport_rows: usize) {
        let max_up = self.total_lines().saturating_sub(viewport_rows.max(1));
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(lines.max(1))
            .min(max_up);
    }

    /// Scrolls DOWN toward the latest messages by `lines` (`0` re-engages auto-scroll).
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines.max(1));
    }

    /// Jumps to the very top of history.
    pub fn scroll_to_top(&mut self, viewport_rows: usize) {
        self.scroll_from_bottom = self.total_lines().saturating_sub(viewport_rows.max(1));
    }

    /// Jumps back to the bottom and re-engages bottom auto-scroll.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.canvases.clear();
        self.full_outputs.clear();
        self.expanded = false;
        self.scroll_from_bottom = 0;
        self.selection = None;
        self.last_click = None;
    }

    /// Maps a screen `(col, row)` inside the upper transcript viewport into
    /// an absolute [`TranscriptPos`].
    pub fn screen_to_pos(
        &self,
        col: usize,
        row: usize,
        viewport_rows: usize,
        total_width: usize,
    ) -> Option<TranscriptPos> {
        let total_lines = self.total_lines();
        if total_lines == 0 || viewport_rows == 0 || row >= viewport_rows {
            return None;
        }
        let max_scroll = total_lines.saturating_sub(viewport_rows);
        let from_bottom = self.scroll_from_bottom.min(max_scroll);
        let start_line = total_lines
            .saturating_sub(viewport_rows)
            .saturating_sub(from_bottom);
        let abs_line = (start_line + row).min(total_lines - 1);
        let max_col = Self::content_width(total_width).saturating_sub(1);
        Some(TranscriptPos {
            line: abs_line,
            col: col.min(max_col),
        })
    }

    /// Resolves `(canvas, src_y)` for an absolute visual line index.
    fn line_canvas(&self, abs_line: usize) -> Option<(&Canvas, usize)> {
        let mut offset = 0usize;
        for c in &self.canvases {
            let h = c.height();
            if abs_line < offset + h {
                return Some((c.as_ref(), abs_line - offset));
            }
            offset += h;
        }
        None
    }

    /// Expands a single position into the surrounding word boundaries on its row.
    pub fn word_bounds_at(&self, pos: TranscriptPos) -> (TranscriptPos, TranscriptPos) {
        let Some((canvas, y)) = self.line_canvas(pos.line) else {
            return (pos, pos);
        };
        let w = canvas.width();
        if w == 0 {
            return (pos, pos);
        }
        let is_word_cell = |x: usize| -> bool {
            canvas
                .cell(x, y)
                .and_then(|c| c.text())
                .is_some_and(|t| !t.trim().is_empty() && !is_word_delim(t))
        };
        let mut x = pos.col.min(w - 1);
        // Handle clicking on the right half (continuation cell) of a wide CJK char.
        if x > 0 && canvas.cell(x, y).and_then(|c| c.text()).is_none() && is_word_cell(x - 1) {
            x -= 1;
        }
        if !is_word_cell(x) {
            return (pos, pos);
        }
        let mut left = x;
        while left > 0 {
            if is_word_cell(left - 1) {
                left -= 1;
            } else if left >= 2
                && canvas.cell(left - 1, y).and_then(|c| c.text()).is_none()
                && canvas
                    .cell(left - 2, y)
                    .and_then(|c| c.text())
                    .is_some_and(|t| UnicodeWidthStr::width(t) >= 2)
                && is_word_cell(left - 2)
            {
                left -= 2;
            } else {
                break;
            }
        }
        let mut right = x;
        while right + 1 < w {
            let cur_w = canvas
                .cell(right, y)
                .and_then(|c| c.text())
                .map_or(1, UnicodeWidthStr::width)
                .max(1);
            let next = right + cur_w;
            if next < w && is_word_cell(next) {
                right = next;
            } else {
                // Include trailing continuation cell of final wide char for clean highlight.
                right = (right + cur_w - 1).min(w - 1);
                break;
            }
        }
        (
            TranscriptPos {
                line: pos.line,
                col: left,
            },
            TranscriptPos {
                line: pos.line,
                col: right,
            },
        )
    }

    /// Extracts clean UTF-8 text covered by the current selection (stripping
    /// right-hand trailing padding and preserving CJK characters without extra
    /// spaces).
    pub fn extract_selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        if !sel.is_non_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        let mut out_lines: Vec<String> = Vec::with_capacity(end.line - start.line + 1);

        for abs_line in start.line..=end.line {
            let Some((canvas, y)) = self.line_canvas(abs_line) else {
                out_lines.push(String::new());
                continue;
            };
            let w = canvas.width();
            if w == 0 {
                out_lines.push(String::new());
                continue;
            }
            let c0 = if abs_line == start.line {
                start.col.min(w - 1)
            } else {
                0
            };
            let c1 = if abs_line == end.line {
                end.col.min(w - 1)
            } else {
                w - 1
            };
            let mut row_str = String::new();
            let mut x = c0;
            while x <= c1 {
                if let Some(txt) = canvas.cell(x, y).and_then(|c| c.text()) {
                    row_str.push_str(txt);
                    x += UnicodeWidthStr::width(txt).max(1);
                } else {
                    row_str.push(' ');
                    x += 1;
                }
            }
            out_lines.push(row_str.trim_end().to_owned());
        }

        let joined = out_lines.join("\n");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    /// Handles mouse press / drag / release / scroll against the transcript pane.
    pub fn handle_mouse(
        &mut self,
        mouse: FullscreenMouseEvent,
        viewport_rows: usize,
        total_width: usize,
        copy_fn: impl FnOnce(&str),
    ) -> TranscriptMouseOutcome {
        let col = usize::from(mouse.column);
        let row = usize::from(mouse.row);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_up(3, viewport_rows);
                TranscriptMouseOutcome::Redraw
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down(3);
                TranscriptMouseOutcome::Redraw
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(pos) = self.screen_to_pos(col, row, viewport_rows, total_width) else {
                    return if self.clear_selection() {
                        TranscriptMouseOutcome::Redraw
                    } else {
                        TranscriptMouseOutcome::Ignored
                    };
                };
                let now = Instant::now();
                let is_double = self.last_click.is_some_and(|(prev_t, prev_p)| {
                    now.duration_since(prev_t) <= DOUBLE_CLICK_WINDOW
                        && prev_p.line == pos.line
                        && prev_p.col.abs_diff(pos.col) <= 1
                });
                self.last_click = Some((now, pos));
                if is_double {
                    let (left, right) = self.word_bounds_at(pos);
                    self.selection = Some(TranscriptSelection {
                        anchor: left,
                        focus: right,
                        dragging: false,
                        word_selected: true,
                    });
                } else {
                    self.selection = Some(TranscriptSelection {
                        anchor: pos,
                        focus: pos,
                        dragging: true,
                        word_selected: false,
                    });
                }
                TranscriptMouseOutcome::Redraw
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if !self.selection.is_some_and(|s| s.dragging) {
                    return TranscriptMouseOutcome::Ignored;
                }
                // Auto-scroll gently when dragging to the top or bottom edge of the pane.
                if row == 0 && viewport_rows > 1 {
                    self.scroll_up(1, viewport_rows);
                } else if row + 1 >= viewport_rows && self.is_scrolled_up() {
                    self.scroll_down(1);
                }
                let clamped_row = row.min(viewport_rows.saturating_sub(1));
                if let Some(pos) =
                    self.screen_to_pos(col, clamped_row, viewport_rows, total_width)
                    && let Some(sel) = &mut self.selection
                {
                    sel.focus = pos;
                }
                TranscriptMouseOutcome::Redraw
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(mut sel) = self.selection else {
                    return TranscriptMouseOutcome::Ignored;
                };
                sel.dragging = false;
                if sel.anchor != sel.focus {
                    // A completed drag must never pair with a subsequent click as a double-click.
                    self.last_click = None;
                }
                if !sel.is_non_empty() {
                    self.selection = None;
                    return TranscriptMouseOutcome::Redraw;
                }
                self.selection = Some(sel);
                if let Some(text) = self.extract_selected_text() {
                    let chars = text.chars().count();
                    copy_fn(&text);
                    return TranscriptMouseOutcome::Copied(chars);
                }
                TranscriptMouseOutcome::Redraw
            }
            _ => TranscriptMouseOutcome::Ignored,
        }
    }
}

fn is_word_delim(ch: &str) -> bool {
    ch.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '"' | '\'' | '`' | '|'
                    | '▎' | '│' | '┃' | '─'
            )
    })
}


pub use crate::ui_iocraft::transcript_pane::{
    TranscriptPane, TranscriptPaneProps, copy_to_system_clipboard, handle_transcript_scroll_key,
    is_expandable_block, render_block_to_canvas, render_block_to_canvas_with_options,
};
