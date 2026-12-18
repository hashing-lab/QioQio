use thiserror::Error;

/// Domain-agnostic error hierarchy for `qioqio-facts`.
#[derive(Debug, Error)]
pub enum FactError {
    #[error("fact not found: {0}")]
    NotFound(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("epistemic gate rejected write: {0}")]
    EpistemicRejected(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("pack integrity check failed: {0}")]
    PackIntegrity(String),

    #[error("storage unavailable: {0}")]
    Storage(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub type FactResult<T> = Result<T, FactError>;
