use qioqio_core::{CoreError, HookStage};
use thiserror::Error;

pub type PluginResult<T> = Result<T, PluginError>;

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("plugin '{plugin_id}' configuration error: {message}")]
    Config { plugin_id: String, message: String },

    #[error("tool '{binary}' unavailable: {detail}")]
    ToolUnavailable { binary: String, detail: String },

    #[error("blackboard store error: {0}")]
    Blackboard(String),

    #[error("sandbox isolation error: {0}")]
    Sandbox(String),

    #[error("safety violation: {0}")]
    SafetyViolation(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("yaml error: {0}")]
    Yaml(#[from] yaml_serde::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("glob error: {0}")]
    Glob(#[from] globset::Error),

    #[error(transparent)]
    Core(#[from] CoreError),
}

impl PluginError {
    pub fn into_core(self, plugin_id: &str) -> CoreError {
        match self {
            Self::Core(err) => err,
            Self::SafetyViolation(msg) => CoreError::SafetyViolation(msg),
            Self::Blackboard(msg) => CoreError::Blackboard(msg),
            Self::Sandbox(msg) => CoreError::Sandbox(msg),
            Self::Io(err) => CoreError::Io(err),
            Self::Json(err) => CoreError::Serialization(err),
            Self::Config { plugin_id, message } => CoreError::plugin(plugin_id, message),
            other => CoreError::plugin(plugin_id, other.to_string()),
        }
    }

    pub fn hook_blocked(
        stage: HookStage,
        plugin_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> CoreError {
        CoreError::HookBlocked {
            stage,
            plugin_id: plugin_id.into(),
            reason: reason.into(),
        }
    }
}

impl From<PluginError> for CoreError {
    fn from(err: PluginError) -> Self {
        err.into_core("qioqio-plugins")
    }
}
