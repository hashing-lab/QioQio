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

pub const APP_NAME: &str = "qioqio";
