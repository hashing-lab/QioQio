//! qioqio-platform 错误类型。
//!
//! 语义基准：archive/python-legacy/router/system_proxy.py 的
//! `SystemProxyError` / `ExternalProxyChange`。外部修改必须让出所有权，
//! 绝不覆盖用户配置，因此 [`PlatformError::ExternalProxyChange`] 是一等错误。

use thiserror::Error;

/// 平台层错误。
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("scproxy helper failed: {0}")]
    ScProxy(String),
    #[error("networksetup failed (exit {code}): {detail}")]
    NetworkSetup { code: i32, detail: String },
    #[error("command {argv0} failed: {detail}")]
    Command { argv0: String, detail: String },
    #[error("journal error: {0}")]
    Journal(String),
    #[error("journal corrupt at {path}: {detail}")]
    JournalCorrupt { path: String, detail: String },
    #[error("journal generation mismatch: expected {expected}, current {current}")]
    GenerationMismatch { expected: u64, current: u64 },
    #[error("journal file lock is currently held: {0}")]
    LockHeld(String),
    #[error("frontend must bind loopback, got {0:?}")]
    NotLoopback(String),
    #[error("SOCKS takeover requires a listening SOCKS5 frontend port")]
    SocksNeedsPort,
    #[error("PAC or auto proxy discovery is active; refusing to take over: {0}")]
    PacConflict(String),
    #[error("no network service selected")]
    NoServiceSelected,
    #[error("proxy configuration was changed by another program: {0}")]
    ExternalProxyChange(String),
    #[error("invalid phase transition: {from} -> {to}")]
    InvalidPhase { from: String, to: String },
    #[error("invalid journal payload: {0}")]
    InvalidPayload(String),
    #[error("active transaction exists (owner pid {0}); recover the stale journal first")]
    ActiveTransactionOwned(u32),
    #[error("verify/startup probe failed: {0}")]
    VerifyFailed(String),
    #[error("ca private key mode must be 0600: {0}")]
    CaKeyPermissions(String),
    #[error("keychain operation failed: {0}")]
    Keychain(String),
    #[error("apply failed and rollback left errors: {0}")]
    RollbackIncomplete(String),
    #[error("{0}")]
    InProgress(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

/// 平台层 Result 别名。
pub type Result<T> = std::result::Result<T, PlatformError>;
