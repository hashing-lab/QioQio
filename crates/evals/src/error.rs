use std::path::PathBuf;

use thiserror::Error;

pub type EvalResult<T> = Result<T, EvalError>;

#[derive(Debug, Error)]
pub enum EvalError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("profile error: {0}")]
    Profile(#[from] qioqio_profiles::ProfileError),

    #[error("core error: {0}")]
    Core(#[from] qioqio_core::CoreError),

    #[error("invalid manifest ({path}): {message}")]
    InvalidManifest { path: PathBuf, message: String },

    #[error("evaluation execution error: {0}")]
    Execution(String),
}

impl EvalError {
    pub fn invalid_manifest(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::InvalidManifest {
            path: path.into(),
            message: message.into(),
        }
    }
}
