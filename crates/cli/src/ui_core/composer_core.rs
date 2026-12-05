//! Pure, render-free composer kernel: multi-line editing, cursor state, paste
//! capsule folding, history ring, and `/` slash + `@` file completion models.
//!
//! This is the single source of truth for the input box's tricky state logic.
//! A frontend owns a `ComposerCore`, feeds it key/paste events, and paints the
//! returned plain data — no rendering logic lives here.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

use crate::i18n::Locale;
use crate::interactive::file_picker::list_workspace_files;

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
pub(super) const MAX_FILE_CANDIDATES: usize = 32;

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

/// One folded paste capsule stored beside the editing buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposerPill {
    display: String,
    raw_text: String,
}

/// Vim keybinding mode inside [`ComposerCore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VimMode {
    #[default]
    Disabled,
    Insert,
    Normal,
}

/// Pure composer state machine: buffer + cursor + pills + history + popup.
///
/// Cursor is a byte offset on an extended grapheme boundary. Logical row/col is
/// derived on demand for rendering.
#[derive(Default)]
pub struct ComposerCore {
    buffer: String,
    cursor: usize,
    preferred_column: Option<usize>,
    pills: Vec<ComposerPill>,
    history: HistoryRing,
    popup: Option<PopupMenuModel>,
    slash_items: Vec<PopupItem>,
    file_completer: Option<Arc<dyn FileCompleter>>,
    reverse_search: Option<ReverseSearchState>,
    queued_followups: VecDeque<String>,
    vim_mode: VimMode,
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
        self.preferred_column = None;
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
        if let Some(rs) = self.reverse_search.as_mut() {
            if let Some((start, _)) = rs.query.grapheme_indices(true).next_back() {
                rs.query.truncate(start);
            }
            rs.match_index = 0;
        }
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
        self.preferred_column = None;
        true
    }

    pub fn reverse_search_cancel(&mut self) -> bool {
        let Some(rs) = self.reverse_search.take() else { return false };
        self.buffer = rs.saved_draft;
        self.cursor = rs.saved_cursor.min(self.buffer.len());
        self.preferred_column = None;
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

    pub fn vim_mode(&self) -> VimMode { self.vim_mode }
    pub fn is_vim_enabled(&self) -> bool { self.vim_mode != VimMode::Disabled }

    pub fn set_vim_enabled(&mut self, enabled: bool) {
        self.vim_mode = if enabled { VimMode::Insert } else { VimMode::Disabled };
    }

    pub fn toggle_vim_mode(&mut self) -> bool {
        let next = !self.is_vim_enabled();
        self.set_vim_enabled(next);
        next
    }

    pub fn set_vim_normal(&mut self) {
        if self.is_vim_enabled() { self.vim_mode = VimMode::Normal; }
    }

    pub fn set_vim_insert(&mut self) {
        if self.is_vim_enabled() { self.vim_mode = VimMode::Insert; }
    }

    /// Deletes the grapheme at the cursor (Vim `x` / Delete key).
    pub fn delete_char_forward(&mut self) -> bool {
        let Some(end) = self
            .grapheme_cursor()
            .next_boundary(&self.buffer, 0)
            .expect("full buffer")
        else {
            return false;
        };
        self.buffer.drain(self.cursor..end);
        self.refresh_after_edit();
        true
    }

    /// Byte offset of the cursor (always on an extended grapheme boundary).
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Logical row and Unicode scalar column for the renderer.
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
        self.refresh_after_edit();
    }

    /// Inserts raw text at the cursor (CRLF/CR normalized to `\n`).
    pub fn insert_str(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.buffer.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
        self.refresh_after_edit();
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
        self.refresh_after_edit();
        Some(display)
    }

    /// Backspace: capsule-aware, then `@<token>` block-aware, then one grapheme.
    /// Returns `true` when something was deleted.
    pub fn backspace(&mut self) -> bool {
        if self.try_backspace_pill() || try_backspace_at_block(&mut self.buffer, &mut self.cursor) {
            self.refresh_after_edit();
            return true;
        }
        let Some(start) = self
            .grapheme_cursor()
            .prev_boundary(&self.buffer, 0)
            .expect("full buffer")
        else {
            return false;
        };
        self.buffer.drain(start..self.cursor);
        self.cursor = start;
        self.refresh_after_edit();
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

    fn grapheme_cursor(&self) -> GraphemeCursor {
        GraphemeCursor::new(self.cursor, self.buffer.len(), true)
    }

    fn normalize_after_edit(&mut self) {
        let mut cursor = self.grapheme_cursor();
        // Inserting a joiner or deleting a separator can join clusters across
        // the edit. Advance past the merged grapheme to keep the caret editable.
        if !cursor.is_boundary(&self.buffer, 0).expect("full buffer") {
            self.cursor = cursor
                .next_boundary(&self.buffer, 0)
                .expect("full buffer")
                .expect("buffer end is a boundary");
        }
        self.preferred_column = None;
    }

    fn refresh_after_edit(&mut self) {
        self.normalize_after_edit();
        self.refresh_completions();
    }

    fn move_cursor(&mut self, target: usize) -> bool {
        if target == self.cursor {
            return false;
        }
        self.cursor = target;
        self.preferred_column = None;
        self.refresh_completions();
        true
    }

    pub fn move_left(&mut self) -> bool {
        let target = self
            .grapheme_cursor()
            .prev_boundary(&self.buffer, 0)
            .expect("full buffer");
        target.is_some_and(|target| self.move_cursor(target))
    }

    pub fn move_right(&mut self) -> bool {
        let target = self
            .grapheme_cursor()
            .next_boundary(&self.buffer, 0)
            .expect("full buffer");
        target.is_some_and(|target| self.move_cursor(target))
    }

    /// Word-level jump left (alt+b style). Returns `true` when moved.
    pub fn move_word_left(&mut self) -> bool {
        let mut clusters = self.buffer[..self.cursor].grapheme_indices(true).rev();
        let target = clusters
            .find(|(_, cluster)| cluster.chars().any(is_word_char))
            .and_then(|_| clusters.find(|(_, cluster)| !cluster.chars().any(is_word_char)))
            .map_or(0, |(index, cluster)| index + cluster.len());
        self.move_cursor(target)
    }

    /// Word-level jump right (alt+f style). Returns `true` when moved.
    pub fn move_word_right(&mut self) -> bool {
        let mut clusters = self.buffer[self.cursor..].grapheme_indices(true);
        let target = clusters
            .find(|(_, cluster)| cluster.chars().any(is_word_char))
            .and_then(|_| clusters.find(|(_, cluster)| !cluster.chars().any(is_word_char)))
            .map_or(self.buffer.len(), |(index, _)| self.cursor + index);
        self.move_cursor(target)
    }

    /// Moves to the closest grapheme boundary at or before the preferred
    /// terminal column on the previous logical line. Returns `true` on move.
    pub fn move_line_up(&mut self) -> bool {
        self.move_line(-1)
    }

    /// Moves to the closest grapheme boundary at or before the preferred
    /// terminal column on the next logical line. Returns `true` on move.
    pub fn move_line_down(&mut self) -> bool {
        self.move_line(1)
    }

    fn move_line(&mut self, offset: isize) -> bool {
        let starts = line_starts(&self.buffer);
        let row = starts.partition_point(|&start| start <= self.cursor) - 1;
        let Some(target_row) = row
            .checked_add_signed(offset)
            .filter(|&r| r < starts.len())
        else {
            return false;
        };
        let preferred = self.preferred_column.unwrap_or_else(|| {
            self.buffer[starts[row]..self.cursor]
                .graphemes(true)
                .map(UnicodeWidthStr::width)
                .sum()
        });
        let target_start = starts[target_row];
        let line = match starts.get(target_row + 1) {
            Some(&next) => {
                let line = &self.buffer[target_start..next - 1];
                line.strip_suffix('\r').unwrap_or(line)
            }
            None => &self.buffer[target_start..],
        };
        let end = if line.is_ascii() {
            char_col_to_byte(line, preferred)
        } else {
            let mut col = 0;
            let mut end = 0;
            for cluster in line.graphemes(true) {
                col += cluster.width();
                if col > preferred {
                    break;
                }
                end += cluster.len();
            }
            end
        };
        self.move_cursor(target_start + end);
        self.preferred_column = Some(preferred);
        true
    }

    /// Home key: moves to the start of the current logical line.
    pub fn move_home(&mut self) -> bool {
        let target = self.buffer[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        self.move_cursor(target)
    }

    /// Moves the cursor to the very end (End key / submit-free navigation).
    pub fn move_to_end(&mut self) {
        self.cursor = self.buffer.len();
        self.preferred_column = None;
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
        self.move_to_end();
        true
    }

    /// Steps forward through history (restoring the live draft at the end).
    pub fn history_next(&mut self) -> bool {
        let Some(entry) = self.history.step_forward() else {
            return false;
        };
        self.buffer = entry;
        self.move_to_end();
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
        self.normalize_after_edit();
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
        self.preferred_column = None;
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


pub use crate::ui_core::composer_helpers::{
    HistoryRing, default_slash_popup_items, list_single_level_fs_entries,
};
use crate::ui_core::composer_helpers::{
    ReverseSearchState, char_col_to_byte, is_single_level_path_needle, is_word_char,
    line_starts, token_span_around, try_backspace_at_block,
};
