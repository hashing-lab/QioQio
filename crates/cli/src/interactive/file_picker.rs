use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use qioqio_tools::explicit_read_grants::expand_tilde_path;

const DEFAULT_MAX_FILE_ITEMS: usize = 2000;
const DEFAULT_MAX_ATTACH_BYTES: usize = 32_768;
const MAX_DIR_PREVIEW_ENTRIES: usize = 32;

/// One existing file or directory explicitly referenced via `@<path>` in user input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAtReference {
    /// Raw token after `@` (trailing punctuation stripped).
    pub raw_token: String,
    /// Resolved path (`~/` expanded, relative paths joined to `workdir`).
    pub resolved_path: PathBuf,
    /// Real canonical path (`std::fs::canonicalize`, handles macOS `/private` symlinks).
    pub canonical_path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// Output of explicit `@<path>` extraction & context mounting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtReferenceExpansion {
    /// Prompt sent to the model (`input` + `<referenced_file ...>` blocks when any exist).
    pub expanded_prompt: String,
    /// Deduplicated existing file/directory targets to grant session read access.
    pub references: Vec<ResolvedAtReference>,
}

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

/// Extracts explicit `@<path>` tokens (at line start or preceded by whitespace,
/// excluding emails like `a@b.com`), resolves cross-workspace (`../`), home (`~/`),
/// and root (`/`) paths including canonical symlink targets, and mounts:
/// - small UTF-8 text files (`<= 32KB`) inline inside `<referenced_file path="...">`;
/// - large/binary files or directories as compact metadata summaries for on-demand `read`.
pub fn extract_and_expand_at_references(workdir: &Path, input: &str) -> AtReferenceExpansion {
    let mut references: Vec<ResolvedAtReference> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut seen_canon: BTreeSet<PathBuf> = BTreeSet::new();

    for raw_tok in input.split_whitespace() {
        let Some(after_at) = raw_tok.strip_prefix('@') else {
            continue;
        };
        let cleaned = after_at.trim_matches(|c: char| {
            matches!(c, ',' | ';' | ')' | ']' | '"' | '\'' | '。' | '，' | '；' | '：')
        });
        if cleaned.is_empty() || cleaned.contains('\0') {
            continue;
        }
        let resolved_path = if cleaned == "~" || cleaned.starts_with("~/") {
            expand_tilde_path(cleaned)
        } else {
            let p = Path::new(cleaned);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                workdir.join(p)
            }
        };
        let Ok(canonical_path) = std::fs::canonicalize(&resolved_path) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&canonical_path) else {
            continue;
        };
        if !meta.is_file() && !meta.is_dir() {
            continue;
        }
        if !seen_canon.insert(canonical_path.clone()) {
            continue;
        }

        let is_dir = meta.is_dir();
        let size_bytes = meta.len();
        let display_path = canonical_path.to_string_lossy().into_owned();

        if is_dir {
            let mut children = Vec::new();
            let mut total_children = 0usize;
            if let Ok(rd) = std::fs::read_dir(&canonical_path) {
                for dent in rd.flatten() {
                    total_children += 1;
                    if children.len() < MAX_DIR_PREVIEW_ENTRIES {
                        let name = dent.file_name().to_string_lossy().into_owned();
                        let suffix = if dent.path().is_dir() { "/" } else { "" };
                        children.push(format!("{name}{suffix}"));
                    }
                }
            }
            children.sort();
            let preview = if children.is_empty() {
                "(empty)".to_owned()
            } else if total_children > children.len() {
                format!("{}, … (+{} more)", children.join(", "), total_children - children.len())
            } else {
                children.join(", ")
            };
            blocks.push(format!(
                "<referenced_file path=\"{display_path}\" kind=\"directory\" entries=\"{total_children}\">\nDirectory read permission granted for this session. Direct entries: {preview}\nCall `read` or `audited_rg` on paths under \"{display_path}\" to inspect as needed.\n</referenced_file>"
            ));
        } else if size_bytes <= DEFAULT_MAX_ATTACH_BYTES as u64 {
            match std::fs::read(&canonical_path) {
                Ok(bytes) if !bytes.contains(&0) => match String::from_utf8(bytes) {
                    Ok(text) => {
                        let sep = if text.ends_with('\n') { "" } else { "\n" };
                        blocks.push(format!(
                            "<referenced_file path=\"{display_path}\">\n{text}{sep}</referenced_file>"
                        ));
                    }
                    Err(_) => {
                        blocks.push(format!(
                            "<referenced_file path=\"{display_path}\" kind=\"binary\" size_bytes=\"{size_bytes}\">\nBinary file; read permission granted for this session.\n</referenced_file>"
                        ));
                    }
                },
                Ok(_) => {
                    blocks.push(format!(
                        "<referenced_file path=\"{display_path}\" kind=\"binary\" size_bytes=\"{size_bytes}\">\nBinary file; read permission granted for this session.\n</referenced_file>"
                    ));
                }
                Err(_) => continue,
            }
        } else {
            let line_hint = std::fs::read(&canonical_path)
                .ok()
                .filter(|b| !b.contains(&0))
                .and_then(|b| String::from_utf8(b).ok())
                .map(|s| format!(" lines=\"{}\"", s.lines().count()))
                .unwrap_or_default();
            blocks.push(format!(
                "<referenced_file path=\"{display_path}\" kind=\"large_file\" size_bytes=\"{size_bytes}\"{line_hint}>\nFile exceeds 32KB inline limit. Read permission granted for this session; call `read` with `offset`/`limit` to inspect as needed.\n</referenced_file>"
            ));
        }

        references.push(ResolvedAtReference {
            raw_token: cleaned.to_owned(),
            resolved_path,
            canonical_path,
            is_dir,
            size_bytes,
        });
    }

    if blocks.is_empty() {
        return AtReferenceExpansion {
            expanded_prompt: input.to_owned(),
            references,
        };
    }

    let mut out = input.to_owned();
    out.push_str("\n\n[Attached Workspace Files]\n");
    out.push_str(&blocks.join("\n"));
    AtReferenceExpansion {
        expanded_prompt: out,
        references,
    }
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
