//! Codex-style inline Markdown file & directory path folding and click-to-preview resolution.
//!
//! Verified workspace file/directory paths written inside inline code spans
//! (e.g. `` `audit_0xEE.../AUDIT_REPORT.md` ``, `` `audit_0xEE.../src/` ``, or
//! `` `crates/cli/src/main.rs:42-80` ``) are folded visually to their concise basename
//! (`AUDIT_REPORT.md`, `src/`, `main.rs:42-80`) and linked with internal `qioqio-file://` /
//! `qioqio-dir://` URIs so hovering reveals the full path and clicking immediately previews
//! the file or opens the directory listing in the right dock.

use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

pub(crate) const QIOQIO_FILE_SCHEME: &str = "qioqio-file://";
pub(crate) const QIOQIO_DIR_SCHEME: &str = "qioqio-dir://";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkspacePathTarget {
    File {
        rel_path: String,
        line: Option<usize>,
        line_ranges: Vec<RangeInclusive<usize>>,
        line_label: Option<String>,
    },
    Directory {
        rel_dir: String,
    },
}

fn percent_encode_uri_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_uri_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(val) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_line_spec_ranges(raw: &str) -> Option<(Vec<RangeInclusive<usize>>, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut ranges: Vec<RangeInclusive<usize>> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    for segment in trimmed.split(',') {
        let seg = segment.trim();
        if seg.is_empty() {
            return None;
        }
        let normalized = seg
            .trim_start_matches(['L', 'l'])
            .replace("-L", "-")
            .replace("-l", "-");
        if normalized.is_empty()
            || !normalized.chars().all(|c| c.is_ascii_digit() || c == '-')
            || !normalized
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
        {
            return None;
        }
        if let Some((a, b)) = normalized.split_once('-') {
            if b.contains('-') || a.is_empty() || b.is_empty() {
                return None;
            }
            let start = a.parse::<usize>().ok().filter(|&n| n > 0)?;
            let end = b.parse::<usize>().ok().filter(|&n| n > 0)?;
            let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
            ranges.push(lo..=hi);
            labels.push(format!("{lo}-{hi}"));
        } else {
            let line = normalized.parse::<usize>().ok().filter(|&n| n > 0)?;
            ranges.push(line..=line);
            labels.push(line.to_string());
        }
    }
    if ranges.is_empty() {
        return None;
    }
    Some((ranges, labels.join(",")))
}

pub(crate) fn split_optional_line_suffix(
    raw: &str,
) -> (&str, Option<usize>, Vec<RangeInclusive<usize>>, Option<String>) {
    if let Some((head, tail)) = raw.rsplit_once(':')
        && !head.is_empty()
        && !tail.is_empty()
        && let Some((ranges, label)) = parse_line_spec_ranges(tail)
    {
        let start = ranges.first().map(|r| *r.start());
        return (head, start, ranges, Some(label));
    }
    (raw, None, Vec::new(), None)
}

fn parse_hash_line_fragment(
    frag: &str,
) -> (Option<usize>, Vec<RangeInclusive<usize>>, Option<String>) {
    if let Some((ranges, label)) = parse_line_spec_ranges(frag) {
        let start = ranges.first().map(|r| *r.start());
        (start, ranges, Some(label))
    } else {
        (None, Vec::new(), None)
    }
}

fn looks_like_plausible_path(path_part: &str) -> bool {
    if path_part.is_empty()
        || path_part.len() > 512
        || path_part.chars().any(char::is_whitespace)
        || path_part.contains("://")
        || path_part.contains("..")
        || path_part.contains('\0')
        || path_part.contains('`')
        || path_part.contains('[')
        || path_part.contains(']')
    {
        return false;
    }
    if path_part.contains('/') {
        return true;
    }
    if let Some((_, ext)) = path_part.rsplit_once('.') {
        return !ext.is_empty()
            && ext.len() <= 10
            && ext.chars().all(|c| c.is_ascii_alphanumeric());
    }
    false
}

fn is_safe_relative_path(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn resolve_candidate_path(
    raw_token: &str,
    root_path: Option<&Path>,
    canon_root: Option<&Path>,
    workspace_files: &[String],
) -> Option<WorkspacePathTarget> {
    let trimmed = raw_token.trim();
    let (path_part, line, line_ranges, line_label) = split_optional_line_suffix(trimmed);
    if !looks_like_plausible_path(path_part) {
        return None;
    }

    // 1. Real filesystem verification inside workspace root (zero false positives)
    if let (Some(root), Some(c_root)) = (root_path, canon_root) {
        let candidate_abs: Option<PathBuf> = if path_part.starts_with('/') {
            let p = Path::new(path_part);
            Some(p.to_path_buf())
        } else {
            let rel_clean = path_part.trim_start_matches("./").trim_end_matches('/');
            if rel_clean.is_empty() || !is_safe_relative_path(rel_clean) {
                None
            } else {
                Some(root.join(rel_clean))
            }
        };

        if let Some(abs) = candidate_abs
            && let Ok(meta) = std::fs::metadata(&abs)
            && let Ok(canon_target) = abs.canonicalize()
            && canon_target.starts_with(c_root)
            && let Ok(rel) = canon_target.strip_prefix(c_root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !rel_str.is_empty() {
                if meta.is_dir() {
                    return Some(WorkspacePathTarget::Directory { rel_dir: rel_str });
                }
                if meta.is_file() {
                    return Some(WorkspacePathTarget::File {
                        rel_path: rel_str,
                        line,
                        line_ranges,
                        line_label,
                    });
                }
            }
        }
    }

    // 2. Virtual / remote workspace index fallback (exact path, unique basename, or directory)
    if !workspace_files.is_empty() && !path_part.starts_with('/') {
        let norm = path_part.trim_start_matches("./").trim_end_matches('/');
        if is_safe_relative_path(norm) {
            if workspace_files.iter().any(|f| f == norm) {
                return Some(WorkspacePathTarget::File {
                    rel_path: norm.to_owned(),
                    line,
                    line_ranges,
                    line_label,
                });
            }
            if !norm.contains('/') {
                let suffix = format!("/{norm}");
                let mut matched = workspace_files
                    .iter()
                    .filter(|f| f.ends_with(&suffix));
                if let Some(first) = matched.next()
                    && matched.next().is_none()
                {
                    return Some(WorkspacePathTarget::File {
                        rel_path: first.clone(),
                        line,
                        line_ranges,
                        line_label,
                    });
                }
            }
            let dir_prefix = format!("{norm}/");
            if workspace_files.iter().any(|f| f.starts_with(&dir_prefix)) {
                return Some(WorkspacePathTarget::Directory {
                    rel_dir: norm.to_owned(),
                });
            }
        }
    }

    None
}

/// Folds a workspace-relative path to its concise single filename (or `dir/`), preserving
/// optional `:line` / `:start-end` suffix just like Codex.
#[must_use]
pub(crate) fn fold_path_display_label(
    rel_path: &str,
    is_dir: bool,
    line_label: Option<&str>,
) -> String {
    let clean = rel_path.trim_end_matches('/');
    let base = clean.rsplit('/').next().unwrap_or(clean);
    if is_dir {
        format!("{base}/")
    } else if let Some(line) = line_label.filter(|s| !s.is_empty()) {
        format!("{base}:{line}")
    } else {
        base.to_owned()
    }
}

/// Rewrites inline code spans containing verified workspace file or directory paths into
/// clickable folded Markdown links (`qioqio-file://` / `qioqio-dir://`).
#[must_use]
pub(crate) fn rewrite_markdown_path_links(
    markdown: &str,
    project_root: Option<&str>,
    workspace_files: &[String],
) -> String {
    if !markdown.contains('`') || (project_root.is_none() && workspace_files.is_empty()) {
        return markdown.to_owned();
    }
    let root_path = project_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    let canon_root = root_path.and_then(|p| p.canonicalize().ok());
    if canon_root.is_none() && workspace_files.is_empty() {
        return markdown.to_owned();
    }

    let bytes = markdown.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    let mut bracket_depth = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'[' && (i == 0 || bytes[i - 1] != b'\\') {
            bracket_depth += 1;
            out.push('[');
            i += 1;
            continue;
        }
        if b == b']' && (i == 0 || bytes[i - 1] != b'\\') {
            bracket_depth = bracket_depth.saturating_sub(1);
            out.push(']');
            i += 1;
            continue;
        }
        if b == b'`' {
            let tick_start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let tick_count = i - tick_start;
            // Only rewrite single-backtick inline spans outside existing `[...]` link labels.
            if tick_count == 1
                && bracket_depth == 0
                && let Some(rel_close) = markdown[i..].find('`')
            {
                let close = i + rel_close;
                // Guard against adjacent multi-backtick fences.
                let next_is_tick = close + 1 < len && bytes[close + 1] == b'`';
                if !next_is_tick
                    && let Some(target) = resolve_candidate_path(
                        &markdown[i..close],
                        root_path,
                        canon_root.as_deref(),
                        workspace_files,
                    )
                {
                    match target {
                        WorkspacePathTarget::File {
                            rel_path,
                            line_label,
                            ..
                        } => {
                            let label =
                                fold_path_display_label(&rel_path, false, line_label.as_deref());
                            let encoded = percent_encode_uri_path(&rel_path);
                            let icon_key = crate::ui::file_icons::file_icon_kind_for_path(&rel_path)
                                .key();
                            let icon_scheme = crate::ui::file_icons::QIOQIO_ICON_SCHEME;
                            if let Some(ref ll) = line_label {
                                out.push_str(&format!(
                                    "[![]({icon_scheme}{icon_key}){label}]({QIOQIO_FILE_SCHEME}{encoded}#L{ll})"
                                ));
                            } else {
                                out.push_str(&format!(
                                    "[![]({icon_scheme}{icon_key}){label}]({QIOQIO_FILE_SCHEME}{encoded})"
                                ));
                            }
                        }
                        WorkspacePathTarget::Directory { rel_dir } => {
                            let label = fold_path_display_label(&rel_dir, true, None);
                            let encoded = percent_encode_uri_path(&rel_dir);
                            let icon_scheme = crate::ui::file_icons::QIOQIO_ICON_SCHEME;
                            out.push_str(&format!(
                                "[![]({icon_scheme}dir){label}]({QIOQIO_DIR_SCHEME}{encoded})"
                            ));
                        }
                    }
                    i = close + 1;
                    continue;
                }
            }
            out.push_str(&markdown[tick_start..i]);
            continue;
        }
        let ch = markdown[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Parses an internal `qioqio-file://`, `qioqio-dir://`, or workspace-local `file://` /
/// relative Markdown link URL into a structured [`WorkspacePathTarget`].
#[must_use]
pub(crate) fn parse_workspace_link_url(
    url: &str,
    project_root: Option<&str>,
    workspace_files: &[String],
) -> Option<WorkspacePathTarget> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix(QIOQIO_FILE_SCHEME) {
        let (encoded, frag) = match rest.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (rest, None),
        };
        let rel_path = percent_decode_uri_path(encoded);
        if !is_safe_relative_path(&rel_path) {
            return None;
        }
        let (line, line_ranges, line_label) = frag
            .map(parse_hash_line_fragment)
            .unwrap_or((None, Vec::new(), None));
        return Some(WorkspacePathTarget::File {
            rel_path,
            line,
            line_ranges,
            line_label,
        });
    }
    if let Some(rest) = trimmed.strip_prefix(QIOQIO_DIR_SCHEME) {
        let rel_dir = percent_decode_uri_path(rest).trim_end_matches('/').to_owned();
        if !is_safe_relative_path(&rel_dir) {
            return None;
        }
        return Some(WorkspacePathTarget::Directory { rel_dir });
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let (raw_path, frag) = match rest.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (rest, None),
        };
        let decoded = percent_decode_uri_path(raw_path);
        let root_path = project_root.map(Path::new);
        let canon_root = root_path.and_then(|p| p.canonicalize().ok());
        let mut resolved =
            resolve_candidate_path(&decoded, root_path, canon_root.as_deref(), workspace_files)?;
        if let WorkspacePathTarget::File {
            ref mut line,
            ref mut line_ranges,
            ref mut line_label,
            ..
        } = resolved
            && line.is_none()
            && let Some(f) = frag
        {
            let (l, lr, ll) = parse_hash_line_fragment(f);
            *line = l;
            *line_ranges = lr;
            *line_label = ll;
        }
        return Some(resolved);
    }
    if !trimmed.contains("://") && !trimmed.starts_with('#') && !trimmed.starts_with("mailto:") {
        let root_path = project_root.map(Path::new);
        let canon_root = root_path.and_then(|p| p.canonicalize().ok());
        return resolve_candidate_path(trimmed, root_path, canon_root.as_deref(), workspace_files);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn folds_real_workspace_files_and_dirs_while_ignoring_non_path_code() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let audit_dir = tmp.path().join("audit_0xEE030ec6");
        fs::create_dir_all(audit_dir.join("src/contracts")).unwrap();
        fs::write(audit_dir.join("AUDIT_REPORT.md"), "# Report\n").unwrap();
        fs::write(audit_dir.join("metadata.json"), "{}").unwrap();
        fs::write(audit_dir.join("src/contracts/SwapCall.sol"), "pragma solidity ^0.8.20;\n").unwrap();

        let root = tmp.path().to_str().unwrap();
        let md = "源码 `audit_0xEE030ec6/src/`，报告 `audit_0xEE030ec6/AUDIT_REPORT.md`，定位 `audit_0xEE030ec6/src/contracts/SwapCall.sol:148-160`，跳过 `remoteSwap/remoteCall` 与 `isProxy: false`。";
        let rewritten = rewrite_markdown_path_links(md, Some(root), &[]);

        assert!(rewritten.contains("[![](qioqio-icon://dir)src/](qioqio-dir://audit_0xEE030ec6/src)"));
        assert!(rewritten.contains("[![](qioqio-icon://md)AUDIT_REPORT.md](qioqio-file://audit_0xEE030ec6/AUDIT_REPORT.md)"));
        assert!(rewritten.contains(
            "[![](qioqio-icon://sol)SwapCall.sol:148-160](qioqio-file://audit_0xEE030ec6/src/contracts/SwapCall.sol#L148-160)"
        ));
        assert!(rewritten.contains("`remoteSwap/remoteCall`"));
        assert!(rewritten.contains("`isProxy: false`"));
    }

    #[test]
    fn parses_file_dir_and_line_links_roundtrip() {
        assert_eq!(
            parse_workspace_link_url(
                "qioqio-file://audit/SwapCall.sol#L148-160",
                None,
                &[]
            ),
            Some(WorkspacePathTarget::File {
                rel_path: "audit/SwapCall.sol".into(),
                line: Some(148),
                line_ranges: vec![std::ops::RangeInclusive::new(148, 160)],
                line_label: Some("148-160".into()),
            })
        );
        assert_eq!(
            parse_workspace_link_url(
                "qioqio-file://audit/FeeManager.sol#L59,71",
                None,
                &[]
            ),
            Some(WorkspacePathTarget::File {
                rel_path: "audit/FeeManager.sol".into(),
                line: Some(59),
                line_ranges: vec![59..=59, 71..=71],
                line_label: Some("59,71".into()),
            })
        );
        assert_eq!(
            parse_workspace_link_url("qioqio-dir://audit/src", None, &[]),
            Some(WorkspacePathTarget::Directory {
                rel_dir: "audit/src".into(),
            })
        );
    }

    #[test]
    fn folds_comma_separated_line_references() {
        let files = vec!["src/FeeManager.sol".to_owned()];
        let md = "检查 `FeeManager.sol:59,71` 与 `FeeManager.sol:148-153`。";
        let out = rewrite_markdown_path_links(md, None, &files);
        assert!(out.contains("[![](qioqio-icon://sol)FeeManager.sol:59,71](qioqio-file://src/FeeManager.sol#L59,71)"));
        assert!(out.contains("[![](qioqio-icon://sol)FeeManager.sol:148-153](qioqio-file://src/FeeManager.sol#L148-153)"));
    }

    #[test]
    fn does_not_double_wrap_code_already_inside_markdown_link() {
        let files = vec!["crates/core/src/engine.rs".to_owned()];
        let md = "See [`crates/core/src/engine.rs`](https://example.com) and `crates/core/src/engine.rs`.";
        let out = rewrite_markdown_path_links(md, None, &files);
        assert!(out.contains("[`crates/core/src/engine.rs`](https://example.com)"));
        assert!(out.contains("and [![](qioqio-icon://rs)engine.rs](qioqio-file://crates/core/src/engine.rs)."));
    }
}
