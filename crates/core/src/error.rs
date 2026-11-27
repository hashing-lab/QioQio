use crate::types::HookStage;
use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("event log error: {0}")]
    EventLog(String),

    #[error("plugin '{plugin_id}' error: {message}")]
    Plugin { plugin_id: String, message: String },

    #[error("hook blocked at {stage:?} by plugin '{plugin_id}': {reason}")]
    HookBlocked {
        stage: HookStage,
        plugin_id: String,
        reason: String,
    },

    #[error("tool '{tool_name}' error: {message}")]
    Tool { tool_name: String, message: String },

    #[error("model error: {0}")]
    Model(String),

    #[error("sandbox error: {0}")]
    Sandbox(String),

    #[error("blackboard error: {0}")]
    Blackboard(String),

    #[error("safety violation: {0}")]
    SafetyViolation(String),

    #[error("budget exceeded: {0}")]
    BudgetExceeded(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("cancelled")]
    Cancelled,

    #[error("invalid state: {0}")]
    InvalidState(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl CoreError {
    pub fn plugin(plugin_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Plugin {
            plugin_id: plugin_id.into(),
            message: message.into(),
        }
    }

    pub fn tool(tool_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Tool {
            tool_name: tool_name.into(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn core_error_display_and_constructors() {
        assert_send_sync::<CoreError>();

        let p = CoreError::plugin("m01", "init failed");
        assert_eq!(p.to_string(), "plugin 'm01' error: init failed");

        let t = CoreError::tool("read", "permission denied");
        assert_eq!(t.to_string(), "tool 'read' error: permission denied");

        let b = CoreError::HookBlocked {
            stage: HookStage::OnStop,
            plugin_id: "m07".to_owned(),
            reason: "tests failed".to_owned(),
        };
        assert_eq!(
            b.to_string(),
            "hook blocked at OnStop by plugin 'm07': tests failed"
        );
    }
}
