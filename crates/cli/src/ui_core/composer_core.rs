//! Pure, render-free composer kernel: multi-line editing, cursor state, paste
//! capsule folding, history ring, and `/` slash + `@` file completion models.
//!
//! This is the single source of truth for the input box's tricky state logic.
//! A frontend owns a `ComposerCore`, feeds it key/paste events, and paints the
//! returned plain data — no rendering logic lives here.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::i18n::{Locale, tr};
use crate::interactive::file_picker::list_workspace_files;
use crate::interactive::slash::SLASH_COMMANDS;

/// Paste payloads at or above this line count fold into a capsule.
pub const PILL_FOLD_LINES: usize = 5;
/// Paste payloads at or above this char count fold into a capsule.
pub const PILL_FOLD_CHARS: usize = 400;

/// Why [`ComposerCore::expand_for_submit`] refused to produce submit text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteExpandError {
    /// The buffer is blank; there is nothing to submit.
    Blank,
    /// A registered capsule label no longer appears verbatim (it was edited);
    /// expanding now would silently drop its payload.
    OrphanedLabel,
    /// A registered capsule label appears more than once; the anchor is
    /// ambiguous, so no occurrence is expanded.
    AmbiguousLabel,
}
/// Upper bound on `@` file candidates shown at once.
const MAX_FILE_CANDIDATES: usize = 32;
/// History ring capacity.
const HISTORY_CAP: usize = 100;

/// One completion entry rendered by the frontend's popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupItem {
    /// Primary label (slash command name or relative file path).
    pub title: String,
    /// Short description line.
    pub description: String,
    /// Optional secondary hint (e.g. slash usage string).
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupKind {
    Slash,
    File,
}

/// Structured completion popup state: the frontend only paints the list above
/// the composer and applies `select_next/prev` highlighting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupMenuModel {
    pub kind: PopupKind,
    pub items: Vec<PopupItem>,
    pub selected: usize,
}

impl PopupMenuModel {
    fn new(kind: PopupKind, items: Vec<PopupItem>) -> Self {
        Self { kind, items, selected: 0 }
    }

    pub fn selected_item(&self) -> Option<&PopupItem> {
        self.items.get(self.selected)
    }

    /// Moves the selection with wrap-around. Returns `true` when it moved.
    pub fn select_next(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.selected = (self.selected + 1) % self.items.len();
        true
    }

    /// Moves the selection backwards with wrap-around. Returns `true` on move.
    pub fn select_prev(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.selected = if self.selected == 0 { self.items.len() - 1 } else { self.selected - 1 };
        true
    }
}

/// Source of workspace-relative file paths for `@` completion. Injected so the
/// composer kernel stays testable without touching a real filesystem.
pub trait FileCompleter: Send + Sync {
    fn list_relative_files(&self) -> Vec<String>;

    /// Optional workspace root enabling single-level `@./` and `@../` directory listing.
    fn workspace_root(&self) -> Option<&Path> {
        None
    }
}

/// Walks the workspace honoring `.gitignore` (shared with the plain REPL).
pub struct WorkspaceFileCompleter {
    workdir: PathBuf,
}

impl WorkspaceFileCompleter {
    pub fn new(workdir: PathBuf) -> Self {
        Self { workdir }
    }
}

impl FileCompleter for WorkspaceFileCompleter {
    fn list_relative_files(&self) -> Vec<String> {
        list_workspace_files(&self.workdir, 2000)
    }

    fn workspace_root(&self) -> Option<&Path> {
        Some(&self.workdir)
    }
}

/// Fixed-size ring of submitted prompts with shell-style draft preservation.
#[derive(Default)]
pub struct HistoryRing {
    entries: Vec<String>,
    /// Current traversal position; `None` means "on the live draft".
    pos: Option<usize>,
    draft: Option<String>,
}

impl HistoryRing {
    /// Pushes a submitted entry, deduplicating consecutive repeats.
    pub fn push(&mut self, entry: String) {
        if entry.trim().is_empty() {
            return;
        }
        if self.entries.last().is_some_and(|last| last == &entry) {
            return;
        }
        self.entries.push(entry);
        if self.entries.len() > HISTORY_CAP {
            self.entries.remove(0);
        }
        self.pos = None;
        self.draft = None;
    }

    /// Steps back through history. Returns the older entry, preserving the
    /// live draft on first entry.
    pub fn prev(&mut self, current_draft: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        match self.pos {
            None => {
                self.draft = Some(current_draft.to_owned());
                self.pos = Some(self.entries.len() - 1);
            }
            Some(0) => return None,
            Some(p) => self.pos = Some(p - 1),
        }
        self.entries.get(self.pos?).cloned()
    }

    /// Steps forward through history, restoring the draft at the end.
    pub fn step_forward(&mut self) -> Option<String> {
        let pos = self.pos?;
        if pos + 1 >= self.entries.len() {
            self.pos = None;
            return self.draft.take();
        }
        self.pos = Some(pos + 1);
        self.entries.get(self.pos?).cloned()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns unique history entries matching `query` (case-insensitive substring),
    /// ordered newest-first for `Ctrl+R` reverse incremental search.
    pub fn search_matches(&self, query: &str) -> Vec<&str> {
        let needle = query.to_ascii_lowercase();
        let mut out = Vec::new();
        for entry in self.entries.iter().rev() {
            if (needle.is_empty() || entry.to_ascii_lowercase().contains(&needle))
                && !out.contains(&entry.as_str())
            {
                out.push(entry.as_str());
            }
        }
        out
    }
}

/// Active `Ctrl+R` reverse incremental history search state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ReverseSearchState {
    query: String,
    match_index: usize,
    saved_draft: String,
    saved_cursor: usize,
}

/// One folded paste capsule stored beside the editing buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposerPill {
    display: String,
    raw_text: String,
}

/// Pure composer state machine: buffer + cursor + pills + history + popup.
///
/// Cursor is a byte offset guaranteed to sit on a char boundary; row/col is
/// derived on demand for rendering.
#[derive(Default)]
pub struct ComposerCore {
    buffer: String,
    cursor: usize,
    pills: Vec<ComposerPill>,
    history: HistoryRing,
    popup: Option<PopupMenuModel>,
    slash_items: Vec<PopupItem>,
    file_completer: Option<Arc<dyn FileCompleter>>,
    reverse_search: Option<ReverseSearchState>,
    queued_followups: VecDeque<String>,
}

impl ComposerCore {
    /// Creates a composer with the canonical English slash-command catalog.
    pub fn new() -> Self {
        Self::new_localized(Locale::EnUs)
    }

    /// Creates a composer whose slash-command descriptions are localized
    /// through the shared `i18n` catalog (`desc_key`), matching the palette /
    /// `/help` surfaces.
    pub fn new_localized(locale: Locale) -> Self {
        Self {
            slash_items: default_slash_popup_items(locale),
            ..Self::default()
        }
    }

    /// Rebuilds the slash-command catalog for `locale` (keeps buffer, pills,
    /// history and completer).
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.slash_items = default_slash_popup_items(locale);
        self
    }

    pub fn with_file_completer(mut self, completer: Arc<dyn FileCompleter>) -> Self {
        self.file_completer = Some(completer);
        self
    }

    pub fn with_slash_items(mut self, items: Vec<PopupItem>) -> Self {
        self.slash_items = items;
        self
    }

    // ------------------------------------------------------------------
    // Accessors
    // ------------------------------------------------------------------

    pub fn text(&self) -> &str {
        &self.buffer
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.buffer = text.into();
        self.cursor = self.buffer.len();
        self.pills.clear();
        self.popup = None;
        self.reverse_search = None;
    }

    pub fn is_reverse_searching(&self) -> bool { self.reverse_search.is_some() }

    pub fn reverse_search_view(&self) -> Option<(&str, Option<&str>, usize, usize)> {
        let rs = self.reverse_search.as_ref()?;
        let matches = self.history.search_matches(&rs.query);
        if matches.is_empty() {
            Some((&rs.query, None, 0, 0))
        } else {
            let idx = rs.match_index % matches.len();
            Some((&rs.query, Some(matches[idx]), idx + 1, matches.len()))
        }
    }

    pub fn start_or_next_reverse_search(&mut self) {
        self.popup = None;
        if let Some(rs) = self.reverse_search.as_mut() {
            let total = self.history.search_matches(&rs.query).len();
            if total > 0 { rs.match_index = (rs.match_index + 1) % total; }
        } else {
            self.reverse_search = Some(ReverseSearchState {
                query: String::new(),
                match_index: 0,
                saved_draft: self.buffer.clone(),
                saved_cursor: self.cursor,
            });
        }
    }

    pub fn reverse_search_push(&mut self, ch: char) {
        if let Some(rs) = self.reverse_search.as_mut() { rs.query.push(ch); rs.match_index = 0; }
    }

    pub fn reverse_search_backspace(&mut self) {
        if let Some(rs) = self.reverse_search.as_mut() { rs.query.pop(); rs.match_index = 0; }
    }

    pub fn reverse_search_accept(&mut self) -> bool {
        let Some(rs) = self.reverse_search.take() else { return false };
        let matched = self.history.search_matches(&rs.query).get(rs.match_index).map(|s| (*s).to_owned());
        if let Some(hit) = matched {
            self.buffer = hit;
            self.cursor = self.buffer.len();
            self.pills.clear();
        } else {
            self.buffer = rs.saved_draft;
            self.cursor = rs.saved_cursor.min(self.buffer.len());
        }
        true
    }

    pub fn reverse_search_cancel(&mut self) -> bool {
        let Some(rs) = self.reverse_search.take() else { return false };
        self.buffer = rs.saved_draft;
        self.cursor = rs.saved_cursor.min(self.buffer.len());
        true
    }

    pub fn enqueue_followup(&mut self, prompt: String) {
        if !prompt.trim().is_empty() { self.queued_followups.push_back(prompt); }
    }

    pub fn queued_followups(&self) -> &VecDeque<String> { &self.queued_followups }
    pub fn pop_next_followup(&mut self) -> Option<String> { self.queued_followups.pop_front() }

    pub fn recall_last_followup_to_draft(&mut self) -> bool {
        let Some(last) = self.queued_followups.pop_back() else { return false };
        self.set_text(last);
        true
    }

    pub fn clear_followups(&mut self) -> usize {
        let n = self.queued_followups.len();
        self.queued_followups.clear();
        n
    }

    /// Byte offset of the cursor (always on a char boundary).
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// `(row, col)` in char units for rendering.
    pub fn cursor_row_col(&self) -> (usize, usize) {
        let before = &self.buffer[..self.cursor];
        let row = before.matches('\n').count();
        let line_start = before.rfind('\n').map_or(0, |idx| idx + 1);
        let col = before[line_start..].chars().count();
        (row, col)
    }

    pub fn line_count(&self) -> usize {
        if self.buffer.is_empty() {
            1
        } else {
            self.buffer.split('\n').count()
        }
    }

    pub fn popup(&self) -> Option<&PopupMenuModel> {
        self.popup.as_ref()
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    // ------------------------------------------------------------------
    // Editing
    // ------------------------------------------------------------------

    /// Inserts a single char at the cursor.
    pub fn insert_char(&mut self, ch: char) {
        self.buffer.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
        self.refresh_completions();
    }

    /// Inserts raw text at the cursor (CRLF/CR normalized to `\n`).
    pub fn insert_str(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.buffer.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
        self.refresh_completions();
    }

    /// Inserts an explicit newline (Enter key without submit intent).
    pub fn newline(&mut self) {
        self.insert_char('\n');
    }

    /// Inserts pasted text, folding payloads at/above the capsule thresholds
    /// (`{PILL_FOLD_LINES}` lines or `{PILL_FOLD_CHARS}` chars) into a compact
    /// label like `[Pasted text #1 · 52 lines]`.
    ///
    /// Returns `Some(label)` when the text folded, `None` when inserted raw.
    pub fn insert_paste(&mut self, raw_text: &str) -> Option<String> {
        let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
        let line_count = normalized.split('\n').count();
        let char_count = normalized.chars().count();
        if line_count < PILL_FOLD_LINES && char_count < PILL_FOLD_CHARS {
            self.insert_str(&normalized);
            return None;
        }
        let base_label = format!("[Pasted text #{} · {line_count} lines]", self.pills.len() + 1);
        let mut display = base_label.clone();
        let mut suffix = 2usize;
        while self.pills.iter().any(|p| p.display == display) || self.buffer.contains(&display) {
            display = format!("{base_label} #{suffix}");
            suffix += 1;
        }
        self.buffer.insert_str(self.cursor, &display);
        self.cursor += display.len();
        self.pills.push(ComposerPill { display: display.clone(), raw_text: normalized });
        self.refresh_completions();
        Some(display)
    }

    /// Backspace: capsule-aware, then `@<token>` block-aware, then plain char.
    /// Returns `true` when something was deleted.
    pub fn backspace(&mut self) -> bool {
        if self.try_backspace_pill() || try_backspace_at_block(&mut self.buffer, &mut self.cursor) {
            self.refresh_completions();
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let prev = self.buffer[..self.cursor]
            .chars()
            .next_back()
            .expect("cursor is on a char boundary");
        self.buffer.remove(self.cursor - prev.len_utf8());
        self.cursor -= prev.len_utf8();
        self.refresh_completions();
        true
    }

    /// Deletes the whole capsule label when the cursor sits inside or right
    /// after one. Returns `true` when a capsule was removed.
    fn try_backspace_pill(&mut self) -> bool {
        let cur = self.cursor.min(self.buffer.len());
        if cur == 0 || self.pills.is_empty() {
            return false;
        }
        let mut matched: Option<(usize, usize)> = None;
        for pill in &self.pills {
            let mut search_from = 0usize;
            while let Some(rel) = self.buffer[search_from..].find(&pill.display) {
                let start = search_from + rel;
                let end = start + pill.display.len();
                if cur > start && cur <= end {
                    matched = Some((start, end));
                    break;
                }
                search_from = end;
            }
            if matched.is_some() {
                break;
            }
        }
        let Some((start, end)) = matched else {
            return false;
        };
        let removed_label = self.buffer[start..end].to_owned();
        self.buffer.drain(start..end);
        self.cursor = start;
        self.pills.retain(|pill| pill.display != removed_label);
        true
    }

    pub fn move_left(&mut self) -> bool {
        let Some(prev) = self.buffer[..self.cursor].chars().next_back() else {
            return false;
        };
        self.cursor -= prev.len_utf8();
        self.refresh_completions();
        true
    }

    pub fn move_right(&mut self) -> bool {
        if self.cursor >= self.buffer.len() {
            return false;
        }
        let next = self.buffer[self.cursor..].chars().next().expect("cursor on boundary");
        self.cursor += next.len_utf8();
        self.refresh_completions();
        true
    }

    /// Word-level jump left (alt+b style). Returns `true` when moved.
    pub fn move_word_left(&mut self) -> bool {
        let start = self.cursor;
        let mut moved = false;
        while let Some(prev) = self.buffer[..self.cursor].chars().next_back() {
            if is_word_char(prev) {
                break;
            }
            self.cursor -= prev.len_utf8();
            moved = true;
        }
        while let Some(prev) = self.buffer[..self.cursor].chars().next_back() {
            if !is_word_char(prev) {
                break;
            }
            self.cursor -= prev.len_utf8();
            moved = true;
        }
        if moved {
            self.refresh_completions();
        }
        moved && self.cursor != start
    }

    /// Word-level jump right (alt+f style). Returns `true` when moved.
    pub fn move_word_right(&mut self) -> bool {
        let start = self.cursor;
        let mut moved = false;
        while let Some(next) = self.buffer[self.cursor..].chars().next() {
            if is_word_char(next) {
                break;
            }
            self.cursor += next.len_utf8();
            moved = true;
        }
        while let Some(next) = self.buffer[self.cursor..].chars().next() {
            if !is_word_char(next) {
                break;
            }
            self.cursor += next.len_utf8();
            moved = true;
        }
        if moved {
            self.refresh_completions();
        }
        moved && self.cursor != start
    }

    /// Moves to the same char column on the previous line. Returns `true`.
    pub fn move_line_up(&mut self) -> bool {
        let (row, col) = self.cursor_row_col();
        if row == 0 {
            return false;
        }
        let starts = line_starts(&self.buffer);
        let target_start = starts[row - 1];
        let target_end = starts[row] - 1; // before the '\n'
        self.cursor = char_col_to_byte(&self.buffer[target_start..target_end], col) + target_start;
        self.refresh_completions();
        true
    }

    /// Moves to the same char column on the next line. Returns `true`.
    pub fn move_line_down(&mut self) -> bool {
        let (row, col) = self.cursor_row_col();
        let starts = line_starts(&self.buffer);
        if row + 1 >= starts.len() {
            return false;
        }
        let target_start = starts[row + 1];
        let target_end = starts.get(row + 2).map_or(self.buffer.len(), |s| s - 1);
        self.cursor = char_col_to_byte(&self.buffer[target_start..target_end], col) + target_start;
        self.refresh_completions();
        true
    }

    /// Home key: moves to the start of the current line (and stays at the
    /// buffer start on the first line), mirroring the legacy TUI's `move_home`.
    pub fn move_home(&mut self) -> bool {
        let target = self.buffer[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        if target == self.cursor {
            return false;
        }
        self.cursor = target;
        self.refresh_completions();
        true
    }

    /// Moves the cursor to the very end (End key / submit-free navigation).
    pub fn move_to_end(&mut self) {
        self.cursor = self.buffer.len();
        self.refresh_completions();
    }

    // ------------------------------------------------------------------
    // History
    // ------------------------------------------------------------------

    /// Steps to the previous submitted prompt. Returns `true` on change.
    pub fn history_prev(&mut self) -> bool {
        let Some(entry) = self.history.prev(&self.buffer) else {
            return false;
        };
        self.buffer = entry;
        self.cursor = self.buffer.len();
        self.refresh_completions();
        true
    }

    /// Steps forward through history (restoring the live draft at the end).
    pub fn history_next(&mut self) -> bool {
        let Some(entry) = self.history.step_forward() else {
            return false;
        };
        self.buffer = entry;
        self.cursor = self.buffer.len();
        self.refresh_completions();
        true
    }

    // ------------------------------------------------------------------
    // Completions
    // ------------------------------------------------------------------

    /// Recomputes the completion popup from the cursor prefix:
    ///
    /// * `/` command prefix at buffer start → slash candidates;
    /// * `@<token>` under the cursor → fuzzy workspace file candidates.
    pub fn refresh_completions(&mut self) {
        self.popup = self.compute_completions();
    }

    fn compute_completions(&self) -> Option<PopupMenuModel> {
        let prefix_slice = &self.buffer[..self.cursor];
        if prefix_slice.starts_with('/') && !prefix_slice.contains(char::is_whitespace) {
            let needle = prefix_slice.to_ascii_lowercase();
            let items: Vec<PopupItem> = self
                .slash_items
                .iter()
                .filter(|item| item.title.to_ascii_lowercase().starts_with(&needle))
                .cloned()
                .collect();
            return (!items.is_empty()).then_some(PopupMenuModel::new(PopupKind::Slash, items));
        }

        let (token_start, token_end) = token_span_around(prefix_slice, self.cursor);
        let token = &prefix_slice[token_start..token_end];
        let needle = token.strip_prefix('@')?;

        // Mode B: single-level live directory listing for `/`, `~/`, `../`, `./`.
        if is_single_level_path_needle(needle) {
            let ws_root = self
                .file_completer
                .as_deref()
                .and_then(FileCompleter::workspace_root)
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok());
            let home_dir = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let items = list_single_level_fs_entries(
                needle,
                ws_root.as_deref(),
                home_dir.as_deref(),
            );
            return (!items.is_empty()).then_some(PopupMenuModel::new(PopupKind::File, items));
        }

        // Mode A: workspace fuzzy matching.
        let completer = self.file_completer.as_ref()?;
        let needle_lower = needle.to_ascii_lowercase();
        let items: Vec<PopupItem> = completer
            .list_relative_files()
            .into_iter()
            .filter(|rel| needle_lower.is_empty() || rel.to_ascii_lowercase().contains(&needle_lower))
            .take(MAX_FILE_CANDIDATES)
            .map(|rel| PopupItem { title: rel, description: String::new(), detail: None })
            .collect();
        (!items.is_empty()).then_some(PopupMenuModel::new(PopupKind::File, items))
    }

    /// Selects the next popup entry (wrap-around). Returns `true` on move.
    pub fn popup_next(&mut self) -> bool {
        self.popup.as_mut().is_some_and(PopupMenuModel::select_next)
    }

    /// Selects the previous popup entry (wrap-around). Returns `true` on move.
    pub fn popup_prev(&mut self) -> bool {
        self.popup.as_mut().is_some_and(PopupMenuModel::select_prev)
    }

    /// Applies the highlighted completion into the buffer. Returns `true` when
    /// a candidate was committed.
    ///
    /// The cursor context is re-validated first: a stale popup (left over from
    /// before a cursor move) never splices into an unrelated region.
    pub fn popup_commit(&mut self) -> bool {
        let Some(popup) = self.popup.as_ref() else {
            return false;
        };
        let Some(item) = popup.selected_item() else {
            return false;
        };
        let prefix = &self.buffer[..self.cursor];
        let span = match popup.kind {
            PopupKind::Slash => {
                // Slash completions only apply while the whole prefix is the
                // command word: starts with '/' and contains no whitespace.
                if !prefix.starts_with('/') || prefix.contains(char::is_whitespace) {
                    return false;
                }
                (0, self.cursor)
            }
            PopupKind::File => {
                let (token_start, token_end) = token_span_around(prefix, self.cursor);
                if !prefix[token_start..].starts_with('@') {
                    return false;
                }
                (token_start, token_end)
            }
        };
        let kind = popup.kind;
        let is_dir_entry = kind == PopupKind::File && item.title.ends_with('/');
        let replacement = match kind {
            PopupKind::Slash => format!("{} ", item.title),
            PopupKind::File => format!("@{}", item.title),
        };
        self.buffer.replace_range(span.0..span.1, &replacement);
        self.cursor = span.0 + replacement.len();
        if kind == PopupKind::File && !is_dir_entry {
            // Committing a concrete file finishes completion and closes the drawer.
            self.popup = None;
        } else {
            // Committing a directory (`.../`) immediately refreshes its child entries.
            self.refresh_completions();
        }
        true
    }

    /// Closes the completion popup without committing (Esc).
    pub fn dismiss_popup(&mut self) {
        self.popup = None;
    }

    // ------------------------------------------------------------------
    // Submit
    // ------------------------------------------------------------------

    /// Expands every folded capsule back to its full payload and returns the
    /// lossless submission text. Returns `None` for blank input.
    ///
    /// On success the text enters the history ring and the buffer resets.
    /// Lossless submission text: expands every folded capsule back to its raw
    /// payload, clears the composer, and pushes the prompt onto the history
    /// ring.
    ///
    /// Fails (leaving the composer untouched for the operator to fix) when a
    /// registered capsule label is no longer present exactly once: a missing
    /// label means the capsule text was edited (its payload would be silently
    /// dropped), a duplicated one means the anchor is ambiguous. This is what
    /// keeps the expansion provably lossless.
    pub fn expand_for_submit(&mut self) -> Result<String, PasteExpandError> {
        if self.buffer.trim().is_empty() {
            return Err(PasteExpandError::Blank);
        }
        for pill in &self.pills {
            let occurrences = self.buffer.match_indices(&pill.display).count();
            match occurrences {
                0 => return Err(PasteExpandError::OrphanedLabel),
                1 => {}
                _ => return Err(PasteExpandError::AmbiguousLabel),
            }
        }
        let mut text = std::mem::take(&mut self.buffer);
        self.cursor = 0;
        // Anchor every capsule on the un-expanded buffer, then splice from the
        // end so earlier offsets stay valid (and no nested label hijacks).
        let mut anchors: Vec<(usize, usize, String)> = self
            .pills
            .iter()
            .filter_map(|pill| text.find(&pill.display).map(|pos| (pos, pill.display.len(), pill.raw_text.clone())))
            .collect();
        anchors.sort_by_key(|(pos, _, _)| std::cmp::Reverse(*pos));
        for (pos, len, raw) in anchors {
            text.replace_range(pos..pos + len, &raw);
        }
        self.pills.clear();
        self.popup = None;
        self.history.push(text.clone());
        Ok(text)
    }
}

fn is_single_level_path_needle(needle: &str) -> bool {
    needle.starts_with('/')
        || needle.starts_with("~/")
        || needle == "~"
        || needle.starts_with("../")
        || needle == ".."
        || needle.starts_with("./")
}

/// Lists immediate single-level children of the directory referenced by `needle`
/// (`/`, `~/`, `../`, `./`) via a single non-recursive `std::fs::read_dir`.
pub fn list_single_level_fs_entries(
    needle: &str,
    workspace_root: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<PopupItem> {
    if needle == "~" {
        return vec![PopupItem {
            title: "~/".to_owned(),
            description: "dir".to_owned(),
            detail: None,
        }];
    }
    if needle == ".." {
        return vec![PopupItem {
            title: "../".to_owned(),
            description: "dir".to_owned(),
            detail: None,
        }];
    }
    let Some(slash_idx) = needle.rfind('/') else {
        return Vec::new();
    };
    let dir_prefix = &needle[..=slash_idx];
    let name_prefix = &needle[slash_idx + 1..];
    let name_prefix_lower = name_prefix.to_ascii_lowercase();

    let fs_dir: PathBuf = if dir_prefix.starts_with('/') {
        PathBuf::from(dir_prefix)
    } else if let Some(rest) = dir_prefix.strip_prefix("~/") {
        let Some(home) = home_dir else {
            return Vec::new();
        };
        if rest.is_empty() {
            home.to_path_buf()
        } else {
            home.join(rest)
        }
    } else {
        let Some(ws) = workspace_root else {
            return Vec::new();
        };
        ws.join(dir_prefix)
    };

    let Ok(read_dir) = std::fs::read_dir(&fs_dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(bool, String, String)> = Vec::new();
    for dent in read_dir.flatten() {
        let name = dent.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let name_lower = name.to_ascii_lowercase();
        if !name_prefix_lower.is_empty() && !name_lower.starts_with(&name_prefix_lower) {
            continue;
        }
        let is_dir = dent.path().is_dir();
        let title = if is_dir {
            format!("{dir_prefix}{name}/")
        } else {
            format!("{dir_prefix}{name}")
        };
        entries.push((is_dir, name_lower, title));
    }
    // Directories first, then files; alphabetical within each group.
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    entries
        .into_iter()
        .take(MAX_FILE_CANDIDATES)
        .map(|(is_dir, _, title)| PopupItem {
            title,
            description: if is_dir { "dir".to_owned() } else { String::new() },
            detail: None,
        })
        .collect()
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Byte offsets of every line start (0 included).
fn line_starts(buffer: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in buffer.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

/// Converts a char column into a byte offset inside `line`.
fn char_col_to_byte(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(byte, _)| byte)
}

/// Span of the whitespace-delimited token around byte offset `cursor`.
fn token_span_around(slice: &str, cursor: usize) -> (usize, usize) {
    let start = slice
        .rfind(char::is_whitespace)
        .map_or(0, |idx| idx + slice[idx..].chars().next().map_or(0, char::len_utf8));
    let end_in_slice = slice[start..]
        .find(char::is_whitespace)
        .map_or(slice.len(), |rel| start + rel);
    let end = end_in_slice.min(cursor.max(start)).max(start);
    (start, end)
}

/// Removes the `@<token>` block around the cursor on backspace. A block is a
/// whitespace-delimited token starting with `@` at a token boundary; a bare
/// `@` just typed still deletes one plain char. Mirrors the plain-REPL /
/// legacy-TUI behavior so all frontends stay consistent.
fn try_backspace_at_block(buffer: &mut String, cursor_byte: &mut usize) -> bool {
    let cur = (*cursor_byte).min(buffer.len());
    if !buffer.is_char_boundary(cur) {
        return false;
    }
    let before = &buffer[..cur];
    let at = before
        .rfind(char::is_whitespace)
        .map_or(0, |idx| idx + before[idx..].chars().next().map_or(0, char::len_utf8));
    if !before[at..].starts_with('@') {
        return false;
    }
    if cur <= at + '@'.len_utf8() {
        return false;
    }
    let rest = &buffer[at..];
    let token_end = at + rest.find(char::is_whitespace).unwrap_or(rest.len());
    buffer.drain(at..token_end);
    *cursor_byte = at;
    true
}

/// Builds the canonical slash-command popup catalog for `locale`: command
/// literals stay English (as everywhere), descriptions go through the shared
/// `i18n` catalog (`desc_key`) so the popup matches `/help` and the palette.
pub fn default_slash_popup_items(locale: Locale) -> Vec<PopupItem> {
    SLASH_COMMANDS
        .iter()
        .map(|spec| PopupItem {
            title: spec.name.to_owned(),
            description: tr(locale, spec.desc_key).to_owned(),
            detail: Some(spec.usage.to_owned()),
        })
        .collect()
}
