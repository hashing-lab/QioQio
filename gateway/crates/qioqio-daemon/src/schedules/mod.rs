//! `qioqiod` 权威定时任务（Schedule）存储、后台调度器与 MCP 工具处理器。
//!
//! 职责与安全边界：
//! - 持久化至 `<home>/config/schedules.json`（0600 原子写）；
//! - 启动期自动恢复异常中断的 `Running` 任务并校准超时未执行的 `Missed` 任务；
//! - 运行期持续执行僵死 `Running` 超时自愈（15 分钟）与休眠唤醒防惊群校准（5 分钟宽限）；
//! - 单写防重认领协议：Desktop 在线时经 `/api/schedules/client-lease` 认领到期与外部手动触发任务；
//!   无在线 UI 时由 `qioqiod` 在全局并发上限内无头拉起 `qioqio-harness` 执行并支持失败退避重试与 Webhook 通知；
//! - 同步注册 `qioqio.schedule.manage` 到 `ToolRuntime`，供外部 ACP / MCP Agent 通过 `/api/mcp` 调用。

mod mcp_tool;
mod runner;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use chrono::Local;
use qioqio_contract::{RuntimeEventScope, RuntimeEventSource, ScheduledTask};
use serde_json::json;

use crate::events::{EventBus, now_unix_ms};

pub use mcp_tool::ScheduleManageToolHandler;
pub use runner::{
    dispatch_schedule_webhook, dispatch_schedule_webhook_with_port, run_schedule_loop,
    spawn_headless_schedule_execution, tick_due_schedules_once,
};
pub use store::ScheduleStore;

pub(crate) const SCHEDULES_DOC_VERSION: u32 = 1;
pub(crate) const MAX_RECENT_RUNS: usize = 100;
pub(crate) const SCHEDULE_POLL_INTERVAL_SECS: u64 = 5;
pub(crate) const HEADLESS_RUN_TIMEOUT_SECS: u64 = 600;
pub(crate) const MIN_LEASE_TTL_MS: u64 = 5_000;
pub(crate) const MAX_LEASE_TTL_MS: u64 = 120_000;

/// 当前 Unix 时间戳（毫秒，有符号 `i64`）。
#[must_use]
pub fn now_unix_i64() -> i64 {
    i64::try_from(now_unix_ms()).unwrap_or(i64::MAX)
}

/// 当前宿主机本地时区相对 UTC 的偏移秒数（例如东八区 `+28800`）。
#[must_use]
pub fn local_tz_offset_secs() -> i32 {
    Local::now().offset().local_minus_utc()
}

/// 解析 `<home>/config/schedules.json`（供单测与辅助工具引用）。
#[must_use]
pub fn schedules_file_under(home: &Path) -> PathBuf {
    home.join("config").join("schedules.json")
}

/// 广播 Schedule 领域事件到 `EventBus`（只携带无敏元数据）。
pub fn publish_schedule_event(bus: &EventBus, kind: &str, task: &ScheduledTask) {
    let _ = bus.publish(
        kind,
        RuntimeEventSource::Control,
        RuntimeEventScope::Session,
        json!({
            "scheduleId": task.id,
            "projectId": task.project_id,
            "threadId": task.thread_id,
            "title": task.title,
            "enabled": task.enabled,
            "status": task.last_status,
            "nextRunAtMs": task.next_run_at_ms,
            "runCount": task.run_count,
            "retryCount": task.retry_count,
        }),
    );
}
