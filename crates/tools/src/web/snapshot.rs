//! Session-isolated research storage under `<work_dir>/.qioqio/research/<session_id>/`:
//! lossless UTF-8 Markdown source snapshots, sidecar metadata JSON, `search_log.jsonl`,
//! registrable-domain `independence_key` extraction, and 1-based line-window pagination.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::{ToolError, ToolsResult};

const MAX_SESSION_ID_LEN: usize = 96;
const MAX_SLUG_LEN: usize = 48;

/// Common two-label public suffixes for registrable-domain `independence_key` extraction.
const TWO_LABEL_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "net.uk", "me.uk", "co.jp", "ne.jp", "or.jp", "go.jp",
    "ac.jp", "ed.jp", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "ac.cn", "com.au",
    "net.au", "org.au", "edu.au", "gov.au", "com.br", "org.br", "gov.br", "edu.br", "com.tw",
    "org.tw", "edu.tw", "gov.tw", "com.hk", "edu.hk", "gov.hk", "com.sg", "edu.sg", "gov.sg",
    "co.kr", "or.kr", "go.kr", "ac.kr", "co.in", "org.in", "gov.in", "ac.in", "co.nz", "org.nz",
    "govt.nz", "co.za", "org.za", "gov.za", "com.mx", "org.mx", "gob.mx", "com.tr", "org.tr",
    "gov.tr", "edu.tr", "co.il", "org.il", "ac.il", "gov.il", "com.my", "edu.my", "gov.my",
    "co.id", "or.id", "go.id", "ac.id", "com.ar", "com.pl", "com.ua", "com.vn", "co.th",
];

/// Heading anchor inside a persisted Markdown source snapshot (1-based line index).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingAnchor {
    pub level: u8,
    pub title: String,
    pub line: usize,
}

/// Sidecar `.meta.json` persisted alongside every Markdown source snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSnapshotMeta {
    pub source_id: String,
    pub requested_url: String,
    pub final_url: String,
    pub independence_key: String,
    pub sha256: String,
    pub byte_len: usize,
    pub line_count: usize,
    pub title: String,
    pub fetched_at_utc: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_focus: Option<String>,
    #[serde(default)]
    pub headings: Vec<HeadingAnchor>,
}

/// Result of writing or loading a persisted snapshot.
#[derive(Clone, Debug)]
pub struct PersistedSnapshot {
    pub meta: SourceSnapshotMeta,
    pub markdown_path: PathBuf,
    pub meta_path: PathBuf,
    pub markdown: String,
}

/// Single JSONL record appended to `<work_dir>/.qioqio/research/<session_id>/search_log.jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchLogEntry {
    pub timestamp_utc: String,
    pub provider: String,
    pub query: String,
    pub ori_question: Option<String>,
    pub hit_count: usize,
    pub urls: Vec<String>,
}

/// Sanitizes an arbitrary session ID into a safe single path component (`[A-Za-z0-9._-]`),
/// blocking empty strings, `.` / `..` traversal segments, and path separators.
pub fn sanitize_session_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SESSION_ID_LEN));
    let mut prev_sep = false;
    for ch in raw.chars() {
        if out.len() >= MAX_SESSION_ID_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_sep = false;
        } else if ch == '.' && !prev_sep && !out.is_empty() && !out.ends_with('.') {
            out.push('.');
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    let cleaned = out.trim_matches(['_', '.', '-']);
    if cleaned.is_empty() || cleaned.contains("..") {
        "default".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Returns `<work_dir>/.qioqio/research/<sanitized_session_id>`.
pub fn session_research_dir(work_dir: &Path, session_id: &str) -> PathBuf {
    work_dir
        .join(".qioqio")
        .join("research")
        .join(sanitize_session_id(session_id))
}

/// Returns `<work_dir>/.qioqio/research/<sanitized_session_id>/sources`.
pub fn session_sources_dir(work_dir: &Path, session_id: &str) -> PathBuf {
    session_research_dir(work_dir, session_id).join("sources")
}

/// Extracts a normalized registrable-domain `independence_key` from a URL for source
/// deduplication and syndication detection (e.g. `https://docs.rs/crate` -> `"docs.rs"`,
/// `https://news.bbc.co.uk/article` -> `"bbc.co.uk"`).
pub fn extract_independence_key(url_str: &str) -> String {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return "unknown".to_owned();
    };
    let Some(host_raw) = parsed.host_str() else {
        return "unknown".to_owned();
    };
    let host = host_raw
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return "unknown".to_owned();
    }
    if host.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return host;
    }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if TWO_LABEL_PUBLIC_SUFFIXES.contains(&last_two.as_str()) && labels.len() >= 3 {
        format!("{}.{last_two}", labels[labels.len() - 3])
    } else {
        last_two
    }
}

/// Builds a path-traversal-proof lowercase ASCII slug derived from a URL or title.
pub fn slugify_url(url_str: &str, max_len: usize) -> String {
    let candidate = Url::parse(url_str.trim())
        .ok()
        .map(|u| {
            let host = u.host_str().unwrap_or("");
            let path = u.path().trim_matches('/');
            if path.is_empty() {
                host.to_owned()
            } else {
                format!("{host}-{path}")
            }
        })
        .unwrap_or_else(|| url_str.to_owned());

    let mut slug = String::with_capacity(max_len);
    let mut prev_dash = false;
    for ch in candidate.chars() {
        if slug.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let cleaned = slug.trim_matches('-');
    if cleaned.is_empty() {
        "source".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Extracts 1-based ATX Markdown headings (`#`..`######`) from rendered Markdown text.
pub fn collect_markdown_headings(markdown: &str) -> Vec<HeadingAnchor> {
    let mut headings = Vec::new();
    let mut in_fence = false;
    for (idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let title = rest.trim().trim_end_matches('#').trim();
                if !title.is_empty() {
                    headings.push(HeadingAnchor {
                        level: hashes as u8,
                        title: title.to_owned(),
                        line: idx + 1,
                    });
                }
            }
        }
    }
    headings
}

/// Persists a lossless UTF-8 Markdown snapshot and its `.meta.json` sidecar under
/// `<work_dir>/.qioqio/research/<sanitized_session_id>/sources/`.
#[allow(clippy::too_many_arguments)]
pub fn write_source_snapshot(
    work_dir: &Path,
    session_id: &str,
    requested_url: &str,
    final_url: &str,
    title: &str,
    channel: &str,
    markdown: &str,
    headings_override: Option<Vec<HeadingAnchor>>,
) -> ToolsResult<PersistedSnapshot> {
    write_source_snapshot_with_focus(
        work_dir,
        session_id,
        requested_url,
        final_url,
        title,
        channel,
        markdown,
        headings_override,
        None,
    )
}

/// Like [`write_source_snapshot`], isolating snapshots captured with a non-empty `extract_focus`
/// into a distinct cache key so focused extractions never overwrite or shadow full-page snapshots.
#[allow(clippy::too_many_arguments)]
pub fn write_source_snapshot_with_focus(
    work_dir: &Path,
    session_id: &str,
    requested_url: &str,
    final_url: &str,
    title: &str,
    channel: &str,
    markdown: &str,
    headings_override: Option<Vec<HeadingAnchor>>,
    extract_focus: Option<&str>,
) -> ToolsResult<PersistedSnapshot> {
    let sources_dir = session_sources_dir(work_dir, session_id);
    fs::create_dir_all(&sources_dir)?;
    let canon_sources = fs::canonicalize(&sources_dir)?;

    let norm_focus = extract_focus
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let hash_input = match norm_focus.as_deref() {
        Some(focus) => format!("{final_url}\0focus={focus}"),
        None => final_url.to_owned(),
    };
    let hash_full = sha256_hex(hash_input.as_bytes());
    let short_hash = &hash_full[..12];
    let slug = slugify_url(final_url, MAX_SLUG_LEN);
    let stem = format!("{short_hash}_{slug}");

    let md_path = canon_sources.join(format!("{stem}.md"));
    let meta_path = canon_sources.join(format!("{stem}.meta.json"));

    // Defense-in-depth containment check against any path traversal.
    if md_path.parent() != Some(canon_sources.as_path())
        || meta_path.parent() != Some(canon_sources.as_path())
    {
        return Err(ToolError::PathTraversal {
            tool: "web_snapshot".to_owned(),
            path: md_path,
            reason: "snapshot path escaped session sources directory".to_owned(),
        });
    }

    let content_sha256 = sha256_hex(markdown.as_bytes());
    let line_count = markdown.lines().count();
    let headings = headings_override.unwrap_or_else(|| collect_markdown_headings(markdown));

    let meta = SourceSnapshotMeta {
        source_id: short_hash.to_owned(),
        requested_url: requested_url.to_owned(),
        final_url: final_url.to_owned(),
        independence_key: extract_independence_key(final_url),
        sha256: content_sha256,
        byte_len: markdown.len(),
        line_count,
        title: title.trim().to_owned(),
        fetched_at_utc: Utc::now().to_rfc3339(),
        channel: channel.to_owned(),
        extract_focus: norm_focus,
        headings,
    };

    fs::write(&md_path, markdown.as_bytes())?;
    let meta_json = serde_json::to_string_pretty(&meta)?;
    fs::write(&meta_path, meta_json.as_bytes())?;

    Ok(PersistedSnapshot {
        meta,
        markdown_path: md_path,
        meta_path,
        markdown: markdown.to_owned(),
    })
}

/// Looks up a previously persisted full-page snapshot in
/// `<work_dir>/.qioqio/research/<session_id>/sources/` matching `url`.
pub fn find_cached_snapshot_by_url(
    work_dir: &Path,
    session_id: &str,
    url: &str,
) -> Option<PersistedSnapshot> {
    find_cached_snapshot_by_url_and_focus(work_dir, session_id, url, None)
}

/// Looks up a previously persisted snapshot matching `url` and exact `extract_focus` variant.
pub fn find_cached_snapshot_by_url_and_focus(
    work_dir: &Path,
    session_id: &str,
    url: &str,
    extract_focus: Option<&str>,
) -> Option<PersistedSnapshot> {
    let sources_dir = session_sources_dir(work_dir, session_id);
    if !sources_dir.is_dir() {
        return None;
    }
    let needle = url.trim();
    let wanted_focus = extract_focus.map(str::trim).filter(|s| !s.is_empty());
    let entries = fs::read_dir(&sources_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.ends_with(".meta.json") {
            continue;
        }
        let Ok(raw_meta) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<SourceSnapshotMeta>(&raw_meta) else {
            continue;
        };
        let meta_focus = meta
            .extract_focus
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if (meta.requested_url == needle || meta.final_url == needle) && meta_focus == wanted_focus
        {
            let md_name = fname.trim_end_matches(".meta.json");
            let md_path = sources_dir.join(format!("{md_name}.md"));
            if let Ok(markdown) = fs::read_to_string(&md_path) {
                let canon_md = fs::canonicalize(&md_path).unwrap_or(md_path);
                let canon_meta = fs::canonicalize(&path).unwrap_or(path);
                return Some(PersistedSnapshot {
                    meta,
                    markdown_path: canon_md,
                    meta_path: canon_meta,
                    markdown,
                });
            }
        }
    }
    None
}

/// Appends a JSONL record to `<work_dir>/.qioqio/research/<session_id>/search_log.jsonl`.
pub fn append_search_log(
    work_dir: &Path,
    session_id: &str,
    entry: &SearchLogEntry,
) -> ToolsResult<PathBuf> {
    let research_dir = session_research_dir(work_dir, session_id);
    fs::create_dir_all(&research_dir)?;
    let log_path = research_dir.join("search_log.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let line = serde_json::to_string(entry)?;
    writeln!(file, "{line}")?;
    Ok(log_path)
}

/// Formats a 1-based line-numbered window `[start_line..=end_line]` capped at `max_chars`
/// without splitting UTF-8 codepoints. Returns `(rendered, shown_start, shown_end, total_lines)`.
pub fn read_numbered_window(
    markdown: &str,
    start_line: usize,
    end_line: Option<usize>,
    max_chars: usize,
) -> (String, usize, usize, usize) {
    let lines: Vec<&str> = markdown.lines().collect();
    let total = lines.len();
    if total == 0 {
        return (String::new(), 0, 0, 0);
    }
    let start = start_line.max(1).min(total);
    let end = end_line.unwrap_or(total).max(start).min(total);
    let budget = max_chars.max(256);

    let mut out = String::new();
    let mut last_shown = start.saturating_sub(1);
    let mut used_chars = 0usize;

    for idx in start..=end {
        let line_text = lines[idx - 1];
        let formatted = format!("L{idx}: {line_text}\n");
        let len_chars = formatted.chars().count();
        if used_chars > 0 && used_chars + len_chars > budget {
            break;
        }
        if used_chars == 0 && len_chars > budget {
            let clipped: String = formatted.chars().take(budget).collect();
            out.push_str(&clipped);
            out.push('\n');
            last_shown = idx;
            break;
        }
        out.push_str(&formatted);
        used_chars += len_chars;
        last_shown = idx;
    }

    (out, start, last_shown, total)
}

/// Formats a compact heading outline (`L<line> <hashes> <title>`) capped at `max_items`.
pub fn format_heading_outline(headings: &[HeadingAnchor], max_items: usize) -> String {
    if headings.is_empty() {
        return "(no headings detected)".to_owned();
    }
    let mut out = String::new();
    for h in headings.iter().take(max_items) {
        let hashes = "#".repeat(usize::from(h.level.clamp(1, 6)));
        out.push_str(&format!("- L{}: {hashes} {}\n", h.line, h.title));
    }
    if headings.len() > max_items {
        out.push_str(&format!(
            "- ... ({} more headings)\n",
            headings.len() - max_items
        ));
    }
    out.trim_end().to_owned()
}
