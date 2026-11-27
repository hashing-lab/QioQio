use qioqio_core::CoreError;

pub type SandboxResult<T> = Result<T, SandboxError>;

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("safety violation: {0}")]
    SafetyViolation(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invalid state: {0}")]
    InvalidState(String),

    #[error("sandbox error: {0}")]
    Sandbox(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{tool} command '{command}' failed (exit={exit_code:?}): {stderr}")]
    CommandFailed {
        tool: &'static str,
        command: String,
        exit_code: Option<i32>,
        stderr: String,
    },
}

impl From<SandboxError> for CoreError {
    fn from(err: SandboxError) -> Self {
        match err {
            SandboxError::SafetyViolation(msg) => CoreError::SafetyViolation(msg),
            SandboxError::NotFound(msg) => CoreError::NotFound(msg),
            SandboxError::Conflict(msg) => CoreError::Conflict(msg),
            SandboxError::InvalidState(msg) => CoreError::InvalidState(msg),
            SandboxError::Sandbox(msg) => CoreError::Sandbox(msg),
            SandboxError::Io(io_err) => CoreError::Io(io_err),
            other @ SandboxError::CommandFailed { .. } => CoreError::Sandbox(other.to_string()),
        }
    }
}
