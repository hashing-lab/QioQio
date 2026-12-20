use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;

use super::{SandboxPathChecker, build_object_schema, resolve_workspace_path};

const DEFAULT_DEPTH: usize = 1;
const MAX_DEPTH: usize = 4;
const DEFAULT_MAX_ENTRIES: usize = 200;
const HARD_MAX_ENTRIES: usize = 1_000;
const DEFAULT_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "__pycache__", ".venv"];

fn default_path() -> String {
    ".".to_owned()
}

fn default_depth() -> usize {
    DEFAULT_DEPTH
}

fn default_max_entries() -> usize {
    DEFAULT_MAX_ENTRIES
}

#[derive(Debug, Deserialize)]
struct LsArgs {
    #[serde(default = "default_path", alias = "dir", alias = "cwd")]
    path: String,
    #[serde(default = "default_depth")]
    depth: usize,
    #[serde(default)]
    include_hidden: bool,
    #[serde(default = "default_max_entries")]
    max_entries: usize,
}

#[derive(Debug, Clone)]
struct LsEntry {
    rel_display: String,
    detail: String,
}

struct LsWalk<'a> {
    root: &'a Path,
    max_depth: usize,
    include_hidden: bool,
    checker: &'a SandboxPathChecker,
    visited_dirs: HashSet<PathBuf>,
    out: Vec<LsEntry>,
}

impl<'a> LsWalk<'a> {
    fn collect(&mut self, dir: &Path, current_depth: usize) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();

        let mut dirs_here = Vec::new();
        let mut files_here = Vec::new();

        for child in children {
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !self.include_hidden && name.starts_with('.') {
                continue;
            }
            if current_depth > 1 && DEFAULT_SKIP_DIRS.contains(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            let Ok(rel_path) = child.strip_prefix(self.root) else {
                continue;
            };
            let rel_str = rel_path.to_string_lossy().replace('\\', "/");
            if !self.checker.is_matched_path_allowed(&rel_str, self.root) {
                continue;
            }

            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = fs::read_link(&child)
                    .map(|t| t.display().to_string())
                    .unwrap_or_else(|_| "?".to_owned());
                let is_dir = fs::metadata(&child).is_ok_and(|m| m.is_dir());
                let rel_display = if is_dir {
                    format!("{rel_str}/")
                } else {
                    rel_str.clone()
                };
                let entry = LsEntry {
                    rel_display,
                    detail: format!("-> {target} [symlink]"),
                };
                if is_dir {
                    dirs_here.push((child, entry));
                } else {
                    files_here.push(entry);
                }
            } else if ft.is_dir() {
                let entry = LsEntry {
                    rel_display: format!("{rel_str}/"),
                    detail: "[dir]".to_owned(),
                };
                dirs_here.push((child, entry));
            } else {
                files_here.push(LsEntry {
                    rel_display: rel_str,
                    detail: format!("({} B)", meta.len()),
                });
            }
        }

        for (child_path, entry) in dirs_here {
            let skip_recurse = child_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| DEFAULT_SKIP_DIRS.contains(&n));
            self.out.push(entry);
            if current_depth < self.max_depth
                && !skip_recurse
                && let Ok(canon) = fs::canonicalize(&child_path)
                && self.visited_dirs.insert(canon)
            {
                self.collect(&child_path, current_depth + 1);
            }
        }
        self.out.extend(files_here);
    }
}

#[derive(Debug, Default)]
pub struct LsTool;

impl LsTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for LsTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "depth",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_DEPTH,
                        "default": DEFAULT_DEPTH,
                        "description": "Directory listing depth (1 = immediate children, max 4)."
                    }),
                ),
                (
                    "include_hidden",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Include dotfiles and hidden entries."
                    }),
                ),
                (
                    "max_entries",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": HARD_MAX_ENTRIES,
                        "default": DEFAULT_MAX_ENTRIES,
                        "description": "Maximum number of entries to return."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "default": ".",
                        "description": "Directory path within the workspace."
                    }),
                ),
            ],
            &[],
        );
        ToolSpec::new(
            "ls",
            "List directory entries with type markers and file sizes (read-only, concurrency-safe, respects sandbox denied paths).",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["fs".to_owned(), "list".to_owned(), "read".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        let parsed: LsArgs = serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
            tool: "ls".to_owned(),
            message: e.to_string(),
        })?;
        if parsed.depth == 0 || parsed.depth > MAX_DEPTH {
            return Err(ToolError::InvalidInput {
                tool: "ls".to_owned(),
                message: format!("depth must be within 1..={MAX_DEPTH}"),
            }
            .into());
        }
        if parsed.max_entries == 0 || parsed.max_entries > HARD_MAX_ENTRIES {
            return Err(ToolError::InvalidInput {
                tool: "ls".to_owned(),
                message: format!("max_entries must be within 1..={HARD_MAX_ENTRIES}"),
            }
            .into());
        }

        let resolved = resolve_workspace_path("ls", &parsed.path, ctx, false, false)?;
        if !fs::metadata(&resolved)?.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "ls".to_owned(),
                message: format!("'{}' is not a directory", parsed.path),
            }
            .into());
        }

        let checker = SandboxPathChecker::new("ls", ctx)?;
        let mut visited_dirs = HashSet::new();
        if let Ok(canon) = fs::canonicalize(&resolved) {
            visited_dirs.insert(canon);
        }
        let mut walk = LsWalk {
            root: &resolved,
            max_depth: parsed.depth,
            include_hidden: parsed.include_hidden,
            checker: &checker,
            visited_dirs,
            out: Vec::new(),
        };
        walk.collect(&resolved, 1);
        let entries = walk.out;

        let total = entries.len();
        if total == 0 {
            return Ok(ToolOutput::ok("(empty directory)")
                .with_metadata("path", json!(resolved.display().to_string()))
                .with_metadata("entry_count", json!(0))
                .with_metadata("shown", json!(0))
                .with_metadata("truncated", json!(false)));
        }

        let truncated = total > parsed.max_entries;
        let shown: Vec<String> = entries
            .iter()
            .take(parsed.max_entries)
            .map(|e| format!("{}  {}", e.rel_display, e.detail))
            .collect();
        let mut body = shown.join("\n");
        if truncated {
            body.push_str(&format!(
                "\n[truncated: showing {} of {total} entries]",
                shown.len()
            ));
        }

        Ok(ToolOutput::ok(body)
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("entry_count", json!(total))
            .with_metadata("shown", json!(shown.len()))
            .with_metadata("truncated", json!(truncated)))
    }
}
