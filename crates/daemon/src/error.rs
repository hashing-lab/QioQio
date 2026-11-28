use thiserror::Error;

/// Unified error type for `qioqio-daemon` protocol, transport, IPC, and host operations.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// Underlying OS I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON frame serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Malformed frame, unsupported protocol version, or oversized NDJSON line.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Missing or invalid authentication token.
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Client exceeded the failed-handshake rate limit.
    #[error("rate limited: {0}")]
    RateLimited(String),

    /// Fail-Closed security policy rejected an unsafe configuration.
    #[error("insecure configuration: {0}")]
    InsecureConfig(String),

    /// Local IPC endpoint is already actively owned by another daemon.
    #[error("address already in use: {0}")]
    AddressInUse(String),

    /// Invalid URI, pipe name, or socket target.
    #[error("invalid target: {0}")]
    InvalidTarget(String),

    /// Session backend or downstream webhook error.
    #[error("backend error: {0}")]
    Backend(String),

    /// Underlying transport closed before completing the operation.
    #[error("transport closed")]
    TransportClosed,

    /// Operation exceeded its configured deadline.
    #[error("timeout: {0}")]
    Timeout(String),

    /// Unsupported feature or URI scheme.
    #[error("unsupported: {0}")]
    Unsupported(String),
}

/// Convenient result alias for `qioqio-daemon`.
pub type DaemonResult<T> = Result<T, DaemonError>;
