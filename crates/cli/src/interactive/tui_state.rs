use std::time::Instant;

use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::oneshot;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::interactive::controller::{
    ControllerEvent, RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use crate::interactive::slash::{SLASH_COMMANDS, SlashCommandSpec};
use crate::interactive::strip_ansi_csi;

/// Active modal overlay waiting for a synchronous operator decision via `ChannelHitlApprover`.
#[derive(Debug)]
pub enum PendingHitlModal {
    Approve {
        request: ApprovalRequest,
        reply: Option<oneshot::Sender<ApprovalResponse>>,
    },
    AskUser {
        request: AskUserRequest,
        reply: Option<oneshot::Sender<AskUserResponse>>,
        answer: String,
        cursor_byte: usize,
        selected_option: Option<usize>,
    },
}

impl PendingHitlModal {
    pub fn approve(
        request: ApprovalRequest,
        reply: oneshot::Sender<ApprovalResponse>,
    ) -> Self {
        Self::Approve {
            request,
            reply: Some(reply),
        }
    }

    pub fn ask_user(
        request: AskUserRequest,
        reply: oneshot::Sender<AskUserResponse>,
    ) -> Self {
        let selected_option = if request.options.is_empty() {
            None
        } else {
            Some(0)
        };
        Self::AskUser {
            request,
            reply: Some(reply),
            answer: String::new(),
            cursor_byte: 0,
            selected_option,
        }
    }

    pub fn send_approval(&mut self, approved: bool, note: Option<String>) {
        if let Self::Approve { reply, .. } = self
            && let Some(tx) = reply.take()
        {
            let _ = tx.send(ApprovalResponse { approved, note });
        }
    }

    pub fn cancel_fail_closed(&mut self) {
        match self {
            Self::Approve { reply, .. } => {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(ApprovalResponse {
                        approved: false,
                        note: Some("cancelled by user".to_owned()),
                    });
                }
            }
            Self::AskUser { reply, .. } => {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(AskUserResponse {
                        answered: false,
                        answer: "cancelled by user".to_owned(),
                    });
                }
            }
        }
    }

    pub fn submit_ask_user(&mut self) -> Result<(), String> {
        let Self::AskUser {
            request,
            reply,
            answer,
            selected_option,
            ..
        } = self
        else {
            return Ok(());
        };
        let trimmed = answer.trim();
        let chosen = if !trimmed.is_empty() {
            answer.trim_end_matches(['\r', '\n']).to_owned()
        } else if let Some(def) = &request.default_option {
            def.clone()
        } else if let Some(idx) = *selected_option
            && let Some(opt) = request.options.get(idx)
        {
            opt.clone()
        } else {
            return Err("Enter an answer or press Esc to cancel.".to_owned());
        };
        if let Some(tx) = reply.take() {
            let _ = tx.send(AskUserResponse {
                answered: true,
                answer: chosen,
            });
        }
        Ok(())
    }

    pub fn insert_char(&mut self, ch: char) {
        if let Self::AskUser { answer, cursor_byte, .. } = self && ch != '\n' && ch != '\r' {
            text_insert_char(answer, cursor_byte, ch);
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            if ch != '\n' && ch != '\r' {
                self.insert_char(ch);
            }
        }
    }

    pub fn backspace(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            text_backspace(answer, cursor_byte);
        }
    }

    pub fn move_left(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            *cursor_byte = prev_char_boundary(answer, *cursor_byte);
        }
    }

    pub fn move_right(&mut self) {
        if let Self::AskUser { answer, cursor_byte, .. } = self {
            *cursor_byte = next_char_boundary(answer, *cursor_byte);
        }
    }

    pub fn select_prev_option(&mut self) {
        if let Self::AskUser { request, selected_option, .. } = self && !request.options.is_empty() {
            *selected_option = Some(match *selected_option {
                Some(idx) if idx > 0 => idx - 1,
                _ => request.options.len() - 1,
            });
        }
    }

    pub fn select_next_option(&mut self) {
        if let Self::AskUser { request, selected_option, .. } = self && !request.options.is_empty() {
            *selected_option = Some(match *selected_option {
                Some(idx) => (idx + 1) % request.options.len(),
                None => 0,
            });
        }
    }
}

/// Cached visual representation of a single `TranscriptEntry` at a specific terminal width.
#[derive(Clone, Debug)]
pub struct TranscriptItem {
    pub entry: TranscriptEntry,
    pub collapsed: bool,
    pub collapsible: bool,
    cached_width: u16,
    wrapped_lines: Vec<Line<'static>>,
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
}

/// Visible viewport slice derived in `O(log N)` from `cumulative_rows`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleSlice {
    pub first_item: usize,
    pub skip_lines: usize,
    pub first_row: usize,
    pub end_row: usize,
}

/// Complete UI state for the `ratatui` interactive `chat` frontend.
pub struct ChatAppState {
    pub metrics: SessionMetrics,
    pub run_state: RunUiState,
    pub items: Vec<TranscriptItem>,
    cumulative_rows: Vec<usize>,
    cached_width: u16,
    last_viewport_height: usize,
    pub scroll_from_bottom: usize,
    pub auto_follow: bool,
    pub mouse_captured: bool,
    pub should_quit: bool,
    pub input: String,
    pub cursor_byte: usize,
    pub pending_hitl: Option<PendingHitlModal>,
    pub focused_collapsible: Option<usize>,
    pub last_ctrl_c: Option<Instant>,
    pub transient_notice: Option<String>,
    wrap_recompute_count: usize,
}

impl ChatAppState {
    pub fn new(initial_metrics: SessionMetrics) -> Self {
        Self {
            metrics: initial_metrics,
            run_state: RunUiState::Idle,
            items: Vec::new(),
            cumulative_rows: Vec::new(),
            cached_width: 0,
            last_viewport_height: 20,
            scroll_from_bottom: 0,
            auto_follow: true,
            mouse_captured: true,
            should_quit: false,
            input: String::new(),
            cursor_byte: 0,
            pending_hitl: None,
            focused_collapsible: None,
            last_ctrl_c: None,
            transient_notice: None,
            wrap_recompute_count: 0,
        }
    }

    pub fn total_rows(&self) -> usize {
        self.cumulative_rows.last().copied().unwrap_or(0)
    }

    pub fn cached_width(&self) -> u16 {
        self.cached_width
    }

    pub fn wrap_recompute_count(&self) -> usize {
        self.wrap_recompute_count
    }

    pub fn on_resize(&mut self, cols: u16, _rows: u16) {
        let inner_w = cols.saturating_sub(2).max(1);
        if inner_w != self.cached_width {
            self.cached_width = 0;
        }
    }

    /// Recomputes wrapped lines only for items whose `cached_width != width`.
    pub fn ensure_layout(&mut self, width: u16) {
        let target_w = width.max(1);
        if self.cached_width == target_w && self.cumulative_rows.len() == self.items.len() {
            return;
        }
        self.cumulative_rows.clear();
        self.cumulative_rows.reserve(self.items.len());
        let mut running = 0usize;
        for item in &mut self.items {
            if item.cached_width != target_w {
                wrap_transcript_item(item, target_w);
                self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            }
            running = running.saturating_add(item.wrapped_lines.len());
            self.cumulative_rows.push(running);
        }
        self.cached_width = target_w;
    }

    pub fn push_entry(&mut self, entry: TranscriptEntry) {
        let idx = self.items.len();
        let mut item = TranscriptItem::from_entry(entry);
        if item.collapsible {
            self.focused_collapsible = Some(idx);
        }
        if self.cached_width > 0 {
            wrap_transcript_item(&mut item, self.cached_width);
            self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            let prev = self.total_rows();
            self.cumulative_rows
                .push(prev.saturating_add(item.wrapped_lines.len()));
        }
        self.items.push(item);
    }

    pub fn replace_history(&mut self, entries: Vec<TranscriptEntry>) {
        self.items = entries
            .into_iter()
            .map(TranscriptItem::from_entry)
            .collect();
        self.focused_collapsible = self.items.iter().rposition(|it| it.collapsible);
        self.cumulative_rows.clear();
        let width = self.cached_width;
        self.cached_width = 0;
        if width > 0 {
            self.ensure_layout(width);
        }
        self.scroll_from_bottom = 0;
        self.auto_follow = true;
    }

    pub fn push_system_notice(&mut self, msg: impl Into<String>) {
        self.push_entry(TranscriptEntry {
            event_id: None,
            timestamp: String::new(),
            agent_id: "system".to_owned(),
            kind: TranscriptKind::System,
            content: msg.into(),
        });
    }

    pub fn push_error_notice(&mut self, msg: impl Into<String>) {
        self.push_entry(TranscriptEntry {
            event_id: None,
            timestamp: String::new(),
            agent_id: "system".to_owned(),
            kind: TranscriptKind::Error,
            content: msg.into(),
        });
    }

    pub fn apply_controller_event(&mut self, ev: ControllerEvent) {
        match ev {
            ControllerEvent::StatusChanged(state) => {
                self.run_state = state;
                if state == RunUiState::Idle {
                    self.pending_hitl = None;
                }
            }
            ControllerEvent::TranscriptAdded(entry) => self.push_entry(entry),
            ControllerEvent::EventObserved(_) => {}
            ControllerEvent::MetricsUpdated(metrics) => self.metrics = metrics,
            ControllerEvent::HistoryReplaced(entries) => self.replace_history(entries),
            ControllerEvent::SystemNotice(msg) => self.push_system_notice(msg),
            ControllerEvent::ErrorNotice(msg) => self.push_error_notice(msg),
            ControllerEvent::ShutdownComplete => self.should_quit = true,
        }
    }

    /// Toggles collapse state on the focused (or most recent) collapsible item and updates
    /// `cumulative_rows` in place without re-wrapping other items.
    pub fn toggle_last_collapsible(&mut self) -> bool {
        let target = self
            .focused_collapsible
            .filter(|&i| i < self.items.len() && self.items[i].collapsible)
            .or_else(|| self.items.iter().rposition(|it| it.collapsible));
        let Some(idx) = target else {
            return false;
        };
        self.focused_collapsible = Some(idx);
        let items_len = self.items.len();
        let item = &mut self.items[idx];
        item.collapsed = !item.collapsed;
        item.cached_width = 0;

        if self.cached_width > 0 && self.cumulative_rows.len() == items_len {
            wrap_transcript_item(item, self.cached_width);
            self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            let mut running = idx
                .checked_sub(1)
                .and_then(|p| self.cumulative_rows.get(p).copied())
                .unwrap_or(0);
            for i in idx..items_len {
                running = running.saturating_add(self.items[i].wrapped_lines.len());
                self.cumulative_rows[i] = running;
            }
        }
        true
    }

    pub fn scroll_up(&mut self, lines: usize) {
        let max_scroll = self.total_rows().saturating_sub(self.last_viewport_height);
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(lines)
            .min(max_scroll);
        self.auto_follow = self.scroll_from_bottom == 0;
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
        if self.scroll_from_bottom == 0 {
            self.auto_follow = true;
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll_from_bottom = self.total_rows().saturating_sub(self.last_viewport_height);
        self.auto_follow = self.scroll_from_bottom == 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
        self.auto_follow = true;
    }

    /// Computes the first visible item and skipped visual line offset in `O(log N)`.
    pub fn visible_slice(&mut self, viewport_height: usize) -> VisibleSlice {
        self.last_viewport_height = viewport_height;
        let total = self.total_rows();
        let max_scroll = total.saturating_sub(viewport_height);
        if self.scroll_from_bottom > max_scroll {
            self.scroll_from_bottom = max_scroll;
        }
        if self.scroll_from_bottom == 0 {
            self.auto_follow = true;
        }
        let end_row = total.saturating_sub(self.scroll_from_bottom);
        let first_row = end_row.saturating_sub(viewport_height);
        let first_item = self.cumulative_rows.partition_point(|&cum| cum <= first_row);
        let prev_cum = first_item
            .checked_sub(1)
            .and_then(|i| self.cumulative_rows.get(i).copied())
            .unwrap_or(0);
        let skip_lines = first_row.saturating_sub(prev_cum);
        VisibleSlice {
            first_item,
            skip_lines,
            first_row,
            end_row,
        }
    }

    pub fn matching_slash_hints(&self) -> Vec<&'static SlashCommandSpec> {
        let trimmed = self.input.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains('\n') {
            return Vec::new();
        }
        let prefix = trimmed.to_ascii_lowercase();
        SLASH_COMMANDS
            .iter()
            .filter(|spec| spec.name.starts_with(&prefix) || spec.usage.starts_with(&prefix))
            .collect()
    }

    pub fn autocomplete_slash(&mut self) -> bool {
        let hints = self.matching_slash_hints();
        let Some(first) = hints.first() else {
            return false;
        };
        if first.usage.contains('<') {
            self.input = format!("{} ", first.name);
        } else {
            self.input = first.name.to_owned();
        }
        self.cursor_byte = self.input.len();
        true
    }

    pub fn insert_char(&mut self, ch: char) {
        text_insert_char(&mut self.input, &mut self.cursor_byte, if ch == '\r' { '\n' } else { ch });
    }

    pub fn insert_str(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let pos = self.cursor_byte.min(self.input.len());
        self.input.insert_str(pos, &normalized);
        self.cursor_byte = pos + normalized.len();
    }

    pub fn backspace(&mut self) {
        text_backspace(&mut self.input, &mut self.cursor_byte);
    }

    pub fn delete(&mut self) {
        if self.cursor_byte < self.input.len() {
            let next = next_char_boundary(&self.input, self.cursor_byte);
            self.input.drain(self.cursor_byte..next);
        }
    }

    pub fn move_left(&mut self) {
        self.cursor_byte = prev_char_boundary(&self.input, self.cursor_byte);
    }

    pub fn move_right(&mut self) {
        self.cursor_byte = next_char_boundary(&self.input, self.cursor_byte);
    }

    pub fn move_home(&mut self) {
        let before = &self.input[..self.cursor_byte.min(self.input.len())];
        self.cursor_byte = before.rfind('\n').map_or(0, |idx| idx + 1);
    }

    pub fn move_end(&mut self) {
        let cur = self.cursor_byte.min(self.input.len());
        self.cursor_byte = self.input[cur..]
            .find('\n')
            .map_or(self.input.len(), |rel| cur + rel);
    }

    pub fn take_input(&mut self) -> String {
        self.cursor_byte = 0;
        std::mem::take(&mut self.input)
    }
}

fn is_entry_collapsible(entry: &TranscriptEntry) -> bool {
    match &entry.kind {
        TranscriptKind::ToolResult { .. } => {
            entry.content.lines().count() > 6 || entry.content.len() > 400
        }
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
    item.cached_width = width.max(1);
    item.wrapped_lines = out;
}

fn clip_to_display_width(text: &str, max_cols: usize) -> String {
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

fn text_insert_char(buf: &mut String, cursor_byte: &mut usize, ch: char) {
    let pos = (*cursor_byte).min(buf.len());
    buf.insert(pos, ch);
    *cursor_byte = pos + ch.len_utf8();
}

fn text_backspace(buf: &mut String, cursor_byte: &mut usize) {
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
