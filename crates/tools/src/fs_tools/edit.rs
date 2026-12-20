use std::fs;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};

use super::{atomic_write_bytes, build_object_schema, resolve_workspace_path};

#[derive(Debug, Clone, Deserialize)]
struct EditReplacement {
    #[serde(alias = "oldText", alias = "old_string")]
    old_text: String,
    #[serde(alias = "newText", alias = "new_string")]
    new_text: String,
}

#[derive(Debug, Deserialize)]
struct EditArgs {
    #[serde(alias = "file_path")]
    path: String,
    #[serde(default)]
    edits: Vec<EditReplacement>,
    #[serde(default, alias = "oldText", alias = "old_string")]
    old_text: Option<String>,
    #[serde(default, alias = "newText", alias = "new_string")]
    new_text: Option<String>,
}

impl EditArgs {
    fn into_replacements(mut self) -> ToolsResult<(String, Vec<EditReplacement>)> {
        if self.edits.is_empty()
            && let (Some(old_text), Some(new_text)) = (self.old_text.take(), self.new_text.take())
        {
            self.edits.push(EditReplacement { old_text, new_text });
        }
        if self.edits.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "edit".to_owned(),
                message: "edits array must contain at least one {old_text, new_text} item"
                    .to_owned(),
            });
        }
        Ok((self.path, self.edits))
    }
}

fn uses_crlf(text: &str) -> bool {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count();
    crlf > 0 && crlf * 2 >= lf
}

fn normalize_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn apply_replacements_to_text(
    original: &str,
    path_label: &str,
    replacements: &[EditReplacement],
) -> ToolsResult<(String, usize)> {
    if replacements.is_empty() {
        return Err(ToolError::InvalidInput {
            tool: "edit".to_owned(),
            message: "edits array must contain at least one replacement".to_owned(),
        });
    }

    let orig_crlf = uses_crlf(original);
    let norm_orig = normalize_lf(original);

    struct MatchedSpan {
        start: usize,
        end: usize,
        replacement: String,
    }

    let mut matched = Vec::with_capacity(replacements.len());
    for (idx, item) in replacements.iter().enumerate() {
        let needle = normalize_lf(&item.old_text);
        if needle.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "edit".to_owned(),
                message: format!("edit[{idx}].old_text must not be empty"),
            });
        }

        let hits: Vec<usize> = norm_orig.match_indices(&needle).map(|(pos, _)| pos).collect();
        match hits.len() {
            0 => {
                let preview: String = needle.chars().take(80).collect();
                return Err(ToolError::Conflict {
                    tool: "edit".to_owned(),
                    message: format!(
                        "edit[{idx}] old_text not found in '{path_label}': {:?}",
                        preview
                    ),
                });
            }
            1 => {
                let start = hits[0];
                let end = start + needle.len();
                matched.push(MatchedSpan {
                    start,
                    end,
                    replacement: normalize_lf(&item.new_text),
                });
            }
            count => {
                let preview: String = needle.chars().take(80).collect();
                return Err(ToolError::Conflict {
                    tool: "edit".to_owned(),
                    message: format!(
                        "edit[{idx}] old_text matched {count} times in '{path_label}' ({:?}); include more surrounding context to make it unique",
                        preview
                    ),
                });
            }
        }
    }

    matched.sort_by_key(|m| (m.start, m.end));
    for pair in matched.windows(2) {
        if pair[0].end > pair[1].start {
            return Err(ToolError::Conflict {
                tool: "edit".to_owned(),
                message: format!(
                    "overlapping edit spans in '{path_label}' ({}..{} and {}..{})",
                    pair[0].start, pair[0].end, pair[1].start, pair[1].end
                ),
            });
        }
    }

    let mut updated = norm_orig;
    let count = matched.len();
    for span in matched.into_iter().rev() {
        updated.replace_range(span.start..span.end, &span.replacement);
    }

    let final_text = if orig_crlf {
        updated.replace('\n', "\r\n")
    } else {
        updated
    };

    Ok((final_text, count))
}

/// Applies an `edit` tool payload against `original` text in memory (used by preflight guards).
pub fn preview_edit_text(original: &str, args: &Value) -> ToolsResult<String> {
    let parsed: EditArgs =
        serde_json::from_value(args.clone()).map_err(|e| ToolError::InvalidInput {
            tool: "edit".to_owned(),
            message: format!("invalid edit args: {e}"),
        })?;
    let (path, replacements) = parsed.into_replacements()?;
    let (updated, _) = apply_replacements_to_text(original, &path, &replacements)?;
    Ok(updated)
}

#[derive(Debug, Default)]
pub struct EditTool;

impl EditTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        let edit_item_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["old_text", "new_text"],
            "properties": {
                "new_text": {
                    "type": "string",
                    "description": "Replacement text for old_text (use empty string to delete matched text)."
                },
                "old_text": {
                    "type": "string",
                    "description": "Exact text to locate in the original file. Must be non-empty, unique in the file, and non-overlapping with other edits."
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
                        "description": "One or more non-overlapping exact replacements matched against the original file."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "description": "Target existing file path within the workspace (cannot create new files; use 'write' for new files)."
                    }),
                ),
            ],
            &["path", "edits"],
        );
        ToolSpec::new(
            "edit",
            "Apply atomic exact text replacements to an existing file within the workspace (supports multiple disjoint edits in one call; cannot create new files).",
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
                tool: "edit".to_owned(),
                action: "edit file".to_owned(),
            }
            .into());
        }

        let parsed: EditArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "edit".to_owned(),
                message: e.to_string(),
            })?;
        let (path, replacements) = parsed.into_replacements()?;

        // allow_create = false: edit strictly operates on existing files only.
        let resolved = resolve_workspace_path("edit", &path, ctx, false, true)?;
        if !resolved.exists() {
            return Err(ToolError::NotFound {
                tool: "edit".to_owned(),
                target: resolved.display().to_string(),
            }
            .into());
        }
        if fs::metadata(&resolved)?.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "edit".to_owned(),
                message: format!("'{}' is a directory", path),
            }
            .into());
        }

        let raw_bytes = fs::read(&resolved)?;
        let original = String::from_utf8(raw_bytes).map_err(|_| ToolError::InvalidInput {
            tool: "edit".to_owned(),
            message: format!("file '{}' is not valid UTF-8", path),
        })?;

        let (updated, edits_applied) =
            apply_replacements_to_text(&original, &path, &replacements)?;
        let out_bytes = updated.as_bytes();
        atomic_write_bytes(&resolved, out_bytes)?;

        Ok(ToolOutput::ok(format!(
            "applied {} edit(s) to {} ({} bytes)",
            edits_applied,
            resolved.display(),
            out_bytes.len()
        ))
        .with_metadata("path", json!(resolved.display().to_string()))
        .with_metadata("edits_applied", json!(edits_applied))
        .with_metadata("bytes_written", json!(out_bytes.len())))
    }
}
