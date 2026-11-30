use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use ignore::WalkBuilder;

const DEFAULT_MAX_FILE_ITEMS: usize = 2000;
const DEFAULT_MAX_ATTACH_BYTES: usize = 32_768;

/// Collects relative workspace file paths respecting `.gitignore` and excluding `.git/`.
pub fn list_workspace_files(workdir: &Path, max_items: usize) -> Vec<String> {
    if !workdir.is_dir() {
        return Vec::new();
    }
    let limit = if max_items == 0 {
        DEFAULT_MAX_FILE_ITEMS
    } else {
        max_items
    };
    let mut files = Vec::new();
    let walker = WalkBuilder::new(workdir)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .hidden(false)
        .filter_entry(|entry| {
            let name = entry.file_name();
            name != ".git" && name != ".isolated_home"
        })
        .build();

    for dent in walker.flatten() {
        let path = dent.path();
        if path == workdir || !dent.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(workdir) {
            let norm = rel.to_string_lossy().replace('\\', "/");
            if !norm.is_empty() && !norm.starts_with(".git/") {
                files.push(norm);
                if files.len() >= limit {
                    break;
                }
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Expands `@<rel_path>` workspace file references into confined context attachments.
pub fn expand_at_file_references(workdir: &Path, input: &str) -> String {
    let Ok(canon_root) = std::fs::canonicalize(workdir) else {
        return input.to_owned();
    };
    let mut attached = Vec::new();
    let mut seen = BTreeSet::new();

    for raw_tok in input.split_whitespace() {
        let Some(after_at) = raw_tok.strip_prefix('@') else {
            continue;
        };
        let cleaned = after_at.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | '"' | '\''));
        if cleaned.is_empty()
            || cleaned.starts_with('/')
            || cleaned.starts_with("..")
            || cleaned.contains('\\')
            || !seen.insert(cleaned.to_owned())
        {
            continue;
        }
        let candidate = canon_root.join(cleaned);
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root)
            || canon_file == canon_root
            || !canon_file.is_file()
        {
            continue;
        }
        if canon_file
            .components()
            .any(|c| c.as_os_str() == ".git" || c.as_os_str() == ".isolated_home")
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canon_file) else {
            continue;
        };
        let truncated = bytes.len() > DEFAULT_MAX_ATTACH_BYTES;
        let max = bytes.len().min(DEFAULT_MAX_ATTACH_BYTES);
        // The size cap must not cut through a multi-byte char: back the cut off to the last
        // complete char instead of silently dropping the whole (CJK / emoji) attachment.
        let cut = match std::str::from_utf8(&bytes[..max]) {
            Ok(_) => max,
            Err(e) if truncated && e.error_len().is_none() => e.valid_up_to(),
            Err(_) => continue,
        };
        let Ok(text) = std::str::from_utf8(&bytes[..cut]) else {
            continue;
        };
        attached.push((cleaned.to_owned(), text.to_owned(), truncated));
    }

    if attached.is_empty() {
        return input.to_owned();
    }

    let mut out = input.to_owned();
    out.push_str("\n\n[Attached Workspace Files]");
    for (rel, body, truncated) in attached {
        let _ = write!(out, "\n--- {rel} ---\n{body}");
        if !body.ends_with('\n') {
            out.push('\n');
        }
        if truncated {
            out.push_str("...[truncated]\n");
        }
    }
    out
}

/// Completes `@<prefix>` workspace file tokens for `--ui plain` `SlashHelper`.
pub fn complete_at_file_token(
    workdir: &Path,
    line: &str,
    safe_pos: usize,
) -> Option<(usize, Vec<(String, String)>)> {
    let slice = &line[..safe_pos];
    let token_start = slice
        .rfind(char::is_whitespace)
        // NBSP / U+3000 / U+2028 are 2-3 bytes wide: step over the whole char, not one byte.
        .map_or(0, |idx| idx + slice[idx..].chars().next().map_or(0, char::len_utf8));
    let token = &slice[token_start..];
    let needle = token.strip_prefix('@')?;
    let needle_lower = needle.to_ascii_lowercase();

    let candidates = list_workspace_files(workdir, DEFAULT_MAX_FILE_ITEMS);
    let matches: Vec<(String, String)> = candidates
        .into_iter()
        .filter(|rel| {
            needle_lower.is_empty() || rel.to_ascii_lowercase().contains(&needle_lower)
        })
        .take(32)
        .map(|rel| {
            let rep = format!("@{rel}");
            (rel, rep)
        })
        .collect();
    Some((token_start, matches))
}
