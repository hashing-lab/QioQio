//! 网关错误类型（bind/TLS/上游连接级；请求级失败一律以显式 HTTP 状态回给客户端）。

use qioqio_contract::PortViolation;

/// crate 级错误。
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// 配置不合法（bind 前校验，含 [`PortViolation`] 明细）。
    #[error("configuration invalid: {0:?}")]
    Config(Vec<PortViolation>),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls error: {0}")]
    Tls(#[from] rustls::Error),
    /// 上游连接/隧道失败（对应 502）。
    #[error("upstream error: {0}")]
    Upstream(String),
    /// 内部 MITM 链路失败（对应 502 fail-closed）。
    #[error("mitm error: {0}")]
    Mitm(String),
    /// 操作超时（连接/握手/应答窗口）。
    #[error("operation timed out")]
    Timeout,
    #[error("ca material error: {0}")]
    Ca(String),
    #[error("{0}")]
    Other(String),
}

impl From<tokio::time::error::Elapsed> for GatewayError {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        GatewayError::Timeout
    }
}

pub type Result<T> = std::result::Result<T, GatewayError>;
