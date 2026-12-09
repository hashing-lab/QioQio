//! qioqio-contract — QioQio canonical API 契约（Stage 9.0）。
//!
//! 全 workspace 唯一的 canonical serde 类型来源：
//! - [`version`]：契约版本与 HTTP 头常量；
//! - [`ports`]：`PortsConfig` 默认值（**全 workspace 端口数字唯一来源**）与校验；
//! - [`error`]：`ApiError` 统一错误信封；
//! - [`api`]：契约文档 §1–§3 的全部 canonical DTO。
//!
//! 本 crate **零内部依赖**、不依赖 tokio/tauri/gateway，不做任何 I/O；
//! 任何其他 crate 都可以依赖它，它不依赖任何人（stage-9 迁移计划 §4.2 规则 1）。

pub mod api;
pub mod error;
pub mod ports;
pub mod schedule;
pub mod version;

pub use api::*;
pub use error::{ApiError, codes};
pub use ports::{
    BIND_HOST, DEFAULT_CONTROL_PORT, DEFAULT_FRONTEND_PORT, DEFAULT_GATEWAY_PORT,
    DEFAULT_LAUNCH_POOL, DEFAULT_MITM_PORT, DEFAULT_SOCKS_PORT, DEFAULT_UPSTREAM, MAX_PORT,
    MIN_PORT, PortViolation, PortsConfig, UpstreamSpec, parse_upstream_str,
};
pub use schedule::*;
pub use version::{CONTRACT_HEADER, CONTRACT_HEADER_VALUE, CONTRACT_VERSION};
