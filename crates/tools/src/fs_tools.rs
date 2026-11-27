use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use qioqio_core::{CoreResult, SandboxKind, Tool, ToolContext, ToolOutput, ToolSpec, fnv1a_hex};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::error::{ToolError, ToolsResult};

pub const LINE_HASH_LEN: usize = 6;

const DEFAULT_READ_LIMIT: usize = 200;
const MAX_READ_LIMIT: usize = 2000;

pub fn compute_line_hash(line: &str) -> String {
    let hex = fnv1a_hex(line.as_bytes());
    hex[..LINE_HASH_LEN].to_owned()
}

pub(crate) fn build_object_schema(
    properties: Vec<(&str, Value)>,
    required: &[&str],
) -> BTreeMap<String, Value> {
    let mut props_map = serde_json::Map::new();
    let sorted_props: BTreeMap<&str, Value> = properties.into_iter().collect();
    for (k, v) in sorted_props {
        props_map.insert(k.to_owned(), v);
    }

    let mut req_vec: Vec<Value> = required
        .iter()
        .map(|s| Value::String((*s).to_owned()))
        .collect();
    req_vec.sort_by(|a, b| a.as_str().cmp(&b.as_str()));

    let mut root = BTreeMap::new();
    root.insert("additionalProperties".to_owned(), Value::Bool(false));
    root.insert("properties".to_owned(), Value::Object(props_map));
    root.insert("required".to_owned(), Value::Array(req_vec));
    root.insert("type".to_owned(), Value::String("object".to_owned()));
    root
}

fn canonicalize_nearest_existing(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    let mut base = if cur.exists() {
        fs::canonicalize(cur)?
    } else {
        cur.to_path_buf()
    };
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

fn lexical_sandbox_rule_path(rule: &Path, effective_root: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        effective_root.join(rule)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => lexical.push(p.as_os_str()),
            Component::RootDir => lexical.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(s) => lexical.push(s),
        }
    }
    lexical
}

fn normalize_sandbox_rule_path(rule: &Path, effective_root: &Path) -> PathBuf {
    let lexical = lexical_sandbox_rule_path(rule, effective_root);
    canonicalize_nearest_existing(&lexical).unwrap_or(lexical)
}

fn resolve_effective_roots(tool: &str, ctx: &ToolContext) -> ToolsResult<(PathBuf, PathBuf)> {
    let canon_ws = fs::canonicalize(&ctx.workspace_root).map_err(|e| ToolError::InvalidInput {
        tool: tool.to_owned(),
        message: format!(
            "workspace_root '{}' is inaccessible: {e}",
            ctx.workspace_root.display()
        ),
    })?;

    let canon_wd = if !ctx.work_dir.as_os_str().is_empty() && ctx.work_dir.exists() {
        fs::canonicalize(&ctx.work_dir).unwrap_or_else(|_| canon_ws.clone())
    } else {
        canon_ws.clone()
    };

    let effective_root = if canon_wd.starts_with(&canon_ws) {
        canon_ws
    } else {
        canon_wd.clone()
    };

    Ok((effective_root, canon_wd))
}

fn resolve_candidate_lex_and_canon(cand: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut lex = PathBuf::new();
    let mut walk = PathBuf::new();
    for comp in cand.components() {
        match comp {
            Component::Prefix(p) => {
                lex.push(p.as_os_str());
                walk.push(p.as_os_str());
            }
            Component::RootDir => {
                lex.push(Component::RootDir.as_os_str());
                walk.push(Component::RootDir.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                lex.pop();
                if fs::symlink_metadata(&walk).is_ok() {
                    walk = fs::canonicalize(&walk).ok()?;
                }
                if !walk.pop() {
                    return None;
                }
            }
            Component::Normal(seg) => {
                lex.push(seg);
                walk.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&walk)
                    && meta.file_type().is_symlink()
                {
                    walk = fs::canonicalize(&walk).ok()?;
                }
            }
        }
    }
    let canon = canonicalize_nearest_existing(&walk).ok()?;
    Some((lex, canon))
}

pub(crate) struct SandboxPathChecker {
    effective_root: PathBuf,
    canon_wd: PathBuf,
    denied_canonical: Vec<PathBuf>,
    denied_lexical: Vec<PathBuf>,
}

impl SandboxPathChecker {
    pub(crate) fn new(tool: &str, ctx: &ToolContext) -> ToolsResult<Self> {
        let (effective_root, canon_wd) = resolve_effective_roots(tool, ctx)?;
        let mut denied_canonical = Vec::new();
        let mut denied_lexical = Vec::new();
        if let Some(handle) = &ctx.sandbox_handle {
            for denied in &handle.denied_paths {
                let lex = lexical_sandbox_rule_path(denied, &effective_root);
                let canon = canonicalize_nearest_existing(&lex).unwrap_or_else(|_| lex.clone());
                denied_lexical.push(lex);
                denied_canonical.push(canon);
            }
        }
        Ok(Self {
            effective_root,
            canon_wd,
            denied_canonical,
            denied_lexical,
        })
    }

    pub(crate) fn denied_globs_for_dir(&self, resolved_dir: &Path) -> Vec<String> {
        let mut globs = Vec::new();
        for denied in self.denied_canonical.iter().chain(&self.denied_lexical) {
            if let Ok(rel) = denied.strip_prefix(resolved_dir)
                && !rel.as_os_str().is_empty()
            {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let trimmed = rel_str.trim_matches('/');
                if !trimmed.is_empty() {
                    let exact = format!("!/{trimmed}");
                    let tree = format!("!/{trimmed}/**");
                    if !globs.contains(&exact) {
                        globs.push(exact);
                    }
                    if !globs.contains(&tree) {
                        globs.push(tree);
                    }
                }
            }
        }
        globs
    }

    fn path_matches_denied(&self, p: &Path) -> bool {
        self.denied_canonical.iter().any(|d| p.starts_with(d))
            || self.denied_lexical.iter().any(|d| p.starts_with(d))
    }

    pub(crate) fn is_matched_path_allowed(&self, raw_matched: &str, target_path: &Path) -> bool {
        if raw_matched.is_empty() || raw_matched.contains('\0') {
            return false;
        }
        let p = Path::new(raw_matched);
        let candidates: Vec<PathBuf> = if p.is_absolute() {
            vec![p.to_path_buf()]
        } else if target_path.is_file() {
            vec![target_path.to_path_buf()]
        } else {
            let p1 = target_path.join(p);
            let p2 = self.canon_wd.join(p);
            if p1.exists() || fs::symlink_metadata(&p1).is_ok() {
                vec![p1]
            } else if p2.exists() || fs::symlink_metadata(&p2).is_ok() {
                vec![p2]
            } else if p1 == p2 {
                vec![p1]
            } else {
                vec![p1, p2]
            }
        };

        for cand in candidates {
            let Some((lex, canon)) = resolve_candidate_lex_and_canon(&cand) else {
                return false;
            };
            if !canon.starts_with(&self.effective_root) {
                return false;
            }
            if self.path_matches_denied(&canon) || self.path_matches_denied(&lex) {
                return false;
            }
        }
        true
    }
}

pub fn resolve_workspace_path(
    tool: &str,
    raw_path: &str,
    ctx: &ToolContext,
    allow_nonexistent: bool,
    is_write: bool,
) -> ToolsResult<PathBuf> {
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(ToolError::InvalidInput {
            tool: tool.to_owned(),
            message: "path must be non-empty and must not contain NUL bytes".to_owned(),
        });
    }

    let (effective_root, canon_wd) = resolve_effective_roots(tool, ctx)?;

    let raw = Path::new(raw_path);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canon_wd.join(raw)
    };

    let mut cur = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if fs::symlink_metadata(&cur).is_ok() {
                    cur = fs::canonicalize(&cur).map_err(|e| ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: format!("dangling or unreadable symlink in prefix: {e}"),
                    })?;
                }
                if !cur.pop() {
                    return Err(ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: "parent directory traversal escapes filesystem root".to_owned(),
                    });
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    cur = fs::canonicalize(&cur).map_err(|e| ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: format!("dangling or unreadable symlink: {e}"),
                    })?;
                }
            }
        }
    }

    if !allow_nonexistent && !cur.exists() {
        return Err(ToolError::NotFound {
            tool: tool.to_owned(),
            target: raw_path.to_owned(),
        });
    }

    let resolved = canonicalize_nearest_existing(&cur)?;
    let write_boundary = if is_write
        && ctx
            .sandbox_handle
            .as_ref()
            .is_some_and(|h| h.kind == SandboxKind::GitWorktree)
    {
        &canon_wd
    } else {
        &effective_root
    };
    if !resolved.starts_with(write_boundary) {
        return Err(ToolError::PathTraversal {
            tool: tool.to_owned(),
            path: PathBuf::from(raw_path),
            reason: format!("escapes workspace root '{}'", write_boundary.display()),
        });
    }

    if let Some(handle) = &ctx.sandbox_handle {
        let rule_base = if handle.kind == SandboxKind::GitWorktree {
            &canon_wd
        } else {
            &effective_root
        };
        for denied in &handle.denied_paths {
            let denied_resolved = normalize_sandbox_rule_path(denied, rule_base);
            if resolved.starts_with(&denied_resolved) {
                return Err(ToolError::PathTraversal {
                    tool: tool.to_owned(),
                    path: PathBuf::from(raw_path),
                    reason: format!(
                        "blocked by sandbox denied_paths ('{}')",
                        denied.display()
                    ),
                });
            }
        }
        if is_write
            && handle
                .metadata
                .get("qioqio.read_only_rootfs")
                .and_then(Value::as_bool)
                == Some(true)
            && handle.writable_paths.is_empty()
        {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: tool.to_owned(),
                action: "write inside read-only sandbox".to_owned(),
            });
        }
        if is_write && !handle.writable_paths.is_empty() {
            let allowed = handle.writable_paths.iter().any(|wp| {
                let wp_resolved = normalize_sandbox_rule_path(wp, rule_base);
                resolved.starts_with(&wp_resolved)
            });
            if !allowed {
                return Err(ToolError::PathTraversal {
                    tool: tool.to_owned(),
                    path: PathBuf::from(raw_path),
                    reason: "outside sandbox writable_paths".to_owned(),
                });
            }
        }
    }

    Ok(resolved)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

fn detect_line_ending(content: &str) -> LineEnding {
    let total_lf = content.bytes().filter(|&b| b == b'\n').count();
    if total_lf == 0 {
        return LineEnding::Lf;
    }
    let crlf = content.matches("\r\n").count();
    let lf_only = total_lf.saturating_sub(crlf);
    if crlf > 0 && crlf >= lf_only {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

pub(crate) fn split_logical_lines(content: &str) -> (Vec<String>, bool, LineEnding) {
    if content.is_empty() {
        return (Vec::new(), false, LineEnding::Lf);
    }
    let line_ending = detect_line_ending(content);
    let trailing_newline = content.ends_with('\n');
    let body = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    let lines = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    (lines, trailing_newline, line_ending)
}

pub(crate) fn join_logical_lines(
    lines: &[String],
    trailing_newline: bool,
    line_ending: LineEnding,
) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let sep = line_ending.as_str();
    let mut out = lines.join(sep);
    if trailing_newline {
        out.push_str(sep);
    }
    out
}

pub(crate) fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> ToolsResult<()> {
    let parent = target.parent().ok_or_else(|| ToolError::InvalidInput {
        tool: "fs".to_owned(),
        message: format!("path '{}' has no parent directory", target.display()),
    })?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(target).map_err(|e| ToolError::Io(e.error))?;
    Ok(())
}

// ============================================================================
// ReadTool
// ============================================================================

#[derive(Debug, Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadTool;

impl ReadTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "limit",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_LIMIT,
                        "default": DEFAULT_READ_LIMIT,
                        "description": "Maximum number of lines to read."
                    }),
                ),
                (
                    "offset",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "default": 1,
                        "description": "1-based line number to start reading from."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "description": "File path relative to working directory or inside workspace."
                    }),
                ),
            ],
            &["path"],
        );
        ToolSpec::new(
            "read",
            "Read a UTF-8 file with line numbers and FNV-1a line hashes (<line>:<hash>| <content>).",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["fs".to_owned(), "read".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        let parsed: ReadArgs = serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: e.to_string(),
        })?;
        let offset = parsed.offset.unwrap_or(1);
        let limit = parsed.limit.unwrap_or(DEFAULT_READ_LIMIT);
        if offset == 0 {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: "offset must be >= 1".to_owned(),
            }
            .into());
        }
        if limit == 0 || limit > MAX_READ_LIMIT {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: format!("limit must be between 1 and {MAX_READ_LIMIT}"),
            }
            .into());
        }

        let resolved = resolve_workspace_path("read", &parsed.path, ctx, false, false)?;
        let meta = fs::metadata(&resolved)?;
        if meta.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: format!("'{}' is a directory, not a file", parsed.path),
            }
            .into());
        }

        let bytes = fs::read(&resolved)?;
        let content = String::from_utf8(bytes).map_err(|_| ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: format!("'{}' is not valid UTF-8 (binary file)", parsed.path),
        })?;

        let (lines, _, _) = split_logical_lines(&content);
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(ToolOutput::ok("[empty file: 0 lines]")
                .with_metadata("path", json!(resolved.display().to_string()))
                .with_metadata("total_lines", json!(0))
                .with_metadata("start_line", json!(0))
                .with_metadata("end_line", json!(0))
                .with_metadata("truncated", json!(false)));
        }

        if offset > total_lines {
            return Ok(ToolOutput::ok(format!(
                "[offset {offset} exceeds file length ({total_lines} lines)]"
            ))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(offset))
            .with_metadata("end_line", json!(total_lines))
            .with_metadata("truncated", json!(false)));
        }

        let start_idx = offset - 1;
        let end_idx = start_idx.saturating_add(limit).min(total_lines);
        let truncated = end_idx < total_lines;

        let mut out_lines = Vec::with_capacity(end_idx - start_idx + 1);
        for (idx, line) in lines[start_idx..end_idx].iter().enumerate() {
            let line_no = start_idx + idx + 1;
            let hash = compute_line_hash(line);
            out_lines.push(format!("{line_no}:{hash}| {line}"));
        }
        if truncated {
            out_lines.push(format!(
                "[truncated: showing lines {}..{} of {total_lines}]",
                start_idx + 1,
                end_idx
            ));
        }

        Ok(ToolOutput::ok(out_lines.join("\n"))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(start_idx + 1))
            .with_metadata("end_line", json!(end_idx))
            .with_metadata("truncated", json!(truncated)))
    }
}

// ============================================================================
// WriteTool
// ============================================================================

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
    #[serde(default = "default_true")]
    create_dirs: bool,
    #[serde(default = "default_true")]
    overwrite: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WriteTool;

impl WriteTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "content",
                    json!({
                        "type": "string",
                        "description": "Full UTF-8 content to write to the file."
                    }),
                ),
                (
                    "create_dirs",
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "Create missing parent directories inside workspace."
                    }),
                ),
                (
                    "overwrite",
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "Allow overwriting an existing file."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "description": "Target file path within the workspace."
                    }),
                ),
            ],
            &["path", "content"],
        );
        ToolSpec::new(
            "write",
            "Atomically create or overwrite a file within the workspace.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["fs".to_owned(), "write".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        if ctx.read_only {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "write".to_owned(),
                action: "write file".to_owned(),
            }
            .into());
        }

        let parsed: WriteArgs = serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
            tool: "write".to_owned(),
            message: e.to_string(),
        })?;

        let resolved = resolve_workspace_path("write", &parsed.path, ctx, true, true)?;
        let existed = resolved.exists();
        if existed {
            if fs::metadata(&resolved)?.is_dir() {
                return Err(ToolError::InvalidInput {
                    tool: "write".to_owned(),
                    message: format!("'{}' is a directory", parsed.path),
                }
                .into());
            }
            if !parsed.overwrite {
                return Err(ToolError::Conflict {
                    tool: "write".to_owned(),
                    message: format!("file '{}' already exists and overwrite=false", parsed.path),
                }
                .into());
            }
        }

        let parent = resolved.parent().ok_or_else(|| ToolError::InvalidInput {
            tool: "write".to_owned(),
            message: format!("target '{}' has no parent directory", parsed.path),
        })?;
        if !parent.exists() {
            if parsed.create_dirs {
                fs::create_dir_all(parent)?;
            } else {
                return Err(ToolError::NotFound {
                    tool: "write".to_owned(),
                    target: parent.display().to_string(),
                }
                .into());
            }
        }

        let bytes = parsed.content.as_bytes();
        atomic_write_bytes(&resolved, bytes)?;

        Ok(ToolOutput::ok(format!(
            "wrote {} bytes to {}",
            bytes.len(),
            resolved.display()
        ))
        .with_metadata("path", json!(resolved.display().to_string()))
        .with_metadata("bytes_written", json!(bytes.len()))
        .with_metadata("created", json!(!existed)))
    }
}

// ============================================================================
// HashlineEditTool
// ============================================================================

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum HashlineOpKind {
    #[default]
    Replace,
    InsertBefore,
    InsertAfter,
    Delete,
}

#[derive(Debug, Deserialize)]
struct RawHashlineEdit {
    start_line: usize,
    start_hash: String,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    end_hash: Option<String>,
    #[serde(default)]
    operation: HashlineOpKind,
    #[serde(default)]
    new_content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HashlineEditArgs {
    path: String,
    edits: Vec<RawHashlineEdit>,
}

struct ValidatedEdit {
    start_line: usize,
    end_line: usize,
    op: HashlineOpKind,
    replacement_lines: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HashlineEditTool;

impl HashlineEditTool {
    pub fn new() -> Self {
        Self
    }
}

fn split_replacement_lines(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let trimmed = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect()
}

#[async_trait]
impl Tool for HashlineEditTool {
    fn spec(&self) -> ToolSpec {
        let edit_item_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["start_line", "start_hash"],
            "properties": {
                "end_hash": {
                    "type": "string",
                    "description": "Expected hash of end_line (required when end_line != start_line)."
                },
                "end_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based inclusive end line (defaults to start_line)."
                },
                "new_content": {
                    "type": "string",
                    "description": "Replacement or inserted text (ignored for delete)."
                },
                "operation": {
                    "type": "string",
                    "enum": ["replace", "insert_before", "insert_after", "delete"],
                    "default": "replace",
                    "description": "Edit operation to perform."
                },
                "start_hash": {
                    "type": "string",
                    "description": "Expected 6-char line hash for start_line."
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based start line number."
                }
            }
        });
        let schema = build_object_schema(
            vec![
                (
                    "edits",
                    json!({
                        "type": "array",
                        "minItems": 1,
                        "items": edit_item_schema,
                        "description": "Ordered or unordered non-overlapping anchor-verified edits."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "description": "Target file path within the workspace."
                    }),
                ),
            ],
            &["path", "edits"],
        );
        ToolSpec::new(
            "hashline_edit",
            "Apply all-or-nothing hash-anchored line edits (replace, insert_before, insert_after, delete).",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["fs".to_owned(), "edit".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        if ctx.read_only {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "hashline_edit".to_owned(),
                action: "edit file".to_owned(),
            }
            .into());
        }

        let parsed: HashlineEditArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "hashline_edit".to_owned(),
                message: e.to_string(),
            })?;
        if parsed.edits.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "hashline_edit".to_owned(),
                message: "edits array must not be empty".to_owned(),
            }
            .into());
        }

        let resolved = resolve_workspace_path("hashline_edit", &parsed.path, ctx, false, true)?;
        if fs::metadata(&resolved)?.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "hashline_edit".to_owned(),
                message: format!("'{}' is a directory", parsed.path),
            }
            .into());
        }

        let raw_bytes = fs::read(&resolved)?;
        let content = String::from_utf8(raw_bytes).map_err(|_| ToolError::InvalidInput {
            tool: "hashline_edit".to_owned(),
            message: format!("'{}' is not valid UTF-8", parsed.path),
        })?;
        let (mut lines, orig_trailing_nl, orig_line_ending) = split_logical_lines(&content);
        if lines.is_empty() {
            return Err(ToolError::Conflict {
                tool: "hashline_edit".to_owned(),
                message: format!(
                    "cannot anchor lines in empty file '{}'",
                    resolved.display()
                ),
            }
            .into());
        }

        let mut validated = Vec::with_capacity(parsed.edits.len());
        for raw in parsed.edits {
            let end_line = raw.end_line.unwrap_or(raw.start_line);
            if raw.start_line == 0 || end_line < raw.start_line || end_line > lines.len() {
                return Err(ToolError::InvalidInput {
                    tool: "hashline_edit".to_owned(),
                    message: format!(
                        "invalid line range {}..{} for file with {} lines",
                        raw.start_line,
                        end_line,
                        lines.len()
                    ),
                }
                .into());
            }

            let actual_start_hash = compute_line_hash(&lines[raw.start_line - 1]);
            if actual_start_hash != raw.start_hash {
                return Err(ToolError::HashConflict {
                    path: resolved.clone(),
                    line: raw.start_line,
                    expected: raw.start_hash,
                    actual: actual_start_hash,
                }
                .into());
            }

            let expected_end_hash = if end_line == raw.start_line {
                raw.end_hash.unwrap_or(raw.start_hash)
            } else {
                raw.end_hash.ok_or_else(|| ToolError::InvalidInput {
                    tool: "hashline_edit".to_owned(),
                    message: format!(
                        "end_hash is required when end_line ({end_line}) != start_line ({})",
                        raw.start_line
                    ),
                })?
            };
            let actual_end_hash = compute_line_hash(&lines[end_line - 1]);
            if actual_end_hash != expected_end_hash {
                return Err(ToolError::HashConflict {
                    path: resolved.clone(),
                    line: end_line,
                    expected: expected_end_hash,
                    actual: actual_end_hash,
                }
                .into());
            }

            let replacement_lines = match raw.operation {
                HashlineOpKind::Delete => Vec::new(),
                HashlineOpKind::Replace
                | HashlineOpKind::InsertBefore
                | HashlineOpKind::InsertAfter => {
                    let txt = raw.new_content.ok_or_else(|| ToolError::InvalidInput {
                        tool: "hashline_edit".to_owned(),
                        message: "new_content is required for replace/insert operations"
                            .to_owned(),
                    })?;
                    split_replacement_lines(&txt)
                }
            };

            validated.push(ValidatedEdit {
                start_line: raw.start_line,
                end_line,
                op: raw.operation,
                replacement_lines,
            });
        }

        // Sort ascending to detect any overlapping anchor spans, then apply descending.
        validated.sort_by_key(|e| (e.start_line, e.end_line));
        for pair in validated.windows(2) {
            if pair[0].end_line >= pair[1].start_line {
                return Err(ToolError::Conflict {
                    tool: "hashline_edit".to_owned(),
                    message: format!(
                        "overlapping edit anchor ranges {}..{} and {}..{}",
                        pair[0].start_line,
                        pair[0].end_line,
                        pair[1].start_line,
                        pair[1].end_line
                    ),
                }
                .into());
            }
        }

        let edit_count = validated.len();
        for edit in validated.into_iter().rev() {
            let start_idx = edit.start_line - 1;
            let end_idx = edit.end_line; // exclusive
            match edit.op {
                HashlineOpKind::Replace => {
                    lines.splice(start_idx..end_idx, edit.replacement_lines);
                }
                HashlineOpKind::Delete => {
                    lines.drain(start_idx..end_idx);
                }
                HashlineOpKind::InsertBefore => {
                    lines.splice(start_idx..start_idx, edit.replacement_lines);
                }
                HashlineOpKind::InsertAfter => {
                    lines.splice(end_idx..end_idx, edit.replacement_lines);
                }
            }
        }

        let trailing_nl = if lines.is_empty() {
            false
        } else {
            orig_trailing_nl || content.is_empty()
        };
        let new_text = join_logical_lines(&lines, trailing_nl, orig_line_ending);
        atomic_write_bytes(&resolved, new_text.as_bytes())?;

        let mut summary = Vec::with_capacity(lines.len().min(20) + 1);
        summary.push(format!(
            "applied {edit_count} edit(s) to {} ({} lines total)",
            resolved.display(),
            lines.len()
        ));
        for (idx, line) in lines.iter().take(20).enumerate() {
            summary.push(format!("{}:{}| {line}", idx + 1, compute_line_hash(line)));
        }
        if lines.len() > 20 {
            summary.push(format!("... ({} more lines)", lines.len() - 20));
        }

        Ok(ToolOutput::ok(summary.join("\n"))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("edits_applied", json!(edit_count))
            .with_metadata("total_lines", json!(lines.len())))
    }
}

// ============================================================================
// ApplyPatchTool
// ============================================================================

#[derive(Debug, Deserialize)]
struct ApplyPatchArgs {
    patch: String,
    #[serde(default = "default_strip_prefix")]
    strip_prefix: usize,
}

fn default_strip_prefix() -> usize {
    1
}

#[derive(Clone, Debug)]
enum DiffLine {
    Context(String),
    Add(String),
    Remove(String),
}

#[derive(Clone, Debug)]
struct Hunk {
    old_start: usize,
    old_count: usize,
    new_count: usize,
    lines: Vec<DiffLine>,
    no_eof_newline_old: bool,
    no_eof_newline_new: bool,
}

#[derive(Clone, Debug)]
struct FilePatch {
    old_path: Option<String>,
    new_path: Option<String>,
    hunks: Vec<Hunk>,
}

fn clean_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);

    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if strip_prefix > 0 && parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
    } else if strip_prefix >= parts.len() {
        parts.clear();
    }
    if parts.is_empty() {
        Some(unquoted.to_owned())
    } else {
        Some(parts.join("/"))
    }
}

fn parse_hunk_header(line: &str) -> ToolsResult<(usize, usize, usize, usize)> {
    let rest = line
        .strip_prefix("@@ ")
        .and_then(|s| s.split(" @@").next())
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed hunk header: '{line}'"),
        })?;
    let mut parts = rest.split_whitespace();
    let old_part = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed old range in hunk header: '{line}'"),
        })?;
    let new_part = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .ok_or_else(|| ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: format!("malformed new range in hunk header: '{line}'"),
        })?;

    let parse_range = |spec: &str| -> ToolsResult<(usize, usize)> {
        if let Some((start_s, count_s)) = spec.split_once(',') {
            let start = start_s.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk start '{start_s}'"),
            })?;
            let count = count_s.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk count '{count_s}'"),
            })?;
            Ok((start, count))
        } else {
            let start = spec.parse::<usize>().map_err(|_| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("invalid hunk start '{spec}'"),
            })?;
            Ok((start, 1))
        }
    };

    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Ok((old_start, old_count, new_start, new_count))
}

fn parse_unified_diff(patch: &str, strip_prefix: usize) -> ToolsResult<Vec<FilePatch>> {
    let raw_lines: Vec<&str> = patch.lines().collect();
    let mut i = 0usize;
    let mut files = Vec::new();

    while i < raw_lines.len() {
        let line = raw_lines[i];
        if line.is_empty()
            || line.starts_with("diff ")
            || line.starts_with("index ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
        {
            i += 1;
            continue;
        }
        if !line.starts_with("--- ") {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("unexpected line outside file header at line {}: '{line}'", i + 1),
            });
        }
        let old_raw = line.strip_prefix("--- ").expect("checked prefix");
        i += 1;
        if i >= raw_lines.len() || !raw_lines[i].starts_with("+++ ") {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: format!("expected '+++' header after '---' at line {}", i + 1),
            });
        }
        let new_raw = raw_lines[i].strip_prefix("+++ ").expect("checked prefix");
        i += 1;

        let old_path = clean_diff_header_path(old_raw, strip_prefix);
        let new_path = clean_diff_header_path(new_raw, strip_prefix);
        if old_path.is_none() && new_path.is_none() {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: "patch file entry cannot have both sides as /dev/null".to_owned(),
            });
        }

        let mut hunks = Vec::new();
        while i < raw_lines.len() {
            let cur = raw_lines[i];
            if cur.starts_with("--- ") || cur.starts_with("diff ") {
                break;
            }
            if cur.is_empty() {
                i += 1;
                continue;
            }
            if !cur.starts_with("@@ ") {
                return Err(ToolError::InvalidInput {
                    tool: "apply_patch".to_owned(),
                    message: format!("expected '@@' hunk header at line {}: '{cur}'", i + 1),
                });
            }
            let (old_start, old_count, _new_start, new_count) = parse_hunk_header(cur)?;
            i += 1;

            let mut diff_lines = Vec::new();
            let mut old_seen = 0usize;
            let mut new_seen = 0usize;
            let mut last_tag: Option<char> = None;
            let mut no_eof_old = false;
            let mut no_eof_new = false;

            while i < raw_lines.len() {
                let hline = raw_lines[i];
                if hline == r"\ No newline at end of file" {
                    match last_tag {
                        Some('-') => no_eof_old = true,
                        Some('+') => no_eof_new = true,
                        Some(' ') => {
                            no_eof_old = true;
                            no_eof_new = true;
                        }
                        _ => {}
                    }
                    i += 1;
                    continue;
                }
                if old_seen >= old_count && new_seen >= new_count {
                    break;
                }
                if hline.starts_with("@@ ") || hline.starts_with("--- ") || hline.starts_with("diff ")
                {
                    break;
                }
                let first = hline.chars().next();
                match first {
                    Some(' ') => {
                        diff_lines.push(DiffLine::Context(hline[1..].to_owned()));
                        old_seen += 1;
                        new_seen += 1;
                        last_tag = Some(' ');
                    }
                    Some('-') => {
                        diff_lines.push(DiffLine::Remove(hline[1..].to_owned()));
                        old_seen += 1;
                        last_tag = Some('-');
                    }
                    Some('+') => {
                        diff_lines.push(DiffLine::Add(hline[1..].to_owned()));
                        new_seen += 1;
                        last_tag = Some('+');
                    }
                    _ => {
                        return Err(ToolError::InvalidInput {
                            tool: "apply_patch".to_owned(),
                            message: format!("unexpected hunk line at {}: '{hline}'", i + 1),
                        });
                    }
                }
                i += 1;
            }

            if old_seen != old_count || new_seen != new_count {
                return Err(ToolError::InvalidInput {
                    tool: "apply_patch".to_owned(),
                    message: format!(
                        "hunk line count mismatch: expected -{old_count}/+{new_count}, got -{old_seen}/+{new_seen}"
                    ),
                });
            }

            hunks.push(Hunk {
                old_start,
                old_count,
                new_count,
                lines: diff_lines,
                no_eof_newline_old: no_eof_old,
                no_eof_newline_new: no_eof_new,
            });
        }

        if hunks.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: "file patch entry has no hunks".to_owned(),
            });
        }

        files.push(FilePatch {
            old_path,
            new_path,
            hunks,
        });
    }

    if files.is_empty() {
        return Err(ToolError::InvalidInput {
            tool: "apply_patch".to_owned(),
            message: "empty patch: no file diffs found".to_owned(),
        });
    }
    Ok(files)
}

enum StagedAction {
    Write {
        path: PathBuf,
        original: Option<Vec<u8>>,
        new_bytes: Vec<u8>,
    },
    Delete {
        path: PathBuf,
        original: Vec<u8>,
    },
}

struct AppliedRollback {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ApplyPatchTool;

impl ApplyPatchTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "patch",
                    json!({
                        "type": "string",
                        "description": "Unified diff patch text (supports multi-file and multi-hunk patches)."
                    }),
                ),
                (
                    "strip_prefix",
                    json!({
                        "type": "integer",
                        "minimum": 0,
                        "default": 1,
                        "description": "Number of leading path components to strip from diff headers (git -pN)."
                    }),
                ),
            ],
            &["patch"],
        );
        ToolSpec::new(
            "apply_patch",
            "Apply a unified diff patch across one or more workspace files with preflight validation and full rollback.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["fs".to_owned(), "patch".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        if ctx.read_only {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "apply_patch".to_owned(),
                action: "apply patch".to_owned(),
            }
            .into());
        }

        let parsed: ApplyPatchArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "apply_patch".to_owned(),
                message: e.to_string(),
            })?;

        let file_patches = parse_unified_diff(&parsed.patch, parsed.strip_prefix)?;

        // Phase 1: Preflight & in-memory staging across ALL files and hunks.
        let mut virtual_files: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
        let mut staged_actions: Vec<StagedAction> = Vec::with_capacity(file_patches.len());

        for fp in file_patches {
            let is_create = fp.old_path.is_none();
            let is_delete = fp.new_path.is_none();

            let rel_target = fp
                .new_path
                .as_deref()
                .or(fp.old_path.as_deref())
                .expect("checked not both None");

            let resolved =
                resolve_workspace_path("apply_patch", rel_target, ctx, is_create, true)?;

            if !is_create && !resolved.exists() {
                return Err(ToolError::NotFound {
                    tool: "apply_patch".to_owned(),
                    target: rel_target.to_owned(),
                }
                .into());
            }
            if is_create && resolved.exists() {
                return Err(ToolError::PatchMismatch {
                    path: resolved,
                    hunk: 1,
                    reason: "cannot create file that already exists".to_owned(),
                }
                .into());
            }

            let original_bytes: Option<Vec<u8>> = if let Some(cached) = virtual_files.get(&resolved) {
                cached.clone()
            } else if resolved.exists() {
                if fs::metadata(&resolved)?.is_dir() {
                    return Err(ToolError::InvalidInput {
                        tool: "apply_patch".to_owned(),
                        message: format!("'{}' is a directory", resolved.display()),
                    }
                    .into());
                }
                Some(fs::read(&resolved)?)
            } else {
                None
            };

            let (orig_lines, orig_trailing_nl, orig_line_ending) = match &original_bytes {
                Some(bytes) => {
                    let text =
                        std::str::from_utf8(bytes).map_err(|_| ToolError::InvalidInput {
                            tool: "apply_patch".to_owned(),
                            message: format!("'{}' is not valid UTF-8", resolved.display()),
                        })?;
                    split_logical_lines(text)
                }
                None => (Vec::new(), false, LineEnding::Lf),
            };

            let mut out_lines: Vec<String> = Vec::new();
            let mut cursor = 0usize; // 0-based index into orig_lines
            let mut final_trailing_nl = orig_trailing_nl;

            for (hunk_idx, hunk) in fp.hunks.iter().enumerate() {
                let hunk_num = hunk_idx + 1;
                if hunk.no_eof_newline_old && orig_trailing_nl {
                    return Err(ToolError::PatchMismatch {
                        path: resolved,
                        hunk: hunk_num,
                        reason: "patch expects no trailing newline, but file has one".to_owned(),
                    }
                    .into());
                }

                let start_idx = if hunk.old_count == 0 {
                    if is_create {
                        0
                    } else {
                        hunk.old_start
                    }
                } else {
                    if hunk.old_start == 0 {
                        return Err(ToolError::PatchMismatch {
                            path: resolved,
                            hunk: hunk_num,
                            reason: "hunk old_start cannot be 0 when old_count > 0".to_owned(),
                        }
                        .into());
                    }
                    hunk.old_start - 1
                };

                if start_idx < cursor {
                    return Err(ToolError::PatchMismatch {
                        path: resolved,
                        hunk: hunk_num,
                        reason: "overlapping or out-of-order hunk".to_owned(),
                    }
                    .into());
                }
                if start_idx + hunk.old_count > orig_lines.len() {
                    return Err(ToolError::PatchMismatch {
                        path: resolved,
                        hunk: hunk_num,
                        reason: format!(
                            "hunk expects lines {}..{} but file only has {} lines",
                            start_idx + 1,
                            start_idx + hunk.old_count,
                            orig_lines.len()
                        ),
                    }
                    .into());
                }

                out_lines.extend(orig_lines[cursor..start_idx].iter().cloned());

                let mut orig_pos = start_idx;
                for dline in &hunk.lines {
                    match dline {
                        DiffLine::Context(expected) => {
                            if orig_lines.get(orig_pos) != Some(expected) {
                                return Err(ToolError::PatchMismatch {
                                    path: resolved,
                                    hunk: hunk_num,
                                    reason: format!(
                                        "context mismatch at line {}: expected '{}', found '{}'",
                                        orig_pos + 1,
                                        expected,
                                        orig_lines
                                            .get(orig_pos)
                                            .map(String::as_str)
                                            .unwrap_or("<EOF>")
                                    ),
                                }
                                .into());
                            }
                            out_lines.push(expected.clone());
                            orig_pos += 1;
                        }
                        DiffLine::Remove(expected) => {
                            if orig_lines.get(orig_pos) != Some(expected) {
                                return Err(ToolError::PatchMismatch {
                                    path: resolved,
                                    hunk: hunk_num,
                                    reason: format!(
                                        "removal mismatch at line {}: expected '{}', found '{}'",
                                        orig_pos + 1,
                                        expected,
                                        orig_lines
                                            .get(orig_pos)
                                            .map(String::as_str)
                                            .unwrap_or("<EOF>")
                                    ),
                                }
                                .into());
                            }
                            orig_pos += 1;
                        }
                        DiffLine::Add(added) => {
                            out_lines.push(added.clone());
                        }
                    }
                }
                cursor = orig_pos;

                if cursor == orig_lines.len() {
                    if hunk.no_eof_newline_new {
                        final_trailing_nl = false;
                    } else if hunk.new_count > 0 {
                        final_trailing_nl = true;
                    }
                }
            }

            if cursor < orig_lines.len() {
                out_lines.extend(orig_lines[cursor..].iter().cloned());
            }

            if is_delete {
                if !out_lines.is_empty() {
                    return Err(ToolError::PatchMismatch {
                        path: resolved,
                        hunk: fp.hunks.len(),
                        reason: "deletion patch did not remove all file lines".to_owned(),
                    }
                    .into());
                }
                let orig = original_bytes.ok_or_else(|| ToolError::NotFound {
                    tool: "apply_patch".to_owned(),
                    target: rel_target.to_owned(),
                })?;
                virtual_files.insert(resolved.clone(), None);
                staged_actions.push(StagedAction::Delete {
                    path: resolved,
                    original: orig,
                });
            } else {
                let rendered = join_logical_lines(&out_lines, final_trailing_nl, orig_line_ending);
                let new_bytes = rendered.into_bytes();
                virtual_files.insert(resolved.clone(), Some(new_bytes.clone()));
                staged_actions.push(StagedAction::Write {
                    path: resolved,
                    original: original_bytes,
                    new_bytes,
                });
            }
        }

        // Phase 2: Two-phase commit with full rollback across all touched files.
        let mut applied_log: Vec<AppliedRollback> = Vec::with_capacity(staged_actions.len());
        let mut touched_paths: Vec<String> = Vec::with_capacity(staged_actions.len());

        let commit_res: ToolsResult<()> = (|| {
            for action in staged_actions {
                match action {
                    StagedAction::Write {
                        path,
                        original,
                        new_bytes,
                    } => {
                        if let Some(parent) = path.parent()
                            && !parent.exists()
                        {
                            fs::create_dir_all(parent)?;
                        }
                        atomic_write_bytes(&path, &new_bytes)?;
                        touched_paths.push(path.display().to_string());
                        applied_log.push(AppliedRollback { path, original });
                    }
                    StagedAction::Delete { path, original } => {
                        fs::remove_file(&path)?;
                        touched_paths.push(path.display().to_string());
                        applied_log.push(AppliedRollback {
                            path,
                            original: Some(original),
                        });
                    }
                }
            }
            Ok(())
        })();

        if let Err(err) = commit_res {
            for rb in applied_log.into_iter().rev() {
                match rb.original {
                    Some(bytes) => {
                        let _ = atomic_write_bytes(&rb.path, &bytes);
                    }
                    None => {
                        let _ = fs::remove_file(&rb.path);
                    }
                }
            }
            return Err(err.into());
        }

        Ok(ToolOutput::ok(format!(
            "applied patch cleanly across {} file(s): {}",
            touched_paths.len(),
            touched_paths.join(", ")
        ))
        .with_metadata("files_modified", json!(touched_paths.len()))
        .with_metadata("paths", json!(touched_paths)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SandboxHandle, SandboxKind, SessionId};
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    #[tokio::test]
    async fn read_and_hashline_edit_roundtrip_and_conflict() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("sample.txt");
        fs::write(&file_path, "alpha\nbeta\ngamma\ndelta\n").unwrap();

        let ctx = test_ctx(dir.path());
        let read_out = ReadTool::new()
            .execute(json!({"path": "sample.txt", "offset": 2, "limit": 2}), &ctx)
            .await
            .unwrap();
        assert!(!read_out.is_error);
        let h_beta = compute_line_hash("beta");
        let h_gamma = compute_line_hash("gamma");
        assert!(read_out.content.contains(&format!("2:{h_beta}| beta")));
        assert!(read_out.content.contains(&format!("3:{h_gamma}| gamma")));
        assert!(read_out.content.contains("[truncated: showing lines 2..3 of 4]"));

        // Hashline edit: replace lines 2..3, insert_before line 1, insert_after line 4
        let h_alpha = compute_line_hash("alpha");
        let h_delta = compute_line_hash("delta");
        let edit_out = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "sample.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": h_alpha,
                            "operation": "insert_before",
                            "new_content": "header"
                        },
                        {
                            "start_line": 2,
                            "start_hash": h_beta,
                            "end_line": 3,
                            "end_hash": h_gamma,
                            "operation": "replace",
                            "new_content": "BETA\nGAMMA"
                        },
                        {
                            "start_line": 4,
                            "start_hash": h_delta,
                            "operation": "insert_after",
                            "new_content": "footer"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!edit_out.is_error);
        assert_eq!(
            fs::read_to_string(&file_path).unwrap(),
            "header\nalpha\nBETA\nGAMMA\ndelta\nfooter\n"
        );

        // Hash drift rejection must return CoreError::Conflict with ZERO disk mutation
        let before = fs::read_to_string(&file_path).unwrap();
        let err = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "sample.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": compute_line_hash("header"),
                            "operation": "delete"
                        },
                        {
                            "start_line": 2,
                            "start_hash": "deadbe",
                            "operation": "replace",
                            "new_content": "oops"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&file_path).unwrap(), before);
    }

    #[tokio::test]
    async fn hashline_edit_rejects_overlapping_ranges_without_mutation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("overlap.txt");
        fs::write(&file, "l1\nl2\nl3\n").unwrap();
        let ctx = test_ctx(dir.path());

        let err = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "overlap.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": compute_line_hash("l1"),
                            "end_line": 2,
                            "end_hash": compute_line_hash("l2"),
                            "operation": "replace",
                            "new_content": "x"
                        },
                        {
                            "start_line": 2,
                            "start_hash": compute_line_hash("l2"),
                            "operation": "delete"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&file).unwrap(), "l1\nl2\nl3\n");
    }

    #[tokio::test]
    async fn write_tool_atomic_create_overwrite_and_readonly() {
        let dir = tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let tool = WriteTool::new();

        let res = tool
            .execute(
                json!({
                    "path": "nested/dir/hello.txt",
                    "content": "world\n"
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!res.is_error);
        assert_eq!(res.metadata["created"], json!(true));
        assert_eq!(
            fs::read_to_string(dir.path().join("nested/dir/hello.txt")).unwrap(),
            "world\n"
        );

        let err_no_overwrite = tool
            .execute(
                json!({
                    "path": "nested/dir/hello.txt",
                    "content": "new",
                    "overwrite": false
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_no_overwrite, qioqio_core::CoreError::Conflict(_)));

        let ro_ctx = ctx.with_read_only(true);
        let ro_err = tool
            .execute(json!({"path": "a.txt", "content": "x"}), &ro_ctx)
            .await
            .unwrap_err();
        assert!(matches!(ro_err, qioqio_core::CoreError::SafetyViolation(_)));
    }

    #[tokio::test]
    async fn path_traversal_symlinks_dangling_and_sandbox_paths_blocked() {
        let outer = tempdir().unwrap();
        let ws = outer.path().join("ws");
        let outside = outer.path().join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "topsecret").unwrap();
        fs::write(ws.join(".env"), "KEY=1").unwrap();
        fs::write(ws.join("ok.txt"), "safe").unwrap();

        // Symlink pointing outside workspace
        symlink(&outside, ws.join("escape_link")).unwrap();
        // Dangling symlink pointing outside workspace
        symlink(outside.join("nonexistent.txt"), ws.join("dangling")).unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb1".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![ws.join("writable")],
            denied_paths: vec![ws.join(".env")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let read = ReadTool::new();
        // .. escape
        assert!(read.execute(json!({"path": "../outside/secret.txt"}), &ctx).await.is_err());
        // Symlink escape
        assert!(read.execute(json!({"path": "escape_link/secret.txt"}), &ctx).await.is_err());
        // Symlink + .. escape
        assert!(read.execute(json!({"path": "escape_link/../outside/secret.txt"}), &ctx).await.is_err());
        // NUL byte
        assert!(read.execute(json!({"path": "ok.txt\0bad"}), &ctx).await.is_err());
        // Denied path
        assert!(read.execute(json!({"path": ".env"}), &ctx).await.is_err());
        // Allowed read
        assert!(read.execute(json!({"path": "ok.txt"}), &ctx).await.is_ok());

        let write = WriteTool::new();
        // Dangling symlink write blocked
        assert!(write.execute(json!({"path": "dangling", "content": "x"}), &ctx).await.is_err());
        // Outside writable_paths blocked
        assert!(write.execute(json!({"path": "ok.txt", "content": "x"}), &ctx).await.is_err());
        // Inside writable_paths allowed
        assert!(write.execute(json!({"path": "writable/good.txt", "content": "x"}), &ctx).await.is_ok());
    }

    #[tokio::test]
    async fn apply_patch_multi_file_create_delete_and_full_rollback_on_mismatch() {
        let dir = tempdir().unwrap();
        let f1 = dir.path().join("one.txt");
        let f2 = dir.path().join("two.txt");
        let f_del = dir.path().join("obsolete.txt");
        fs::write(&f1, "a\nb\nc\nd\ne\nf\n").unwrap();
        fs::write(&f2, "hello\nworld\n").unwrap();
        fs::write(&f_del, "bye\n").unwrap();

        let ctx = test_ctx(dir.path());
        let tool = ApplyPatchTool::new();

        // Failing multi-file patch: file 1 is valid, file 2 hunk mismatches -> ZERO mutation to file 1
        let bad_patch = "\
--- a/one.txt
+++ b/one.txt
@@ -1,2 +1,2 @@
 a
-b
+B
--- a/two.txt
+++ b/two.txt
@@ -1,2 +1,2 @@
 hello
-WRONG_LINE
+WORLD
";
        let err = tool.execute(json!({"patch": bad_patch}), &ctx).await.unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&f1).unwrap(), "a\nb\nc\nd\ne\nf\n");
        assert_eq!(fs::read_to_string(&f2).unwrap(), "hello\nworld\n");

        // Valid multi-file + multi-hunk + create + delete patch
        let good_patch = "\
--- a/one.txt
+++ b/one.txt
@@ -1,2 +1,2 @@
 a
-b
+B
@@ -5,2 +5,2 @@
 e
-f
+F
--- /dev/null
+++ b/created.txt
@@ -0,0 +1,2 @@
+line1
+line2
--- a/obsolete.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let ok = tool.execute(json!({"patch": good_patch}), &ctx).await.unwrap();
        assert!(!ok.is_error);
        assert_eq!(fs::read_to_string(&f1).unwrap(), "a\nB\nc\nd\ne\nF\n");
        assert_eq!(
            fs::read_to_string(dir.path().join("created.txt")).unwrap(),
            "line1\nline2\n"
        );
        assert!(!f_del.exists());

        // Traversal in patch header blocked
        let evil_patch = "\
--- a/../../evil.txt
+++ b/../../evil.txt
@@ -0,0 +1 @@
+pwn
";
        assert!(tool.execute(json!({"patch": evil_patch, "strip_prefix": 1}), &ctx).await.is_err());
    }

    #[tokio::test]
    async fn read_and_hashline_edit_preserves_crlf_and_no_trailing_newline() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("crlf.txt");
        fs::write(&file, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").unwrap();

        let ctx = test_ctx(dir.path());
        let read_out = ReadTool::new()
            .execute(json!({"path": "crlf.txt"}), &ctx)
            .await
            .unwrap();
        assert!(!read_out.is_error);
        // ReadTool hashes clean line text without trailing '\r'
        let h_alpha = compute_line_hash("alpha");
        let h_beta = compute_line_hash("beta");
        let h_gamma = compute_line_hash("gamma");
        let h_delta = compute_line_hash("delta");
        assert!(read_out.content.contains(&format!("1:{h_alpha}| alpha")));
        assert!(read_out.content.contains(&format!("2:{h_beta}| beta")));
        assert!(!read_out.content.contains('\r'));

        // Replace + insert_after (with CRLF in new_content too) + delete on CRLF file
        let edit_out = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf.txt",
                    "edits": [
                        {
                            "start_line": 2,
                            "start_hash": h_beta,
                            "operation": "replace",
                            "new_content": "BETA\r\nBETA2"
                        },
                        {
                            "start_line": 3,
                            "start_hash": h_gamma,
                            "operation": "delete"
                        },
                        {
                            "start_line": 4,
                            "start_hash": h_delta,
                            "operation": "insert_after",
                            "new_content": "omega\nzeta"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!edit_out.is_error);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "alpha\r\nBETA\r\nBETA2\r\ndelta\r\nomega\r\nzeta\r\n"
        );

        // No-trailing-newline CRLF file: replace, insert_after, delete preserve CRLF & lack of trailing newline
        let no_nl_file = dir.path().join("crlf_no_nl.txt");
        fs::write(&no_nl_file, "one\r\ntwo\r\nthree").unwrap();

        let step1 = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf_no_nl.txt",
                    "edits": [
                        {
                            "start_line": 2,
                            "start_hash": compute_line_hash("two"),
                            "operation": "replace",
                            "new_content": "TWO"
                        },
                        {
                            "start_line": 3,
                            "start_hash": compute_line_hash("three"),
                            "operation": "insert_after",
                            "new_content": "four"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!step1.is_error);
        assert_eq!(
            fs::read_to_string(&no_nl_file).unwrap(),
            "one\r\nTWO\r\nthree\r\nfour"
        );

        let step2 = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf_no_nl.txt",
                    "edits": [
                        {
                            "start_line": 4,
                            "start_hash": compute_line_hash("four"),
                            "operation": "delete"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!step2.is_error);
        assert_eq!(
            fs::read_to_string(&no_nl_file).unwrap(),
            "one\r\nTWO\r\nthree"
        );
    }

    #[tokio::test]
    async fn apply_patch_preserves_crlf_line_endings() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("win.txt");
        fs::write(&file, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").unwrap();

        let no_nl = dir.path().join("win_no_nl.txt");
        fs::write(&no_nl, "first\r\nsecond").unwrap();

        let ctx = test_ctx(dir.path());
        let patch = "\
--- a/win.txt
+++ b/win.txt
@@ -1,4 +1,5 @@
 alpha
-beta
+BETA
+BETA_EXTRA
 gamma
 delta
--- a/win_no_nl.txt
+++ b/win_no_nl.txt
@@ -1,2 +1,2 @@
 first
-second
\\ No newline at end of file
+SECOND
\\ No newline at end of file
";
        let out = ApplyPatchTool::new()
            .execute(json!({"patch": patch}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "alpha\r\nBETA\r\nBETA_EXTRA\r\ngamma\r\ndelta\r\n"
        );
        assert_eq!(
            fs::read_to_string(&no_nl).unwrap(),
            "first\r\nSECOND"
        );
    }

    #[tokio::test]
    async fn read_only_rootfs_with_empty_writable_paths_blocks_writes_only() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        fs::write(ws.join("existing.txt"), "hello\n").unwrap();

        let mut ctx = test_ctx(ws);
        let mut metadata = BTreeMap::new();
        metadata.insert("qioqio.read_only_rootfs".to_owned(), json!(true));
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-ro".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.to_path_buf(),
            work_dir: ws.to_path_buf(),
            branch: None,
            container_id: None,
            writable_paths: Vec::new(),
            denied_paths: Vec::new(),
            network_allowed: false,
            metadata,
        });

        let read_resolved = resolve_workspace_path("read", "existing.txt", &ctx, false, false);
        assert!(read_resolved.is_ok());

        let write_err = resolve_workspace_path("write", "new.txt", &ctx, true, true).unwrap_err();
        let core_err: qioqio_core::CoreError = write_err.into();
        assert!(matches!(core_err, qioqio_core::CoreError::SafetyViolation(_)));

        let exec_err = WriteTool::new()
            .execute(json!({"path": "new.txt", "content": "nope"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(exec_err, qioqio_core::CoreError::SafetyViolation(_)));
        assert!(!ws.join("new.txt").exists());
    }

    #[tokio::test]
    async fn git_worktree_subpath_writable_paths_blocks_outside_and_parent_escape() {
        let dir = tempdir().unwrap();
        let ws = fs::canonicalize(dir.path()).unwrap();
        let wt = ws.join(".qioqio-worktrees/wt1");
        fs::create_dir_all(wt.join("reports")).unwrap();
        fs::create_dir_all(wt.join("src")).unwrap();

        let mut ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.clone())
            .with_work_dir(wt.clone());
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "wt1".to_owned(),
            kind: SandboxKind::GitWorktree,
            workspace_root: ws.clone(),
            work_dir: wt.clone(),
            branch: Some("qioqio/wt1".to_owned()),
            container_id: None,
            writable_paths: vec![wt.join("reports")],
            denied_paths: Vec::new(),
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        assert!(resolve_workspace_path("write", "reports/out.md", &ctx, true, true).is_ok());
        assert!(resolve_workspace_path("write", "src/main.rs", &ctx, true, true).is_err());
        assert!(resolve_workspace_path("write", "../../escaped.txt", &ctx, true, true).is_err());
    }
}
