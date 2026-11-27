use std::path::PathBuf;

use qioqio_core::CoreError;
use thiserror::Error;

pub type ToolsResult<T> = Result<T, ToolError>;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid input for tool '{tool}': {message}")]
    InvalidInput { tool: String, message: String },

    #[error("path traversal blocked in tool '{tool}' for '{path}': {reason}")]
    PathTraversal {
        tool: String,
        path: PathBuf,
        reason: String,
    },

    #[error("safety violation in tool '{tool}': {action} is forbidden in read-only context")]
    ContextReadOnlyViolation { tool: String, action: String },

    #[error("tool '{tool}' rejected in read-only mode: {reason}")]
    ReadOnlyModeRejected { tool: String, reason: String },

    #[error(
        "hash conflict in '{path}' at line {line}: expected '{expected}', found '{actual}'"
    )]
    HashConflict {
        path: PathBuf,
        line: usize,
        expected: String,
        actual: String,
    },

    #[error("patch mismatch in '{path}' at hunk {hunk}: {reason}")]
    PatchMismatch {
        path: PathBuf,
        hunk: usize,
        reason: String,
    },

    #[error("conflict in tool '{tool}': {message}")]
    Conflict { tool: String, message: String },

    #[error("binary '{binary}' not found for tool '{tool}' (candidates: {candidates:?})")]
    BinaryNotFound {
        tool: String,
        binary: String,
        candidates: Vec<String>,
    },

    #[error("tool '{tool}' timed out after {timeout_ms}ms")]
    Timeout { tool: String, timeout_ms: u64 },

    #[error("step limit exceeded in tool '{tool}': requested {requested} steps, max {limit}")]
    StepLimitExceeded {
        tool: String,
        requested: usize,
        limit: usize,
    },

    #[error("recursion limit exceeded in tool '{tool}': depth {depth} >= max {max_depth}")]
    RecursionLimit {
        tool: String,
        depth: usize,
        max_depth: usize,
    },

    #[error("not found in tool '{tool}': {target}")]
    NotFound { tool: String, target: String },

    #[error("sandbox error: {0}")]
    Sandbox(String),

    #[error("tool execution cancelled")]
    Cancelled,

    #[error("regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<ToolError> for CoreError {
    fn from(err: ToolError) -> Self {
        match err {
            ToolError::InvalidInput { tool, message } => Self::Tool {
                tool_name: tool,
                message,
            },
            ToolError::PathTraversal { tool, path, reason } => Self::Tool {
                tool_name: tool,
                message: format!("path '{}' blocked: {reason}", path.display()),
            },
            ToolError::ContextReadOnlyViolation { tool, action } => Self::SafetyViolation(format!(
                "tool '{tool}' attempted '{action}' in read-only context"
            )),
            ToolError::ReadOnlyModeRejected { tool, reason } => Self::Tool {
                tool_name: tool,
                message: reason,
            },
            ToolError::HashConflict { .. }
            | ToolError::PatchMismatch { .. }
            | ToolError::Conflict { .. } => Self::Conflict(err.to_string()),
            ToolError::BinaryNotFound { ref tool, .. } | ToolError::Timeout { ref tool, .. } => {
                let tool_name = tool.clone();
                Self::Tool {
                    tool_name,
                    message: err.to_string(),
                }
            }
            ToolError::StepLimitExceeded { ref tool, .. }
            | ToolError::RecursionLimit { ref tool, .. } => {
                let tool_name = tool.clone();
                Self::Tool {
                    tool_name,
                    message: err.to_string(),
                }
            }
            ToolError::NotFound { tool, target } => Self::NotFound(format!("{tool}: {target}")),
            ToolError::Sandbox(msg) => Self::Sandbox(msg),
            ToolError::Cancelled => Self::Cancelled,
            ToolError::Regex(e) => Self::Tool {
                tool_name: "regex".to_owned(),
                message: e.to_string(),
            },
            ToolError::Json(e) => Self::Serialization(e),
            ToolError::Io(e) => Self::Io(e),
        }
    }
}

pub(crate) fn is_fatal_core_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::SafetyViolation(_)
            | CoreError::BudgetExceeded(_)
            | CoreError::HookBlocked { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_error_maps_to_expected_core_errors() {
        let invalid: CoreError = ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: "missing path".to_owned(),
        }
        .into();
        assert!(matches!(invalid, CoreError::Tool { tool_name, .. } if tool_name == "read"));

        let ro_ctx: CoreError = ToolError::ContextReadOnlyViolation {
            tool: "write".to_owned(),
            action: "overwrite".to_owned(),
        }
        .into();
        assert!(matches!(ro_ctx, CoreError::SafetyViolation(_)));

        let ro_mode: CoreError = ToolError::ReadOnlyModeRejected {
            tool: "code_mode".to_owned(),
            reason: "write step forbidden".to_owned(),
        }
        .into();
        assert!(matches!(ro_mode, CoreError::Tool { .. }));

        let conflict: CoreError = ToolError::HashConflict {
            path: PathBuf::from("a.rs"),
            line: 3,
            expected: "abcdef".to_owned(),
            actual: "123456".to_owned(),
        }
        .into();
        assert!(matches!(conflict, CoreError::Conflict(_)));

        let patch_err: CoreError = ToolError::PatchMismatch {
            path: PathBuf::from("a.rs"),
            hunk: 1,
            reason: "context mismatch".to_owned(),
        }
        .into();
        assert!(matches!(patch_err, CoreError::Conflict(_)));

        let bin_err: CoreError = ToolError::BinaryNotFound {
            tool: "ast_grep_wrapper".to_owned(),
            binary: "ast-grep".to_owned(),
            candidates: vec!["ast-grep".to_owned(), "sg".to_owned()],
        }
        .into();
        assert!(matches!(bin_err, CoreError::Tool { tool_name, .. } if tool_name == "ast_grep_wrapper"));

        let cancelled: CoreError = ToolError::Cancelled.into();
        assert!(matches!(cancelled, CoreError::Cancelled));

        let sandbox: CoreError = ToolError::Sandbox("no handle".to_owned()).into();
        assert!(matches!(sandbox, CoreError::Sandbox(_)));

        let step_limit: CoreError = ToolError::StepLimitExceeded {
            tool: "code_mode".to_owned(),
            requested: 100,
            limit: 64,
        }
        .into();
        assert!(matches!(step_limit, CoreError::Tool { .. }));

        let rec_limit: CoreError = ToolError::RecursionLimit {
            tool: "code_mode".to_owned(),
            depth: 1,
            max_depth: 1,
        }
        .into();
        assert!(matches!(rec_limit, CoreError::Tool { .. }));
    }
}
