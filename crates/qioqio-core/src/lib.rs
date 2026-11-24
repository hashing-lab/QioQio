//! qioqio-core：全 workspace 共享的基础类型。
//!
//! 桌面端（tauri）、CLI、capture/gateway 各 crate 都依赖这里，
//! 业务逻辑保持与 UI 无关。

pub mod config;
pub mod error;

pub use config::{AppConfig, LogLevel};
pub use error::{Error, Result};

/// 当前 crate 版本，供 tauri 命令 / CLI 展示。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 编译期注入的 Git Commit 短 SHA（不可用时为 `"unknown"`）。
pub const GIT_SHA: &str = env!("QIOQIO_GIT_SHA");

/// 编译期 Cargo Profile（`debug` / `release`）。
pub const BUILD_PROFILE: &str = env!("QIOQIO_BUILD_PROFILE");

/// 编译期 UNIX 秒级时间戳字符串。
pub const BUILD_TIMESTAMP: &str = env!("QIOQIO_BUILD_TIMESTAMP");

/// Control API 能力代次号（用于桌面壳与脚本识别旧版 Daemon）。
pub const DAEMON_API_REVISION: u32 = 13;

pub const APP_NAME: &str = "qioqio";

/// 返回编译期构建标识，如 `0.1.0+93abb7f.release`。
#[must_use]
pub fn build_id() -> String {
    format!("{VERSION}+{GIT_SHA}.{BUILD_PROFILE}")
}

/// 返回解析后的构建 UNIX 时间戳（秒）。
#[must_use]
pub fn build_timestamp_secs() -> u64 {
    BUILD_TIMESTAMP.parse::<u64>().unwrap_or(0)
}
