use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};

use super::{SandboxPathChecker, build_object_schema, resolve_workspace_path};

const DEFAULT_MAX_RESULTS: usize = 200;
const HARD_MAX_RESULTS: usize = 2_000;
const MAX_WALK_DEPTH: usize = 64;
const DEFAULT_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "__pycache__", ".venv"];

fn default_path() -> String {
    ".".to_owned()
}

fn default_max_results() -> usize {
    DEFAULT_MAX_RESULTS
}

#[derive(Debug, Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(default = "default_path", alias = "dir", alias = "cwd")]
    path: String,
    #[serde(default)]
    include_hidden: bool,
    #[serde(default = "default_max_results")]
    max_results: usize,
}

fn build_glob_set(raw_pattern: &str) -> ToolsResult<(GlobSet, bool)> {
    let trimmed = raw_pattern.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ToolError::InvalidInput {
            tool: "glob".to_owned(),
            message: "pattern must be a non-empty valid glob string".to_owned(),
        });
    }
    let normalized = trimmed.replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);

    let mut builder = GlobSetBuilder::new();
    let exact = GlobBuilder::new(normalized)
        .literal_separator(true)
        .build()
        .map_err(|e| ToolError::InvalidInput {
            tool: "glob".to_owned(),
            message: format!("invalid glob pattern '{raw_pattern}': {e}"),
        })?;
    builder.add(exact);

    // Match bare filename globs (e.g. "*.rs", "Cargo.toml") recursively as well as at root.
    if !normalized.contains('/') && !normalized.starts_with("**/") {
        let recursive = GlobBuilder::new(&format!("**/{normalized}"))
            .literal_separator(true)
            .build()
            .map_err(|e| ToolError::InvalidInput {
                tool: "glob".to_owned(),
                message: format!("invalid glob pattern '{raw_pattern}': {e}"),
            })?;
        builder.add(recursive);
    }

    let set = builder.build().map_err(|e| ToolError::InvalidInput {
        tool: "glob".to_owned(),
        message: format!("failed to compile glob pattern '{raw_pattern}': {e}"),
    })?;

    let pattern_mentions_hidden = normalized
        .split('/')
        .any(|seg| seg.starts_with('.') && seg != "." && seg != "..");
    Ok((set, pattern_mentions_hidden))
}

fn should_skip_dir(name: &str, include_hidden: bool, pattern: &str) -> bool {
    if name == ".git" {
        return true;
    }
    if DEFAULT_SKIP_DIRS.contains(&name) && !pattern.contains(name) {
        return true;
    }
    if !include_hidden && name.starts_with('.') {
        return true;
    }
    false
}

fn walk_glob_matches(
    root: &Path,
    matcher: &GlobSet,
    raw_pattern: &str,
    include_hidden: bool,
    checker: &SandboxPathChecker,
) -> Vec<String> {
    let mut matches = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    if let Ok(canon_root) = fs::canonicalize(root) {
        visited_dirs.insert(canon_root);
    }
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            let ft = meta.file_type();
            let Ok(rel_path) = child.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel_path.to_string_lossy().replace('\\', "/");

            if ft.is_symlink() {
                // Only traverse or surface symlinks strictly allowed inside workspace/grants.
                if !checker.is_matched_path_allowed(&rel_str, root) {
                    continue;
                }
                if let Ok(target_meta) = fs::metadata(&child) {
                    if target_meta.is_dir() {
                        if !should_skip_dir(name, include_hidden, raw_pattern)
                            && let Ok(canon) = fs::canonicalize(&child)
                            && visited_dirs.insert(canon)
                        {
                            stack.push((child, depth + 1));
                        }
                    } else if target_meta.is_file()
                        && (include_hidden || !name.starts_with('.'))
                        && matcher.is_match(&rel_str)
                    {
                        matches.push(rel_str);
                    }
                }
                continue;
            }

            if ft.is_dir() {
                if should_skip_dir(name, include_hidden, raw_pattern) {
                    continue;
                }
                if !checker.is_matched_path_allowed(&rel_str, root) {
                    continue;
                }
                if let Ok(canon) = fs::canonicalize(&child)
                    && visited_dirs.insert(canon)
                {
                    stack.push((child, depth + 1));
                }
            } else if ft.is_file() {
                if !include_hidden && name.starts_with('.') {
                    continue;
                }
                if matcher.is_match(&rel_str) && checker.is_matched_path_allowed(&rel_str, root) {
                    matches.push(rel_str);
                }
            }
        }
    }

    matches.sort();
    matches
}

#[derive(Debug, Default)]
pub struct GlobTool;

impl GlobTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "include_hidden",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Include dotfiles and hidden directories (.git is always skipped)."
                    }),
                ),
                (
                    "max_results",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": HARD_MAX_RESULTS,
                        "default": DEFAULT_MAX_RESULTS,
                        "description": "Maximum number of matched file paths to return."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "default": ".",
                        "description": "Starting directory within the workspace."
                    }),
                ),
                (
                    "pattern",
                    json!({
                        "type": "string",
                        "description": "Glob pattern (e.g. '**/*.rs', '*.toml', 'src/**/config*.json')."
                    }),
                ),
            ],
            &["pattern"],
        );
        ToolSpec::new(
            "glob",
            "Find files in the workspace matching a glob pattern (read-only, concurrency-safe, skips .git/target/node_modules and denied paths).",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["fs".to_owned(), "search".to_owned(), "read".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        let parsed: GlobArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "glob".to_owned(),
                message: e.to_string(),
            })?;
        if parsed.max_results == 0 || parsed.max_results > HARD_MAX_RESULTS {
            return Err(ToolError::InvalidInput {
                tool: "glob".to_owned(),
                message: format!("max_results must be within 1..={HARD_MAX_RESULTS}"),
            }
            .into());
        }

        let (matcher, pattern_mentions_hidden) = build_glob_set(&parsed.pattern)?;
        let resolved = resolve_workspace_path("glob", &parsed.path, ctx, false, false)?;
        if !fs::metadata(&resolved)?.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "glob".to_owned(),
                message: format!("'{}' is not a directory", parsed.path),
            }
            .into());
        }

        let checker = SandboxPathChecker::new("glob", ctx)?;
        let include_hidden = parsed.include_hidden || pattern_mentions_hidden;
        let matches = walk_glob_matches(&resolved, &matcher, &parsed.pattern, include_hidden, &checker);

        let total = matches.len();
        if total == 0 {
            return Ok(ToolOutput::ok("No files matched.")
                .with_metadata("match_count", json!(0))
                .with_metadata("shown", json!(0))
                .with_metadata("truncated", json!(false)));
        }

        let truncated = total > parsed.max_results;
        let shown: Vec<&str> = matches
            .iter()
            .take(parsed.max_results)
            .map(String::as_str)
            .collect();
        let mut body = shown.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n[truncated: showing {} of {total} matches]",
                shown.len()
            ));
        }

        Ok(ToolOutput::ok(body)
            .with_metadata("match_count", json!(total))
            .with_metadata("shown", json!(shown.len()))
            .with_metadata("truncated", json!(truncated)))
    }
}
