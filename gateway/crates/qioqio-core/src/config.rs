//! 应用配置模型。
//!
//! 序列化格式由使用方决定（桌面端存 JSON，CLI 可读 TOML），
//! 这里只定义结构。

use serde::{Deserialize, Serialize};

/// 日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        };
        f.write_str(s)
    }
}

/// 应用顶层配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    pub log_level: LogLevel,
    /// 捕获流量时是否包含 loopback。
    pub capture_loopback: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            log_level: LogLevel::Info,
            capture_loopback: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_serializes_to_json() {
        let json = serde_json::to_string(&AppConfig::default()).unwrap();
        assert!(json.contains(r#""log_level":"info""#));
    }

    #[test]
    fn log_level_display() {
        assert_eq!(LogLevel::Warn.to_string(), "warn");
    }
}
