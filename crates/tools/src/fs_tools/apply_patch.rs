use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};

use super::diff::{ApplyPatchArgs, DiffLine, parse_unified_diff};
use super::{
    LineEnding, atomic_write_bytes, build_object_schema, join_logical_lines, resolve_workspace_path,
    split_logical_lines,
};

// ============================================================================
// ApplyPatchTool
// ============================================================================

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
