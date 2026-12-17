//! qioqio-daemon — QioQio 守护进程（唯一 composition root）。
//!
//! 职责（任务书 Stage 9.3）：
//! - 生命周期：单实例文件锁（PID + start time 校验）、config/settings
//!   load/save/migrate（原子 + 0600）、优雅关机、SIGTERM/SIGINT 优雅退出、
//!   结构化日志 + secret scrub；
//! - Control API（127.0.0.1，端口来自 `PortsConfig`）：Bearer token（0600
//!   token 文件）、Host/Origin 校验、body 上限；全部响应带
//!   `X-QioQio-Contract` 头与顶层 `contractVersion`；
//! - 监督 Gateway(Frontend+MITM)/Policy/事件记录任务；重启有冷却与预算；
//!   Tauri 不参与本进程生命周期；
//! - 契约路由未实现的端点一律 501 `not_implemented` JSON 信封（不伪装成功）。
//!
//! 安全边界：全部监听只绑 `127.0.0.1`；端口只来自
//! `qioqio_contract::ports`；日志/事件/错误只含元数据（token/Authorization/
//! API Key/Cookie/query/body 绝不落日志）；不 spawn python、不依赖
//! mitmdump、不改真实系统代理；自动化测试只用 `--ephemeral-ports
//! --insecure-test-keychain` + 隔离 `QIOQIO_HOME`。

pub mod adapters;
pub mod agents;
pub mod api_proxy;
mod api_proxy_translate;
pub mod approvals;
pub mod attribution;
pub mod ca;
pub mod capabilities;
pub mod capability_bridge;
pub mod capability_sync;
pub mod capability_updates;
pub mod config;
pub mod control;
pub mod error;
pub mod events;
pub mod extension_pairing;
pub mod extensions;
pub mod health;
pub mod instance;
pub mod launch;
pub mod local_tools;
pub mod logging;
pub mod mcp_client;
pub mod mcp_server;
pub mod media_strip;
pub mod models;
pub mod paths;
pub mod plugins;
pub mod provider_discovery;
pub mod providers;
pub mod proxy;
pub mod requests;
pub mod research_broker;
pub mod research_guard;
pub mod routing;
pub mod schedules;
pub mod settings;
pub mod skill_runtime;
pub mod sse;
pub mod storage;
pub mod subscriptions;
pub mod supervisor;
pub mod token;
pub mod tool_runtime;
pub mod upstream_auto;

pub use error::{DaemonError, Result};
pub use events::{BridgeSink, EventBus, StoredEvent};
pub use paths::Paths;
pub use requests::{RequestStore, flow_to_request_log};
pub use settings::SettingsDocument;
pub use supervisor::{
    DaemonRuntime, PolicySources, ResolvedPorts, RestartBudget, RestartDecision, ServeOptions,
    StartedRuntime, SupervisionConfig, sha256_file_hex, start_runtime,
};

/// daemon 版本（供 CLI/日志展示）。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
