use std::fs;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;

use super::{
    atomic_write_bytes, build_object_schema, compute_line_hash, join_logical_lines,
    resolve_workspace_path, split_logical_lines,
};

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
