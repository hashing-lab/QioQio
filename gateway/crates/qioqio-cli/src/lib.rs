//! qioqio CLI 库（`qioqio-cli` 二进制的实现面）。
//!
//! - [`client`]：Control API 阻塞客户端（loopback HTTP/1.1 + Bearer token）；
//! - [`paths`]：运行时布局解析与 Control 目标发现（与 daemon 同语义镜像）；
//! - [`ca`]：`ca init`/`ca info` 本地路径（daemon 停止时可用）；
//! - [`error`]：CLI 错误与退出码。
//!
//! CLI 不依赖 daemon crate（plan §4.2）；与 daemon 的路径形状一致性由
//! 双方单测对拍（同一 QIOQIO_HOME 布局）。

pub mod ca;
pub mod client;
pub mod error;
pub mod mcp;
pub mod paths;
pub mod recover;
pub mod shim;

pub use error::CliError;
