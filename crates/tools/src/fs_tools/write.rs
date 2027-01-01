use std::fs;
use std::io::Write;
use std::path::Path;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::error::{ToolError, ToolsResult};

use super::{build_object_schema, resolve_workspace_path};

pub(crate) fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> ToolsResult<()> {
    let parent = target.parent().ok_or_else(|| ToolError::InvalidInput {
        tool: "fs".to_owned(),
        message: format!("path '{}' has no parent directory", target.display()),
    })?;
    let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    if let Some(perms) = existing_perms {
        let _ = tmp.as_file().set_permissions(perms);
    }
    tmp.persist(target).map_err(|e| ToolError::Io(e.error))?;
    Ok(())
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
