//! Canonical API 类型（docs/implementation/00-api-contract.md §1–§3；UI 镜像
//! `app/src/lib/api/schema.ts`）。
//!
//! 字段命名逐段对齐契约文档：
//! - 顶层 JSON 一律 camelCase（`contractVersion` / `systemProxy` / `launchPool`…）；
//! - 例外：legacy `/api/health` 的 `checked_at` 保持 snake_case（schema.ts `LegacyHealth`）；
//! - 可选字段用 `Option` + 缺省省略（JSON 中缺席而非 `null`；Python 归档会输出
//!   `null`，Rust 端以缺席为准，UI 的 `field?: T` 两种都接受）。

// Keep existing qioqio_contract::api::* and crate-root imports stable.
mod agents;
mod babeltele;
mod health;
mod middleware;
mod monitoring;
mod network_observation;
mod operations;
mod plugins;
mod policy;
mod providers;
mod request_log;
mod routing;
mod runtime_events;
mod settings;
mod tls;

pub use agents::*;
pub use babeltele::*;
pub use health::*;
pub use middleware::*;
pub use monitoring::*;
pub use network_observation::*;
pub use operations::*;
pub use plugins::*;
pub use policy::*;
pub use providers::*;
pub use request_log::*;
pub use routing::*;
pub use runtime_events::*;
pub use settings::*;
pub use tls::*;

fn default_true_bool() -> bool {
    true
}

#[cfg(test)]
mod tests;
