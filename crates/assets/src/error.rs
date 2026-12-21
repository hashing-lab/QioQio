use thiserror::Error;

/// Domain-agnostic error hierarchy for `qioqio-assets`.
#[derive(Debug, Error)]
pub enum AssetError {
    #[error("asset not found: {0}")]
    NotFound(String),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("blob size {size_bytes} bytes exceeds limit of {max_bytes} bytes")]
    SizeLimitExceeded { size_bytes: u64, max_bytes: u64 },

    #[error("promotion of secret asset '{asset_id}' to '{target}' is strictly forbidden")]
    SecretPromotionForbidden { asset_id: String, target: String },

    #[error("scope violation: {0}")]
    ScopeViolation(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub type AssetResult<T> = Result<T, AssetError>;
