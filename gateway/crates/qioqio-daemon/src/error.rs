//! daemon 错误类型。
//!
//! 所有失败路径显式返回；绝不把敏感材料（token/provider key/prompt）放进
//! 错误文本。

use qioqio_contract::PortViolation;

/// daemon 顶层错误。
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// 文件系统 / 网络 I/O 失败。
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// 配置文件损坏或非法（内容级）。
    #[error("config: {0}")]
    Config(String),
    /// 端口校验冲突（`Vec<PortViolation>` 以 409 冲突详情返回）。
    #[error("port violations: {0:?}")]
    Ports(Vec<PortViolation>),
    /// 单条端口违规（upstream 解析等；手工包装，无 Display 委托）。
    #[error("port violation")]
    PortViolation(PortViolation),
    /// JSON 序列化/反序列化失败。
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// 策略存储装载失败。
    #[error("policy: {0}")]
    Policy(String),
    /// gateway bind/装配失败。
    #[error("gateway: {0}")]
    Gateway(#[from] qioqio_gateway::GatewayError),
    /// platform 层（CA 存储/进程身份）失败。
    #[error("platform: {0}")]
    Platform(#[from] qioqio_platform::PlatformError),
    /// 单实例锁被其他进程持有。
    #[error("another daemon instance holds the lock (pid {pid})")]
    InstanceHeld {
        /// 持锁进程 pid（审计用）。
        pid: u32,
    },
    /// 其他显式失败。
    #[error("{0}")]
    Other(String),
}

/// daemon 便捷 Result。
pub type Result<T> = std::result::Result<T, DaemonError>;
