//! Pure helper data structures (`HistoryRing`, reverse search state, path
//! completion utilities, and slash catalog builder) for [`super::composer_core`].

use std::path::{Path, PathBuf};

use crate::i18n::{Locale, tr};
use crate::interactive::slash::SLASH_COMMANDS;
use crate::ui_core::composer_core::{MAX_FILE_CANDIDATES, PopupItem};

const HISTORY_CAP: usize = 100;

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
pub(super) struct ReverseSearchState {
    pub(super) query: String,
    pub(super) match_index: usize,
    pub(super) saved_draft: String,
    pub(super) saved_cursor: usize,
}


pub(super) fn is_single_level_path_needle(needle: &str) -> bool {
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

pub(super) fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Byte offsets of every line start (0 included).
pub(super) fn line_starts(buffer: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in buffer.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

/// Converts a char column into a byte offset inside `line`.
pub(super) fn char_col_to_byte(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(byte, _)| byte)
}

/// Span of the whitespace-delimited token around byte offset `cursor`.
pub(super) fn token_span_around(slice: &str, cursor: usize) -> (usize, usize) {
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
pub(super) fn try_backspace_at_block(buffer: &mut String, cursor_byte: &mut usize) -> bool {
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
