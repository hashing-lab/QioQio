use qioqio_core::CoreError;
use thiserror::Error;

pub type AdapterResult<T> = Result<T, AdapterError>;

#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("ACP error: {0}")]
    Acp(String),

    #[error("MCP error: {0}")]
    Mcp(String),

    #[error("process error: {0}")]
    Process(String),

    #[error("timeout: {0}")]
    Timeout(String),

    #[error("cancelled")]
    Cancelled,

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Core(#[from] CoreError),
}

impl From<AdapterError> for CoreError {
    fn from(err: AdapterError) -> Self {
        match err {
            AdapterError::Cancelled => CoreError::Cancelled,
            AdapterError::Timeout(msg) => CoreError::BudgetExceeded(msg),
            AdapterError::Core(core_err) => core_err,
            AdapterError::Serialization(ser_err) => CoreError::Serialization(ser_err),
            AdapterError::Io(io_err) => CoreError::Io(io_err),
            AdapterError::Acp(msg)
            | AdapterError::Mcp(msg)
            | AdapterError::Process(msg)
            | AdapterError::InvalidConfig(msg) => CoreError::InvalidState(msg),
        }
    }
}
