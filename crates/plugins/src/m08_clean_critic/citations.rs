use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use regex::Regex;

use super::types::{BrokenCitation, CitationRef, CitationVerificationReport};

const MAX_WORKSPACE_INDEX_FILES: usize = 4_096;
const IMMEDIATE_SYMBOL_WINDOW_LINES: usize = 5;
const ENCLOSING_SYMBOL_LOOKBACK_LINES: usize = 120;

fn strip_line_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or(line)
}

fn leading_indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Checks whether `sym` appears in an enclosing block/declaration header above `line_one_based`
/// (bounded lookback). Handles multi-line function/constructor/type declarations and nested blocks
/// without matching completed sibling blocks or preceding statements.
fn symbol_in_enclosing_header(lines: &[&str], line_one_based: usize, sym: &str) -> bool {
    if line_one_based == 0 || line_one_based > lines.len() {
        return false;
    }
    let cited_idx = line_one_based - 1;
    let floor_idx = cited_idx.saturating_sub(ENCLOSING_SYMBOL_LOOKBACK_LINES);

    let cited_code = strip_line_comment(lines[cited_idx]).trim_end();
    let mut depth: i32 = 0;
    let mut min_depth: i32 = 0;
    let mut in_enclosing_header = false;
    let mut saw_brace = false;

    // If the cited line itself ends a multi-line header by opening `{`, walk upward through its header.
    if cited_code.ends_with('{') {
        saw_brace = true;
        depth = -1;
        min_depth = -1;
        in_enclosing_header = true;
    }

    for idx in (floor_idx..cited_idx).rev() {
        let code = strip_line_comment(lines[idx]);
        let mut line_entered_header = false;

        for ch in code.chars().rev() {
            match ch {
                '}' => {
                    saw_brace = true;
                    depth += 1;
                    if depth > min_depth {
                        in_enclosing_header = false;
                    }
                }
                '{' => {
                    saw_brace = true;
                    depth -= 1;
                    if depth < min_depth {
                        min_depth = depth;
                        in_enclosing_header = true;
                        line_entered_header = true;
                    }
                }
                ';' if in_enclosing_header && !line_entered_header => {
                    in_enclosing_header = false;
                }
                _ => {}
            }
        }

        if (in_enclosing_header || line_entered_header) && code.contains(sym) {
            return true;
        }
    }

    // Fallback for indentation-scoped languages (e.g., Python, YAML) when no braces appear nearby.
    if !saw_brace {
        let mut min_indent = leading_indent_width(lines[cited_idx]);
        let mut in_multiline_sig = false;
        for idx in (floor_idx..cited_idx).rev() {
            let line = lines[idx];
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = leading_indent_width(line);
            if in_multiline_sig {
                if line.contains(sym) {
                    return true;
                }
                if trimmed.contains('(') && indent <= min_indent {
                    in_multiline_sig = false;
                    if min_indent == 0 {
                        break;
                    }
                }
                continue;
            }
            if indent < min_indent {
                min_indent = indent;
                if line.contains(sym) {
                    return true;
                }
                if trimmed.starts_with(')') && trimmed.ends_with(':') {
                    in_multiline_sig = true;
                } else if min_indent == 0 {
                    break;
                }
            }
        }
    }

    false
}

fn is_boilerplate_markdown(path_str: &str) -> bool {
    let base = path_str.rsplit('/').next().unwrap_or(path_str);
    base.eq_ignore_ascii_case("SKILL.md")
        || base.eq_ignore_ascii_case("AGENTS.md")
        || base.eq_ignore_ascii_case("README.md")
        || base.eq_ignore_ascii_case("CHANGELOG.md")
        || base.eq_ignore_ascii_case("CONTRIBUTING.md")
        || base.eq_ignore_ascii_case("LICENSE.md")
        || base.eq_ignore_ascii_case("SECURITY.md")
        || base.eq_ignore_ascii_case("CLAUDE.md")
}

fn has_markdown_extension(path_str: &str) -> bool {
    let lower = path_str.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn is_internal_hidden_dir(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| matches!(seg, ".git" | ".qioqio" | "node_modules" | "target" | ".venv"))
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }
    let raw_bytes = std::fs::read(path).ok()?;
    if raw_bytes.is_empty() {
        return None;
    }
    let full = String::from_utf8_lossy(&raw_bytes);
    if full.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !full.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}\n... [truncated]", &full[..end]))
    } else {
        Some(full.into_owned())
    }
}

fn collect_workspace_rel_files(
    dir: &Path,
    canon_root: &Path,
    out: &mut Vec<(String, PathBuf)>,
) {
    if out.len() >= MAX_WORKSPACE_INDEX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_WORKSPACE_INDEX_FILES {
            break;
        }
        if path.is_dir() {
            let skip = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                matches!(
                    n,
                    ".git" | "target" | "node_modules" | ".qioqio" | "dist" | "build" | ".venv"
                )
            });
            if !skip {
                collect_workspace_rel_files(&path, canon_root, out);
            }
        } else if let Ok(canon) = std::fs::canonicalize(&path)
            && let Ok(rel) = canon.strip_prefix(canon_root)
        {
            out.push((rel.to_string_lossy().replace('\\', "/"), canon));
        }
    }
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn resolve_citation_in_workspace(
    work_dir: &Path,
    canon_root: &Path,
    cit_path: &Path,
    direct_resolved: &BTreeSet<PathBuf>,
    ws_files: &mut Option<Vec<(String, PathBuf)>>,
) -> Result<(PathBuf, String), String> {
    let candidate = if cit_path.is_absolute() {
        cit_path.to_path_buf()
    } else {
        work_dir.join(cit_path)
    };

    if let Ok(canon_cand) = std::fs::canonicalize(&candidate) {
        if !canon_cand.starts_with(canon_root) {
            return Err(format!(
                "citation path '{}' escapes workspace root",
                cit_path.display()
            ));
        }
        if !canon_cand.is_file() {
            return Err(format!("citation path '{}' is not a file", cit_path.display()));
        }
        let rel = canon_cand
            .strip_prefix(canon_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| cit_path.to_string_lossy().replace('\\', "/"));
        return Ok((canon_cand, rel));
    }

    if cit_path.is_absolute() || has_parent_dir(cit_path) {
        return Err(format!("file not found on disk: '{}'", cit_path.display()));
    }

    let raw_norm = cit_path.to_string_lossy().replace('\\', "/");
    let suffix = raw_norm.trim_start_matches("./");
    if suffix.is_empty() {
        return Err(format!("file not found on disk: '{}'", cit_path.display()));
    }

    let files = ws_files.get_or_insert_with(|| {
        let mut collected = Vec::new();
        collect_workspace_rel_files(canon_root, canon_root, &mut collected);
        collected
    });
    let slash_suffix = format!("/{suffix}");
    let matches: Vec<&(String, PathBuf)> = files
        .iter()
        .filter(|(rel, _)| rel == suffix || rel.ends_with(&slash_suffix))
        .collect();

    if matches.len() == 1 {
        let (rel, canon) = matches[0];
        return Ok((canon.clone(), rel.clone()));
    }
    if matches.len() > 1 {
        let disambiguated: Vec<&(String, PathBuf)> = matches
            .iter()
            .copied()
            .filter(|(_, canon)| direct_resolved.contains(canon))
            .collect();
        if disambiguated.len() == 1 {
            let (rel, canon) = disambiguated[0];
            return Ok((canon.clone(), rel.clone()));
        }
    }

    Err(format!("file not found on disk: '{}'", cit_path.display()))
}

/// For bare `Name.ext:line` tokens without a `/` directory separator, verify that `ext` is a
/// plausible lowercase file extension rather than an OOP `Type.method:line` reference such as
/// `BurnRouterLib.exchange:436-495` or `BitcoinHelper.checkMerkle:867-894`.
fn is_known_bare_file_extension(path_s: &str) -> bool {
    let Some((_, ext)) = path_s.rsplit_once('.') else {
        return false;
    };
    if ext.is_empty() || ext.bytes().any(|b| !b.is_ascii_lowercase() && !b.is_ascii_digit()) {
        return false;
    }
    matches!(
        ext,
        "rs" | "sol"
            | "vy"
            | "yul"
            | "move"
            | "cairo"
            | "circom"
            | "fe"
            | "huff"
            | "c"
            | "h"
            | "cc"
            | "hh"
            | "cpp"
            | "hpp"
            | "cxx"
            | "hxx"
            | "m"
            | "mm"
            | "s"
            | "asm"
            | "zig"
            | "nim"
            | "v"
            | "d"
            | "ada"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "scala"
            | "groovy"
            | "cs"
            | "fs"
            | "swift"
            | "dart"
            | "py"
            | "pyi"
            | "rb"
            | "php"
            | "pl"
            | "pm"
            | "lua"
            | "r"
            | "jl"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "hs"
            | "ml"
            | "mli"
            | "clj"
            | "cljs"
            | "elm"
            | "lisp"
            | "scm"
            | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "mts"
            | "cts"
            | "tsx"
            | "vue"
            | "svelte"
            | "astro"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "xml"
            | "svg"
            | "xsl"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "bat"
            | "cmd"
            | "awk"
            | "sed"
            | "sql"
            | "graphql"
            | "gql"
            | "proto"
            | "thrift"
            | "avsc"
            | "capnp"
            | "fbs"
            | "wit"
            | "json"
            | "jsonc"
            | "json5"
            | "jsonl"
            | "ndjson"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "properties"
            | "lock"
            | "csv"
            | "tsv"
            | "md"
            | "markdown"
            | "mdx"
            | "rst"
            | "adoc"
            | "txt"
            | "tex"
            | "log"
            | "diff"
            | "patch"
            | "tf"
            | "tfvars"
            | "hcl"
            | "nix"
            | "dhall"
            | "cue"
            | "bzl"
            | "cmake"
            | "mk"
            | "dockerfile"
            | "gradle"
            | "sbt"
            | "cabal"
            | "opam"
    )
}

pub struct CitationVerifier;

impl CitationVerifier {
    pub fn extract_citations(text: &str) -> Vec<CitationRef> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();

        // Require explicit code formatting (`(`sym`)`, `::sym`, or `` `sym` ``) for optional
        // symbol assertions so plain English parenthetical prose such as `` `path:43` (declaration) ``
        // is not mis-parsed as a code symbol. Allow `@` in multi-segment paths for scoped packages
        // (e.g. `@axelar-network/...`, `node_modules/@openzeppelin/...`).
        let re_colon = Regex::new(
            r"`?(?P<path>(?:(?:\.\.?/)+|/)?[A-Za-z0-9_.@-]+(?:/[A-Za-z0-9_.@-]+)+|[A-Za-z0-9_.-]+\.[A-Za-z0-9_]+):(?P<line>\d+)(?:-(?P<end>\d+))?`?(?:\s*(?:\(`(?P<sym1>[A-Za-z_][A-Za-z0-9_:]*)`\)|::(?P<sym2>[A-Za-z_][A-Za-z0-9_:]*)|`(?P<sym3>[A-Za-z_][A-Za-z0-9_:]*)`))?",
        )
        .expect("valid citation regex");

        for cap in re_colon.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            if path_s.starts_with("http") || path_s.contains("://") {
                continue;
            }
            if !path_s.contains('/') && !is_known_bare_file_extension(path_s) {
                continue;
            }
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let symbol = cap
                .name("sym1")
                .or_else(|| cap.name("sym2"))
                .or_else(|| cap.name("sym3"))
                .map(|m| m.as_str().to_owned());
            let key = (path_s.to_owned(), line, end_line, symbol.clone());
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol,
                });
            }
        }

        let re_gh = Regex::new(
            r"(?P<path>(?:\.\.?/)?[A-Za-z0-9_.@/-]+\.[A-Za-z0-9_]+)#L(?P<line>\d+)(?:-L(?P<end>\d+))?",
        )
        .expect("valid github citation regex");

        for cap in re_gh.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            if !path_s.contains('/') && !is_known_bare_file_extension(path_s) {
                continue;
            }
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let key = (path_s.to_owned(), line, end_line, None);
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol: None,
                });
            }
        }

        found
    }

    /// Extracts deduplicated external `http://` and `https://` URLs from Markdown links
    /// (`[label](https://...)`) and bare URLs in order of first appearance.
    pub fn extract_external_urls(text: &str) -> Vec<String> {
        let mut urls = Vec::new();
        let mut seen = BTreeSet::new();

        let re_url = Regex::new(r#"https?://[^\s<>"'`\]\)]+"#).expect("valid url regex");
        // First capture Markdown inline links `[...](https?://...)` preserving balanced parens
        // inside URLs (e.g., `https://en.wikipedia.org/wiki/Rust_(programming_language)`).
        let re_md = Regex::new(r#"\[[^\]]*\]\((?P<url>https?://(?:[^\s()]+|\([^\s()]*\))+)\)"#)
            .expect("valid markdown url regex");

        let mut push_clean = |raw: &str| {
            let cleaned = trim_trailing_url_punctuation(raw);
            if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
                urls.push(cleaned);
            }
        };

        // Scan line-by-line preserving appearance order by merging Markdown link spans and bare URLs.
        let mut spans: Vec<(usize, String)> = Vec::new();
        let mut covered_ranges: Vec<(usize, usize)> = Vec::new();
        for cap in re_md.captures_iter(text) {
            if let Some(m) = cap.name("url") {
                covered_ranges.push((m.start(), m.end()));
                spans.push((m.start(), m.as_str().to_owned()));
            }
        }
        for m in re_url.find_iter(text) {
            let start = m.start();
            let end = m.end();
            let overlaps = covered_ranges
                .iter()
                .any(|&(cs, ce)| start < ce && end > cs);
            if !overlaps {
                spans.push((start, m.as_str().to_owned()));
            }
        }
        spans.sort_by_key(|(pos, _)| *pos);
        for (_, raw) in spans {
            push_clean(&raw);
        }
        urls
    }

    pub fn verify_in_workspace(
        work_dir: &Path,
        citations: &[CitationRef],
        strict_line_symbol_match: bool,
    ) -> CitationVerificationReport {
        let canon_root = std::fs::canonicalize(work_dir);
        let mut broken = Vec::new();
        let mut valid = 0usize;

        let mut direct_resolved = BTreeSet::new();
        if let Ok(root) = &canon_root {
            for cit in citations {
                let candidate = if cit.path.is_absolute() {
                    cit.path.clone()
                } else {
                    work_dir.join(&cit.path)
                };
                if let Ok(canon) = std::fs::canonicalize(&candidate)
                    && canon.starts_with(root)
                    && canon.is_file()
                {
                    direct_resolved.insert(canon);
                }
            }
        }
        let mut ws_files: Option<Vec<(String, PathBuf)>> = None;

        for cit in citations {
            let Ok(root) = &canon_root else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("cannot canonicalize work_dir '{}'", work_dir.display()),
                });
                continue;
            };

            let (canon_cand, _resolved_rel) = match resolve_citation_in_workspace(
                work_dir,
                root,
                &cit.path,
                &direct_resolved,
                &mut ws_files,
            ) {
                Ok(found) => found,
                Err(reason) => {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason,
                    });
                    continue;
                }
            };

            let Ok(bytes) = std::fs::read(&canon_cand) else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("unable to read '{}'", cit.path.display()),
                });
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();

            if let Some(l) = cit.line {
                if l == 0 || l > lines.len() {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line {l} out of range for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
                if let Some(end) = cit.end_line
                    && (end < l || end > lines.len())
                {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line range {l}-{end} invalid for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
            }

            if let Some(sym) = &cit.symbol {
                let sym_found = if let Some(l) = cit.line {
                    let win_start_idx = l.saturating_sub(IMMEDIATE_SYMBOL_WINDOW_LINES + 1);
                    let end_one_based = cit
                        .end_line
                        .unwrap_or(l)
                        .saturating_add(IMMEDIATE_SYMBOL_WINDOW_LINES)
                        .min(lines.len());
                    let window_hit = lines[win_start_idx.min(lines.len())..end_one_based]
                        .iter()
                        .any(|line| line.contains(sym));
                    window_hit
                        || symbol_in_enclosing_header(&lines, l, sym)
                        || (!strict_line_symbol_match && text.contains(sym))
                } else {
                    text.contains(sym)
                };

                if !sym_found {
                    let reason = if let Some(l) = cit.line
                        && strict_line_symbol_match
                        && text.contains(sym)
                    {
                        format!(
                            "symbol '{sym}' not found near or enclosing line {l} in '{}'",
                            cit.path.display()
                        )
                    } else {
                        format!("symbol '{sym}' not found in '{}'", cit.path.display())
                    };
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason,
                    });
                    continue;
                }
            }

            valid += 1;
        }

        CitationVerificationReport {
            total_citations: citations.len(),
            valid_citations: valid,
            all_valid: broken.is_empty(),
            broken_citations: broken,
        }
    }

    /// Loads workspace-contained `.md` / `.markdown` deliverable files explicitly referenced in
    /// `text` so a clean-context critic can grade on-disk reports referenced from a concise reply.
    pub fn load_referenced_markdown_deliverables(
        work_dir: &Path,
        text: &str,
        max_files: usize,
        max_total_bytes: usize,
    ) -> Vec<(String, String)> {
        let Ok(canon_root) = std::fs::canonicalize(work_dir) else {
            return Vec::new();
        };
        let re_md_path = Regex::new(
            r"(?P<path>(?:[A-Za-z0-9_.@-]+/)*[A-Za-z0-9_.-]+\.(?:md|markdown))\b",
        )
        .expect("valid markdown path regex");

        let direct_resolved = BTreeSet::new();
        let mut ws_files: Option<Vec<(String, PathBuf)>> = None;
        let mut seen = BTreeSet::new();
        let mut loaded = Vec::new();
        let mut used_bytes = 0usize;

        for cap in re_md_path.captures_iter(text) {
            if loaded.len() >= max_files || used_bytes >= max_total_bytes {
                break;
            }
            let Some(raw) = cap.name("path").map(|m| m.as_str()) else {
                continue;
            };
            if is_boilerplate_markdown(raw) || raw.starts_with('.') {
                continue;
            }
            let Ok((canon, rel)) = resolve_citation_in_workspace(
                work_dir,
                &canon_root,
                Path::new(raw),
                &direct_resolved,
                &mut ws_files,
            ) else {
                continue;
            };
            if !seen.insert(canon.clone()) {
                continue;
            }
            let remaining = max_total_bytes.saturating_sub(used_bytes);
            let Some(slice) = read_bounded_utf8(&canon, remaining) else {
                continue;
            };
            used_bytes = used_bytes.saturating_add(slice.len());
            loaded.push((rel, slice));
        }

        loaded
    }

    /// Loads workspace-contained `.md` / `.markdown` deliverables from explicit candidate paths
    /// (for example, files written by tool calls in the current session), skipping repository
    /// boilerplate and internal directories while enforcing workspace containment and byte limits.
    pub fn load_markdown_deliverables_from_paths(
        work_dir: &Path,
        candidate_paths: &[String],
        max_files: usize,
        max_total_bytes: usize,
    ) -> Vec<(String, String)> {
        let Ok(canon_root) = std::fs::canonicalize(work_dir) else {
            return Vec::new();
        };
        let direct_resolved = BTreeSet::new();
        let mut ws_files: Option<Vec<(String, PathBuf)>> = None;
        let mut seen = BTreeSet::new();
        let mut loaded = Vec::new();
        let mut used_bytes = 0usize;

        for raw in candidate_paths {
            if loaded.len() >= max_files || used_bytes >= max_total_bytes {
                break;
            }
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || !has_markdown_extension(trimmed)
                || is_boilerplate_markdown(trimmed)
            {
                continue;
            }
            let Ok((canon, rel)) = resolve_citation_in_workspace(
                work_dir,
                &canon_root,
                Path::new(trimmed),
                &direct_resolved,
                &mut ws_files,
            ) else {
                continue;
            };
            if is_internal_hidden_dir(&rel) || !seen.insert(canon.clone()) {
                continue;
            }
            let remaining = max_total_bytes.saturating_sub(used_bytes);
            let Some(slice) = read_bounded_utf8(&canon, remaining) else {
                continue;
            };
            used_bytes = used_bytes.saturating_add(slice.len());
            loaded.push((rel, slice));
        }

        loaded
    }

    /// Loads a unique top-level non-hidden, non-boilerplate `.md` / `.markdown` deliverable from
    /// `work_dir` if exactly one exists. Returns `None` when zero or multiple candidates exist so
    /// unrelated repository documentation is never chosen arbitrarily.
    pub fn find_unique_top_level_markdown_deliverable(
        work_dir: &Path,
        max_bytes: usize,
    ) -> Option<(String, String)> {
        let canon_root = std::fs::canonicalize(work_dir).ok()?;
        let entries = std::fs::read_dir(&canon_root).ok()?;
        let mut candidates = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.')
                || !has_markdown_extension(name)
                || is_boilerplate_markdown(name)
            {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canon.starts_with(&canon_root) || !canon.is_file() {
                continue;
            }
            if let Ok(rel) = canon.strip_prefix(&canon_root) {
                candidates.push((rel.to_string_lossy().replace('\\', "/"), canon));
            }
        }
        if candidates.len() != 1 {
            return None;
        }
        let (rel, canon) = candidates.into_iter().next()?;
        let content = read_bounded_utf8(&canon, max_bytes)?;
        Some((rel, content))
    }

    /// Reads bounded real source snippets from disk for valid `path:line[-end]` citations so a
    /// tool-less clean-context critic can verify claims directly against workspace evidence.
    pub fn hydrate_verified_excerpts(
        work_dir: &Path,
        text: &str,
        max_excerpts: usize,
        max_total_bytes: usize,
    ) -> Vec<String> {
        let Ok(canon_root) = std::fs::canonicalize(work_dir) else {
            return Vec::new();
        };
        let citations = Self::extract_citations(text);
        if citations.is_empty() {
            return Vec::new();
        }
        let mut direct_resolved = BTreeSet::new();
        for cit in &citations {
            let candidate = if cit.path.is_absolute() {
                cit.path.clone()
            } else {
                work_dir.join(&cit.path)
            };
            if let Ok(canon) = std::fs::canonicalize(&candidate)
                && canon.starts_with(&canon_root)
                && canon.is_file()
            {
                direct_resolved.insert(canon);
            }
        }
        let mut ws_files: Option<Vec<(String, PathBuf)>> = None;
        let mut seen_ranges = BTreeSet::new();
        let mut excerpts = Vec::new();
        let mut used_bytes = 0usize;

        for cit in &citations {
            if excerpts.len() >= max_excerpts || used_bytes >= max_total_bytes {
                break;
            }
            let Some(start_line) = cit.line else {
                continue;
            };
            let Ok((canon, rel)) = resolve_citation_in_workspace(
                work_dir,
                &canon_root,
                &cit.path,
                &direct_resolved,
                &mut ws_files,
            ) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&canon) else {
                continue;
            };
            let content = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = content.lines().collect();
            if start_line == 0 || start_line > lines.len() {
                continue;
            }
            let raw_end = cit.end_line.unwrap_or(start_line);
            if raw_end < start_line || raw_end > lines.len() {
                continue;
            }
            let ctx_start = start_line.saturating_sub(2).max(1);
            let ctx_end = raw_end.saturating_add(2).min(lines.len()).min(ctx_start + 23);
            if !seen_ranges.insert((canon, ctx_start, ctx_end)) {
                continue;
            }
            let mut buf = format!("[Verified Workspace Excerpt: {rel}:{ctx_start}-{ctx_end}]\n");
            for (idx, line) in lines[ctx_start - 1..ctx_end].iter().enumerate() {
                let ln = ctx_start + idx;
                buf.push_str(&format!("{ln}: {line}\n"));
            }
            if used_bytes.saturating_add(buf.len()) > max_total_bytes && !excerpts.is_empty() {
                break;
            }
            used_bytes = used_bytes.saturating_add(buf.len());
            excerpts.push(buf);
        }

        excerpts
    }
}

fn trim_trailing_url_punctuation(raw: &str) -> String {
    let mut s = raw.trim().to_owned();
    while let Some(last) = s.chars().last() {
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '`' | ']' | '}' => true,
            ')' => {
                let opens = s.chars().filter(|&c| c == '(').count();
                let closes = s.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            _ => false,
        };
        if should_strip {
            s.pop();
        } else {
            break;
        }
    }
    s
}
