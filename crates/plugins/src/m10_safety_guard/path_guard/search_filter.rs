use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use qioqio_core::{PluginContext, ToolContext, ToolOutput};
use serde_json::{Value, json};

use super::ai_ignore::AiIgnoreRules;
use super::canonicalize::canonicalize_with_nonexistent_tail;
use super::checks::is_canon_ai_ignored;

fn strip_file_uri(raw: &str) -> &str {
    raw.strip_prefix("file://localhost")
        .or_else(|| raw.strip_prefix("file://"))
        .unwrap_or(raw)
}

fn resolve_search_base_dirs(
    tool_ctx: &ToolContext,
    args: &Value,
    canon_wd: Option<&Path>,
    canon_ws: Option<&Path>,
) -> Vec<PathBuf> {
    let mut raw_candidates: Vec<&str> = Vec::new();
    for key in ["path", "file_path", "cwd", "dir", "target"] {
        if let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            raw_candidates.push(strip_file_uri(s));
        }
    }
    if let Some(arr) = args.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                raw_candidates.push(strip_file_uri(s));
            }
        }
    }
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_candidates {
        if raw == "." {
            continue;
        }
        let p = Path::new(raw);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            tool_ctx.work_dir.join(p)
        };
        let Ok(canon) = canonicalize_with_nonexistent_tail(&abs) else {
            continue;
        };
        let inside_scope = canon_wd.is_some_and(|w| canon.starts_with(w))
            || canon_ws.is_some_and(|w| canon.starts_with(w));
        if inside_scope && (canon.is_dir() || !canon.exists()) && seen.insert(canon.clone()) {
            dirs.push(canon);
        }
    }
    dirs
}

pub fn filter_search_output_ai_ignore(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    out: &mut ToolOutput,
) {
    filter_search_output_ai_ignore_with_args(ctx, tool_ctx, tool_name, &Value::Null, out);
}

pub fn filter_search_output_ai_ignore_with_args(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    out: &mut ToolOutput,
) {
    if out.is_error || !matches!(tool_name, "audited_rg" | "ast_grep_wrapper" | "glob" | "ls") {
        return;
    }
    let ai_ignore = AiIgnoreRules::load_from_roots(&[&tool_ctx.work_dir, &ctx.workspace_root]);
    if ai_ignore.is_empty() {
        return;
    }
    let canon_wd = canonicalize_with_nonexistent_tail(&tool_ctx.work_dir).ok();
    let canon_ws = canonicalize_with_nonexistent_tail(&ctx.workspace_root).ok();
    let search_dirs =
        resolve_search_base_dirs(tool_ctx, args, canon_wd.as_deref(), canon_ws.as_deref());
    let wd_base = canon_wd.as_deref().unwrap_or(&tool_ctx.work_dir);
    let ws_base = canon_ws.as_deref().unwrap_or(&ctx.workspace_root);

    let check_candidate = |abs: PathBuf, raw_fallback: &str| -> bool {
        let canon = canonicalize_with_nonexistent_tail(&abs).unwrap_or(abs);
        if let Some(ignored) =
            is_canon_ai_ignored(&ai_ignore, &canon, canon_wd.as_deref(), canon_ws.as_deref())
        {
            return ignored;
        }
        let raw_p = Path::new(raw_fallback);
        !raw_p.is_absolute() && ai_ignore.is_ignored(raw_p)
    };

    let is_raw_ignored = |raw_path: &str| -> bool {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            return check_candidate(p.to_path_buf(), trimmed);
        }
        if !search_dirs.is_empty() {
            let mut matched_existing = false;
            for dir in &search_dirs {
                let cand = dir.join(p);
                if cand.exists() || std::fs::symlink_metadata(&cand).is_ok() {
                    matched_existing = true;
                    if check_candidate(cand, trimmed) {
                        return true;
                    }
                }
            }
            if matched_existing {
                return false;
            }
            for base in [wd_base, ws_base] {
                let cand = base.join(p);
                if cand.exists() || std::fs::symlink_metadata(&cand).is_ok() {
                    matched_existing = true;
                    if check_candidate(cand, trimmed) {
                        return true;
                    }
                }
            }
            if matched_existing {
                return false;
            }
            return search_dirs
                .iter()
                .map(|dir| dir.join(p))
                .chain([wd_base.join(p), ws_base.join(p)])
                .any(|cand| check_candidate(cand, trimmed));
        }
        let cand_wd = wd_base.join(p);
        if cand_wd.exists() || std::fs::symlink_metadata(&cand_wd).is_ok() || ws_base == wd_base {
            check_candidate(cand_wd, trimmed)
        } else {
            let cand_ws = ws_base.join(p);
            if cand_ws.exists() || std::fs::symlink_metadata(&cand_ws).is_ok() {
                check_candidate(cand_ws, trimmed)
            } else {
                check_candidate(cand_wd, trimmed) || check_candidate(cand_ws, trimmed)
            }
        }
    };

    if tool_name == "audited_rg" {
        if out.content.trim() == "No matches found." || out.content.trim().is_empty() {
            return;
        }
        let mode = out
            .metadata
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("files_with_matches");
        let kept: Vec<&str> = out
            .content
            .lines()
            .filter(|line| {
                if line.trim().is_empty() {
                    return false;
                }
                let path_part = match mode {
                    "files_with_matches" => *line,
                    _ => line.split(':').next().unwrap_or(line),
                };
                !is_raw_ignored(path_part)
            })
            .collect();
        if kept.is_empty() {
            out.content = "No matches found.".to_owned();
            if out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(0));
            }
        } else {
            let count = kept.len();
            out.content = kept.join("\n");
            if out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(count));
            }
        }
    } else if tool_name == "ast_grep_wrapper" {
        if out.content.trim() == "No structural AST matches found." || out.content.trim().is_empty()
        {
            return;
        }
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(out.content.trim()) {
            if arr.is_empty() {
                return;
            }
            let kept: Vec<Value> = arr
                .into_iter()
                .filter(|item| {
                    item.get("file")
                        .or_else(|| item.get("path"))
                        .and_then(Value::as_str)
                        .is_none_or(|f| !is_raw_ignored(f))
                })
                .collect();
            if kept.is_empty() {
                out.content = "No structural AST matches found.".to_owned();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(0));
                }
            } else {
                let count = kept.len();
                out.content = serde_json::to_string_pretty(&kept).unwrap_or_default();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(count));
                }
            }
        } else {
            let kept: Vec<&str> = out
                .content
                .lines()
                .filter(|line| {
                    if let Ok(v) = serde_json::from_str::<Value>(line)
                        && let Some(f) = v
                            .get("file")
                            .or_else(|| v.get("path"))
                            .and_then(Value::as_str)
                    {
                        return !is_raw_ignored(f);
                    }
                    let path_part = line.split(':').next().unwrap_or(line);
                    !is_raw_ignored(path_part)
                })
                .collect();
            if kept.is_empty() {
                out.content = "No structural AST matches found.".to_owned();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(0));
                }
            } else {
                out.content = kept.join("\n");
            }
        }
    } else if tool_name == "glob" {
        if out.content.trim() == "No files matched." || out.content.trim().is_empty() {
            return;
        }
        let was_truncated = out
            .metadata
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut kept: Vec<&str> = Vec::new();
        let mut footer: Option<&str> = None;
        for line in out.content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with("[truncated:") {
                footer = Some(line);
                continue;
            }
            if !is_raw_ignored(line) {
                kept.push(line);
            }
        }
        if kept.is_empty() {
            out.content = "No files matched.".to_owned();
            if out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(0));
            }
            if out.metadata.contains_key("shown") {
                out.metadata.insert("shown".to_owned(), json!(0));
            }
            if out.metadata.contains_key("truncated") {
                out.metadata.insert("truncated".to_owned(), json!(false));
            }
        } else {
            let count = kept.len();
            if was_truncated && let Some(foot) = footer {
                kept.push(foot);
            }
            out.content = kept.join("\n");
            if out.metadata.contains_key("shown") {
                out.metadata.insert("shown".to_owned(), json!(count));
            }
            if !was_truncated && out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(count));
            }
        }
    } else if tool_name == "ls" {
        if out.content.trim() == "(empty directory)" || out.content.trim().is_empty() {
            return;
        }
        let was_truncated = out
            .metadata
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut kept: Vec<&str> = Vec::new();
        let mut footer: Option<&str> = None;
        for line in out.content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if line.starts_with("[truncated:") {
                footer = Some(line);
                continue;
            }
            let path_part = line
                .split("  ")
                .next()
                .unwrap_or(line)
                .trim_end_matches('/');
            if !is_raw_ignored(path_part) {
                kept.push(line);
            }
        }
        if kept.is_empty() {
            out.content = "(empty directory)".to_owned();
            if out.metadata.contains_key("entry_count") {
                out.metadata.insert("entry_count".to_owned(), json!(0));
            }
            if out.metadata.contains_key("shown") {
                out.metadata.insert("shown".to_owned(), json!(0));
            }
            if out.metadata.contains_key("truncated") {
                out.metadata.insert("truncated".to_owned(), json!(false));
            }
        } else {
            let count = kept.len();
            if was_truncated && let Some(foot) = footer {
                kept.push(foot);
            }
            out.content = kept.join("\n");
            if out.metadata.contains_key("shown") {
                out.metadata.insert("shown".to_owned(), json!(count));
            }
            if !was_truncated && out.metadata.contains_key("entry_count") {
                out.metadata.insert("entry_count".to_owned(), json!(count));
            }
        }
    }
}
