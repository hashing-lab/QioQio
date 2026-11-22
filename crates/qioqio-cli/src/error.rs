//! qioqio CLI 错误与退出码。
//!
//! 退出码（与控制面不可达/操作失败语义对齐）：
//! - `0` 成功；
//! - `1` 用法错误 / 本地失败；
//! - `2` Control API 不可达；
//! - `3` Control API 返回错误（4xx/5xx 信封原样打印）。

/// CLI 错误。
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// 用法错误（参数缺失/非法）。
    #[error("{0}")]
    Usage(String),
    /// Control API 不可达 / 响应异常。
    #[error("{0}")]
    Unreachable(String),
    /// 客户端层错误（响应解析失败等）。
    #[error("{0}")]
    Client(#[from] crate::client::ClientError),
    /// Control API 返回错误信封（已带 contractVersion）。
    #[error("control API returned {status}: {body}")]
    Api {
        /// HTTP 状态码。
        status: u16,
        /// 响应 body 原文（JSON 信封）。
        body: String,
    },
    /// 本地路径失败（ca init / 文件 I/O）。
    #[error("{0}")]
    Local(String),
}

impl CliError {
    /// 进程退出码。
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Local(_) => 1,
            // Io = 连接失败；Unreachable = 不可达；Malformed = 响应异常（归 2）。
            Self::Client(_) | Self::Unreachable(_) => 2,
            Self::Api { .. } => 3,
        }
    }
}
