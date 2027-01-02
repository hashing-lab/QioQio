//! 定时/周期调度（Schedule）共享契约与零依赖 Cron 引擎（全 workspace 唯一真值）。
//!
//! 被 `qioqiod`（后台调度守护进程 & MCP 工具）、`qioqio-plugins`（AI `schedule` 工具）、
//! `qioqio-cli` 与 `qioqio-desktop` 共同引用，确保触发时间计算与 JSON DTO 完全一致。

use serde::{Deserialize, Serialize};

/// 最小周期调度间隔（秒），防止误配置高频死循环消耗额度。
pub const MIN_SCHEDULE_INTERVAL_SECS: u64 = 60;
/// 单实例最大定时任务数量上限。
pub const MAX_SCHEDULED_TASKS: usize = 100;
/// 启动或睡眠唤醒后的防惊群宽限窗口（5 分钟）：超过此宽限的过期任务标记为 `Missed` 并推进至下次触发。
pub const MISSED_RUN_GRACE_MS: i64 = 5 * 60 * 1000;
/// 僵死 `Running` 状态自动恢复超时（15 分钟）：防止客户端或进程异常退出导致任务永久死锁。
pub const STALE_RUNNING_TIMEOUT_MS: i64 = 15 * 60 * 1000;
/// 单次触发失败后的最大自动重试次数上限。
pub const MAX_SCHEDULE_RETRIES: u32 = 5;
/// 自动重试默认基础退避时长（秒，采用指数退避 `base * 2^(retry-1)`，封顶 3600s）。
pub const DEFAULT_RETRY_BACKOFF_SECS: u64 = 60;
/// 后台无头调度器最大并发执行数上限。
pub const MAX_CONCURRENT_SCHEDULE_RUNS: usize = 4;

/// 持久定时会话触发自动上下文压缩的窗口占比阈值（%）。
pub const SCHEDULE_AUTO_COMPACT_WINDOW_RATIO_PCT: u64 = 70;
/// 未知模型上下文窗口时的自动压缩兜底阈值（估算 tokens）。
pub const SCHEDULE_AUTO_COMPACT_FALLBACK_TOKENS: u64 = 60_000;

/// 计算持久定时会话自动触发 `compact` 的活跃上下文估算阈值（tokens）。
#[must_use]
pub fn schedule_auto_compact_threshold_tokens(context_window_tokens: Option<u64>) -> u64 {
    match context_window_tokens.filter(|&w| w > 0) {
        Some(win) => win.saturating_mul(SCHEDULE_AUTO_COMPACT_WINDOW_RATIO_PCT) / 100,
        None => SCHEDULE_AUTO_COMPACT_FALLBACK_TOKENS,
    }
    .max(16_000)
}

/// 根据触发阈值计算单次自动压缩的目标活跃上下文预算（保留 ~50% 余量，避免每轮抖动压缩）。
#[must_use]
pub fn schedule_auto_compact_target_tokens(threshold_tokens: u64) -> usize {
    usize::try_from((threshold_tokens / 2).max(12_000)).unwrap_or(30_000)
}

/// 定时任务触发规则。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    /// 指定绝对时间戳（UTC 毫秒）单次触发。
    Once {
        #[serde(rename = "runAtMs", alias = "run_at_ms")]
        run_at_ms: i64,
    },
    /// 固定周期（秒，下限 `MIN_SCHEDULE_INTERVAL_SECS`）。
    Interval {
        #[serde(rename = "everySecs", alias = "every_secs")]
        every_secs: u64,
    },
    /// 标准 5 字段 Cron 表达式（`min hour dom mon dow`，按 `tz_offset_secs` 本地时间求值）。
    Cron { expr: String },
}

impl ScheduleTrigger {
    /// 校验触发规则合法性。
    ///
    /// # Errors
    /// 当间隔低于下限、一次性时间戳非法或 Cron 表达式无效时返回可读错误说明。
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Once { run_at_ms } => {
                if *run_at_ms <= 0 {
                    return Err("runAtMs must be a positive Unix timestamp in milliseconds".into());
                }
                Ok(())
            }
            Self::Interval { every_secs } => {
                if *every_secs < MIN_SCHEDULE_INTERVAL_SECS {
                    return Err(format!(
                        "interval must be at least {MIN_SCHEDULE_INTERVAL_SECS} seconds"
                    ));
                }
                Ok(())
            }
            Self::Cron { expr } => {
                CronSpec::parse(expr)?;
                Ok(())
            }
        }
    }

    /// 结合当前时刻与启用状态做严格校验（拒绝将已过期的时间用于新建/启用的单次任务）。
    ///
    /// # Errors
    /// 基础规则非法或启用状态的 `Once` 时间戳不晚于 `now_ms` 时返回错误说明。
    pub fn validate_for_schedule(&self, now_ms: i64, enabled: bool) -> Result<(), String> {
        self.validate()?;
        if enabled
            && let Self::Once { run_at_ms } = self
            && *run_at_ms <= now_ms
        {
            return Err("one-shot schedule time must be in the future".into());
        }
        Ok(())
    }
}

/// 校验定时任务 ID（仅允许 1..=128 字符的 ASCII 字母、数字、`-`、`_`，避免路径/HTTP 请求行注入）。
///
/// # Errors
/// ID 为空、超长或包含非法字符时返回错误说明。
pub fn validate_schedule_id(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("schedule id must be 1..=128 characters".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("schedule id may only contain ASCII letters, digits, '-' and '_'".into());
    }
    Ok(())
}

/// 判断目标 IP 是否属于 Webhook 禁止访问的地址段（云元数据、链路本地、私网 RFC1918/ULA、多播、未指定）。
///
/// 允许 loopback（便于本地测试/本机接收器），`runner.rs` 会在投递时额外封禁 `qioqiod` 控制端口并禁用重定向。
#[must_use]
pub fn is_forbidden_webhook_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let is_aliyun_meta = v4.octets() == [100, 100, 100, 200];
            v4.is_link_local()
                || v4.is_private()
                || is_aliyun_meta
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_link_local_v6 = (seg0 & 0xffc0) == 0xfe80;
            let is_ula_v6 = (seg0 & 0xfe00) == 0xfc00;
            is_link_local_v6
                || is_ula_v6
                || v6.is_multicast()
                || v6.is_unspecified()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_forbidden_webhook_ip(std::net::IpAddr::V4(v4)))
        }
    }
}

/// 校验可选 Webhook 回调地址（仅允许 `http://` 或 `https://` 且包含主机名）。
///
/// # Errors
/// URL 协议非法或为空主机时返回错误说明。
pub fn validate_webhook_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| "webhookUrl must start with http:// or https://".to_owned())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp)
        .trim();
    if host_port.is_empty() || host_port.starts_with(':') {
        return Err("webhookUrl must include a valid host".into());
    }
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("webhookUrl must include a valid host".into());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>()
        && is_forbidden_webhook_ip(ip)
    {
        return Err(format!(
            "webhookUrl target IP '{ip}' is forbidden (private/link-local/metadata/multicast/unspecified)"
        ));
    }
    Ok(())
}

/// 计算失败自动重试的指数退避毫秒数（封顶 1 小时）。
#[must_use]
pub fn compute_retry_backoff_ms(retry_attempt: u32, base_secs: Option<u64>) -> i64 {
    let base = base_secs
        .unwrap_or(DEFAULT_RETRY_BACKOFF_SECS)
        .clamp(MIN_SCHEDULE_INTERVAL_SECS, 3600);
    let shift = retry_attempt.saturating_sub(1).min(6);
    let secs = base.saturating_mul(1u64 << shift).min(3600);
    i64::try_from(secs).unwrap_or(3600).saturating_mul(1000)
}

/// 定时任务执行时的权限模式（严格与 Harness `WorkMode` 对应）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleWorkMode {
    Plan,
    #[default]
    Act,
    Auto,
    FullAccess,
}

impl ScheduleWorkMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Act => "act",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }

    #[must_use]
    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "plan" => Some(Self::Plan),
            "act" => Some(Self::Act),
            "auto" => Some(Self::Auto),
            "full_access" | "full-access" | "fullaccess" | "yolo" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

/// 定时任务触发时的会话复用策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleSessionMode {
    /// 复用固定持久会话（绑定 `thread_id` / `session_dir`，跨轮次保留连续上下文）。
    #[default]
    ReuseThread,
    /// 每次触发新建一次性会话（无状态独立执行）。
    NewThreadEachRun,
}

impl ScheduleSessionMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReuseThread => "reuse_thread",
            Self::NewThreadEachRun => "new_thread_each_run",
        }
    }

    #[must_use]
    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reuse" | "reuse_thread" | "persistent" | "thread" | "dedicated" => {
                Some(Self::ReuseThread)
            }
            "new" | "new_thread" | "new_thread_each_run" | "fresh" | "ephemeral" | "stateless" => {
                Some(Self::NewThreadEachRun)
            }
            _ => None,
        }
    }
}

/// 定时任务最近一次触发/运行状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    #[default]
    Idle,
    Queued,
    Running,
    Succeeded,
    Failed,
    Missed,
}

/// 持久化定时任务实体（`qioqiod` Control API 与 `qioqio-desktop` 共享 DTO）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    /// 会话复用策略（`None` 时按历史兼容规则自动推断：有 `thread_id` 视为 `ReuseThread`，否则 `NewThreadEachRun`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_mode: Option<ScheduleSessionMode>,
    pub title: String,
    pub prompt: String,
    pub trigger: ScheduleTrigger,
    #[serde(default)]
    pub work_mode: ScheduleWorkMode,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 创建/更新时的本地时区偏移秒数（例如东八区 `+28800`）。
    #[serde(default)]
    pub tz_offset_secs: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub last_status: ScheduleRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_backoff_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl ScheduledTask {
    /// 返回生效的会话复用策略（兼容未写 `session_mode` 的历史记录）。
    #[must_use]
    pub fn effective_session_mode(&self) -> ScheduleSessionMode {
        self.session_mode.unwrap_or_else(|| {
            if self.thread_id.is_some() {
                ScheduleSessionMode::ReuseThread
            } else {
                ScheduleSessionMode::NewThreadEachRun
            }
        })
    }
}

fn default_true() -> bool {
    true
}

/// What initiated this run, when recorded by the claiming host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunOrigin {
    Manual,
    Timer,
    #[serde(other)]
    Unknown,
}

/// 单次定时任务执行审计记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRunRecord {
    pub id: String,
    pub schedule_id: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub status: ScheduleRunStatus,
    /// 执行宿主标识（`qioqiod` / `desktop` / `cli`）。
    pub executor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_origin: Option<ScheduleRunOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /api/schedules` 创建请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateScheduleRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    /// 会话复用策略（`None` 时按历史兼容规则自动推断：有 `thread_id` 视为 `ReuseThread`，否则 `NewThreadEachRun`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_mode: Option<ScheduleSessionMode>,
    pub title: String,
    pub prompt: String,
    pub trigger: ScheduleTrigger,
    #[serde(default)]
    pub work_mode: ScheduleWorkMode,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub tz_offset_secs: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_backoff_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

/// `PATCH /api/schedules/:id` 部分更新请求。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateScheduleRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<ScheduleTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode: Option<ScheduleWorkMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz_offset_secs: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_mode: Option<ScheduleSessionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_backoff_secs: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<Option<String>>,
}

/// `POST /api/schedules/:id/report` 客户端回写运行结果请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportScheduleRunRequest {
    pub status: ScheduleRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
}

/// `POST /api/schedules/client-lease` Desktop 在线租约心跳与认领请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLeaseRequest {
    pub client_id: String,
    #[serde(default)]
    pub thread_ids: Vec<String>,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub active_run_ids: Vec<String>,
    #[serde(default = "default_lease_ttl_ms")]
    pub ttl_ms: u64,
}

fn default_lease_ttl_ms() -> u64 {
    20_000
}

/// `POST /api/schedules/client-lease` 响应：本轮认领到由活跃 UI 执行的任务 + 最新任务全集快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientLeaseResponse {
    pub claimed: Vec<ScheduledTask>,
    pub schedules: Vec<ScheduledTask>,
    #[serde(default)]
    pub recent_runs: Vec<ScheduleRunRecord>,
}

/// `GET /api/schedules` 返回快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulesSnapshot {
    pub schedules: Vec<ScheduledTask>,
    #[serde(default)]
    pub recent_runs: Vec<ScheduleRunRecord>,
}

// ============================================================================
// 5 字段 Cron 解析器与触发时间计算器
// ============================================================================

/// 标准 5 字段 Cron 表达式解析结果（`min hour dom mon dow`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronSpec {
    time_zone: Option<String>,
    minutes: [bool; 60],
    hours: [bool; 24],
    days_of_month: [bool; 32], // 1..=31
    months: [bool; 13],        // 1..=12
    days_of_week: [bool; 7],   // 0=Sun .. 6=Sat
    dom_wildcard: bool,
    dow_wildcard: bool,
}

impl CronSpec {
    /// 解析标准 5 字段 Cron 表达式（支持 `@daily`/`@hourly`/`@weekly`/`@monthly`/`@yearly` 宏，
    /// 以及 `JAN`-`DEC` / `SUN`-`SAT` 英文命名，例如 `0 9 * * MON-FRI`、`*/15 * * * *`）。
    ///
    /// # Errors
    /// 字段数不为 5、存在越界/非法语法或永远无法匹配任何公历日期时返回错误说明。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (time_zone, expression) = if let Some(spec) = trimmed.strip_prefix("CRON_TZ=") {
            let (name, expression) = spec.split_once(char::is_whitespace)
                .ok_or_else(|| "Enter a Cron expression after CRON_TZ=Region/City".to_owned())?;
            if name.is_empty() || name.len() > 128 || jiff::tz::TimeZone::get(name).is_err() {
                return Err("Unknown IANA time zone. Use UTC or a name such as Asia/Shanghai.".to_owned());
            }
            (Some(name.to_owned()), expression.trim())
        } else {
            (None, trimmed)
        };
        let expanded = expand_cron_macro(expression).unwrap_or(expression);
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "cron expression must have 5 fields (min hour dom mon dow) or a macro (@hourly/@daily/@weekly/@monthly/@yearly), got {}",
                parts.len()
            ));
        }

        let (min_vals, _) = parse_cron_field(parts[0], 0, 59, CronFieldKind::Numeric, "minute")?;
        let (hour_vals, _) = parse_cron_field(parts[1], 0, 23, CronFieldKind::Numeric, "hour")?;
        let (dom_vals, dom_wildcard) =
            parse_cron_field(parts[2], 1, 31, CronFieldKind::Numeric, "day-of-month")?;
        let (mon_vals, _) = parse_cron_field(parts[3], 1, 12, CronFieldKind::Month, "month")?;
        let (dow_vals, dow_wildcard) =
            parse_cron_field(parts[4], 0, 7, CronFieldKind::DayOfWeek, "day-of-week")?;

        let mut minutes = [false; 60];
        for v in min_vals {
            minutes[v as usize] = true;
        }
        let mut hours = [false; 24];
        for v in hour_vals {
            hours[v as usize] = true;
        }
        let mut days_of_month = [false; 32];
        for v in dom_vals {
            days_of_month[v as usize] = true;
        }
        let mut months = [false; 13];
        for v in mon_vals {
            months[v as usize] = true;
        }
        let mut days_of_week = [false; 7];
        for v in dow_vals {
            let norm = if v == 7 { 0 } else { v };
            days_of_week[norm as usize] = true;
        }

        let spec = Self {
            time_zone,
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_wildcard,
            dow_wildcard,
        };
        if !spec.has_possible_calendar_day() {
            return Err(format!(
                "cron expression '{raw}' can never match any valid calendar date"
            ));
        }
        Ok(spec)
    }

    fn has_possible_calendar_day(&self) -> bool {
        if self.dom_wildcard || !self.dow_wildcard {
            return true;
        }
        // Leap-year max days per month (index 1..=12).
        const MAX_DAYS: [u8; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for (m, &max_day) in MAX_DAYS.iter().enumerate().skip(1) {
            if !self.months[m] {
                continue;
            }
            if self.days_of_month[1..=usize::from(max_day)].iter().any(|&on| on) {
                return true;
            }
        }
        false
    }

    /// 检查给定本地时间元组 `(month 1..=12, day 1..=31, dow 0=Sun..=6, hour 0..=23, min 0..=59)` 是否匹配。
    #[must_use]
    pub fn matches(&self, month: u8, day: u8, dow: u8, hour: u8, minute: u8) -> bool {
        if !self.months[month as usize]
            || !self.hours[hour as usize]
            || !self.minutes[minute as usize]
        {
            return false;
        }
        let dom_ok = self.days_of_month[day as usize];
        let dow_ok = self.days_of_week[dow as usize];
        if self.dom_wildcard && self.dow_wildcard {
            true
        } else if self.dom_wildcard {
            dow_ok
        } else if self.dow_wildcard {
            dom_ok
        } else {
            // Vixie cron 标准语义：当 dom 和 dow 均非通配符时取并集。
            dom_ok || dow_ok
        }
    }

    /// 在严格晚于 `after_ms` 的时刻中寻找下一个匹配时间戳（UTC 毫秒，最多向前搜索 4 年含闰年）。
    #[must_use]
    pub fn next_after_ms(&self, after_ms: i64, tz_offset_secs: i32) -> Option<i64> {
        if let Some(name) = self.time_zone.as_deref() {
            // Do not silently fall back to the desktop's current offset if zone
            // data is unavailable on the host which owns this schedule.
            let zone = jiff::tz::TimeZone::get(name).ok()?;
            let utc = jiff::tz::Offset::UTC;
            let after = jiff::Timestamp::from_millisecond(after_ms).ok()?;
            let mut wall = utc.to_timestamp(zone.to_datetime(after)).ok()?.as_millisecond();
            let limit = wall.checked_add(1_466 * 86_400_000)?;
            // Search on the civil-time axis. Nonexistent times are skipped,
            // and repeated wall-clock minutes are evaluated only at the first occurrence.
            for _ in 0..=2_880 {
                let next = self.next_after_fixed_ms(wall, 0)?;
                if next > limit { return None; }
                wall = next;
                let civil = utc.to_datetime(jiff::Timestamp::from_millisecond(next).ok()?);
                let timestamp = zone.to_ambiguous_timestamp(civil);
                if matches!(timestamp.offset(), jiff::tz::AmbiguousOffset::Gap { .. }) {
                    continue;
                }
                let candidate = timestamp.earlier().ok()?.as_millisecond();
                if candidate > after_ms { return Some(candidate); }
            }
            return None;
        }
        self.next_after_fixed_ms(after_ms, tz_offset_secs)
    }

    fn next_after_fixed_ms(&self, after_ms: i64, tz_offset_secs: i32) -> Option<i64> {
        let offset_secs = i64::from(tz_offset_secs);
        let after_secs = after_ms.div_euclid(1000);
        // 严格晚于 after_ms 的下一个整分钟（本地时间轴）
        let local_after_secs = after_secs.saturating_add(offset_secs);
        let mut cur_min_epoch = local_after_secs.div_euclid(60) + 1;

        // 最多推进 4 年 + 2 天（覆盖 2 月 29 日闰年场景）
        let max_days = 366 * 4 + 2;
        let start_day = cur_min_epoch.div_euclid(1440);
        let end_day = start_day + max_days;

        while cur_min_epoch.div_euclid(1440) <= end_day {
            let day_epoch = cur_min_epoch.div_euclid(1440);
            let min_of_day = cur_min_epoch.rem_euclid(1440) as u16;
            let (year, month, day) = civil_from_days(day_epoch);
            let dow = weekday_from_days(day_epoch);

            if !self.months[month as usize] {
                let (next_y, next_m) = if month == 12 {
                    (year + 1, 1)
                } else {
                    (year, month + 1)
                };
                cur_min_epoch = days_from_civil(next_y, next_m, 1) * 1440;
                continue;
            }

            let dom_ok = self.days_of_month[day as usize];
            let dow_ok = self.days_of_week[dow as usize];
            let day_matches = if self.dom_wildcard && self.dow_wildcard {
                true
            } else if self.dom_wildcard {
                dow_ok
            } else if self.dow_wildcard {
                dom_ok
            } else {
                dom_ok || dow_ok
            };
            if !day_matches {
                cur_min_epoch = (day_epoch + 1) * 1440;
                continue;
            }

            let hour = (min_of_day / 60) as u8;
            let minute = (min_of_day % 60) as u8;
            if !self.hours[hour as usize] {
                cur_min_epoch = day_epoch * 1440 + i64::from(hour + 1) * 60;
                continue;
            }

            if self.minutes[minute as usize] {
                let local_secs = cur_min_epoch * 60;
                let utc_secs = local_secs.saturating_sub(offset_secs);
                return Some(utc_secs.saturating_mul(1000));
            }
            cur_min_epoch += 1;
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CronFieldKind {
    Numeric,
    Month,
    DayOfWeek,
}

fn expand_cron_macro(raw: &str) -> Option<&'static str> {
    if !raw.starts_with('@') {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => Some("0 0 1 1 *"),
        "@monthly" => Some("0 0 1 * *"),
        "@weekly" => Some("0 0 * * 0"),
        "@daily" | "@midnight" => Some("0 0 * * *"),
        "@hourly" => Some("0 * * * *"),
        _ => None,
    }
}

fn parse_cron_field(
    field: &str,
    min: u8,
    max: u8,
    kind: CronFieldKind,
    label: &str,
) -> Result<(Vec<u8>, bool), String> {
    let f = field.trim();
    if f.is_empty() {
        return Err(format!("empty cron {label} field"));
    }
    let allow_seven_as_zero = kind == CronFieldKind::DayOfWeek;
    let wildcard = f == "*";
    let mut values = Vec::new();
    for segment in f.split(',') {
        let seg = segment.trim();
        if seg.is_empty() {
            return Err(format!("empty segment in cron {label} field '{field}'"));
        }
        let (range_part, step) = match seg.split_once('/') {
            Some((left, step_raw)) => {
                let s: u8 = step_raw
                    .parse()
                    .map_err(|_| format!("invalid step '{step_raw}' in cron {label}"))?;
                if s == 0 {
                    return Err(format!("step cannot be 0 in cron {label}"));
                }
                (left, s)
            }
            None => (seg, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, if allow_seven_as_zero { 6 } else { max })
        } else if let Some((a_raw, b_raw)) = range_part.split_once('-') {
            let a = parse_cron_atom(a_raw, min, max, kind, label)?;
            let b = parse_cron_atom(b_raw, min, max, kind, label)?;
            if a > b {
                return Err(format!("inverted range '{range_part}' in cron {label}"));
            }
            (a, b)
        } else {
            let n = parse_cron_atom(range_part, min, max, kind, label)?;
            if seg.contains('/') {
                (n, if allow_seven_as_zero { 6 } else { max })
            } else {
                (n, n)
            }
        };
        let mut cur = start;
        while cur <= end {
            values.push(cur);
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    if values.is_empty() {
        return Err(format!("cron {label} field '{field}' matched no values"));
    }
    Ok((values, wildcard))
}

fn parse_cron_atom(
    raw: &str,
    min: u8,
    max: u8,
    kind: CronFieldKind,
    label: &str,
) -> Result<u8, String> {
    let trimmed = raw.trim();
    if let Ok(v) = trimmed.parse::<u8>() {
        if v < min || v > max {
            return Err(format!(
                "value {v} out of range {min}..={max} in cron {label}"
            ));
        }
        return Ok(v);
    }
    let upper = trimmed.to_ascii_uppercase();
    let named = match kind {
        CronFieldKind::Month => match upper.as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => None,
        },
        CronFieldKind::DayOfWeek => match upper.as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => None,
        },
        CronFieldKind::Numeric => None,
    };
    named.ok_or_else(|| format!("invalid value '{raw}' in cron {label}"))
}

/// Howard Hinnant 精确公历换算：Unix Epoch 天数 → `(year, month 1..=12, day 1..=31)`。
#[must_use]
pub fn civil_from_days(days_since_epoch: i64) -> (i32, u8, u8) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m as u8, d as u8)
}

/// Howard Hinnant 精确公历换算：`(year, month 1..=12, day 1..=31)` → Unix Epoch 天数。
#[must_use]
pub fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + (doe as i64) - 719_468
}

/// Unix Epoch 天数 → 星期几（`0 = Sunday, 1 = Monday, ..., 6 = Saturday`；1970-01-01 为 Thursday = 4）。
#[must_use]
pub fn weekday_from_days(days_since_epoch: i64) -> u8 {
    (days_since_epoch + 4).rem_euclid(7) as u8
}

/// 计算触发规则在 `after_ms` 之后的下一次触发时间戳（UTC 毫秒）。
#[must_use]
pub fn compute_next_run_ms(
    trigger: &ScheduleTrigger,
    after_ms: i64,
    tz_offset_secs: i32,
) -> Option<i64> {
    match trigger {
        ScheduleTrigger::Once { run_at_ms } => (*run_at_ms > after_ms).then_some(*run_at_ms),
        ScheduleTrigger::Interval { every_secs } => {
            let secs = (*every_secs).max(MIN_SCHEDULE_INTERVAL_SECS);
            let delta_ms = i64::try_from(secs).ok()?.checked_mul(1000)?;
            after_ms.checked_add(delta_ms)
        }
        ScheduleTrigger::Cron { expr } => {
            let spec = CronSpec::parse(expr).ok()?;
            spec.next_after_ms(after_ms, tz_offset_secs)
        }
    }
}

/// 预览未来最多 `count` 次触发时间戳（UTC 毫秒），供 UI 与校验展示。
#[must_use]
pub fn preview_next_runs(
    trigger: &ScheduleTrigger,
    now_ms: i64,
    tz_offset_secs: i32,
    count: usize,
) -> Vec<i64> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = now_ms;
    for _ in 0..count {
        let Some(next) = compute_next_run_ms(trigger, cursor, tz_offset_secs) else {
            break;
        };
        out.push(next);
        cursor = next;
    }
    out
}

/// 解析紧凑相对时长字符串（如 `90s`、`10m`、`2h`、`1d`、`1h30m`）为秒数。
///
/// # Errors
/// 语法非法或总时长为 0 时返回错误说明。
pub fn parse_relative_delay_secs(raw: &str) -> Result<u64, String> {
    let s = raw.trim().trim_start_matches('+');
    if s.is_empty() {
        return Err("duration cannot be empty (examples: 10m, 2h, 1h30m, 1d)".into());
    }
    let mut total: u64 = 0;
    let mut num_buf = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else if ch.is_ascii_whitespace() {
            continue;
        } else {
            let n: u64 = num_buf
                .parse()
                .map_err(|_| format!("invalid duration '{raw}' (expected e.g. 10m, 2h, 1h30m)"))?;
            num_buf.clear();
            let mult = match ch.to_ascii_lowercase() {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86_400,
                _ => {
                    return Err(format!(
                        "unsupported duration unit '{ch}' in '{raw}' (use s, m, h, d)"
                    ));
                }
            };
            total = total
                .checked_add(n.saturating_mul(mult))
                .ok_or_else(|| "duration overflow".to_owned())?;
        }
    }
    if !num_buf.is_empty() {
        let n: u64 = num_buf
            .parse()
            .map_err(|_| format!("invalid duration '{raw}'"))?;
        total = total.saturating_add(n.saturating_mul(60));
    }
    if total == 0 {
        return Err("duration must be greater than 0".into());
    }
    Ok(total)
}

/// 解析简化日期时间字符串（`YYYY-MM-DD HH:MM[:SS]`、`YYYY-MM-DDTHH:MM[:SS][Z]` 或 `+10m`）为 UTC 毫秒时间戳。
///
/// # Errors
/// 格式不合法时返回错误说明。
pub fn parse_datetime_or_delay_ms(
    raw: &str,
    now_ms: i64,
    tz_offset_secs: i32,
) -> Result<i64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("timestamp cannot be empty".into());
    }
    if trimmed.starts_with('+')
        || trimmed
            .chars()
            .last()
            .is_some_and(|c| matches!(c.to_ascii_lowercase(), 's' | 'm' | 'h' | 'd'))
            && !trimmed.contains('-')
            && !trimmed.contains(':')
    {
        let secs = parse_relative_delay_secs(trimmed)?;
        return now_ms
            .checked_add(i64::try_from(secs).unwrap_or(i64::MAX).saturating_mul(1000))
            .ok_or_else(|| "timestamp overflow".to_owned());
    }
    let is_utc = trimmed.ends_with('Z') || trimmed.ends_with('z');
    let body = trimmed.trim_end_matches(['Z', 'z']);
    let (date_str, time_str) = body
        .split_once('T')
        .or_else(|| body.split_once(' '))
        .ok_or_else(|| format!("expected 'YYYY-MM-DD HH:MM' or '+10m', got '{raw}'"))?;
    let mut dp = date_str.split('-');
    let year: i32 = dp
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid year in '{raw}'"))?;
    let month: u8 = dp
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid month in '{raw}'"))?;
    let day: u8 = dp
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid day in '{raw}'"))?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(format!("date out of range in '{raw}'"));
    }
    let mut tp = time_str.split(':');
    let hour: u8 = tp
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid hour in '{raw}'"))?;
    let min: u8 = tp
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("invalid minute in '{raw}'"))?;
    let sec: u8 = tp
        .next()
        .map(|v| v.split('.').next().unwrap_or(v).parse::<u8>())
        .transpose()
        .map_err(|_| format!("invalid second in '{raw}'"))?
        .unwrap_or(0);
    if hour > 23 || min > 59 || sec > 59 {
        return Err(format!("time out of range in '{raw}'"));
    }
    let days = days_from_civil(year, month, day);
    // 校验反向日期以拒绝如 2026-02-31 的非法日期
    if civil_from_days(days) != (year, month, day) {
        return Err(format!("invalid calendar date '{date_str}'"));
    }
    let local_secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec);
    let utc_secs = if is_utc {
        local_secs
    } else {
        local_secs - i64::from(tz_offset_secs)
    };
    Ok(utc_secs * 1000)
}

/// 将 UTC 毫秒时间戳按 `tz_offset_secs` 格式化为完整本地字符串 `YYYY-MM-DD HH:MM`（可用于表单编辑回填与解析往返）。
#[must_use]
pub fn format_local_datetime_full(ts_ms: i64, tz_offset_secs: i32) -> String {
    let offset = i64::from(tz_offset_secs);
    let local_secs = ts_ms.div_euclid(1000).saturating_add(offset);
    let day = local_secs.div_euclid(86_400);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    let hh = sec_of_day / 3600;
    let mm = (sec_of_day % 3600) / 60;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// 将 UTC 毫秒时间戳按 `tz_offset_secs` 格式化为紧凑本地字符串 `MM-DD HH:MM`（跨年时附带年份）。
#[must_use]
pub fn format_local_timestamp(ts_ms: i64, now_ms: i64, tz_offset_secs: i32) -> String {
    let offset = i64::from(tz_offset_secs);
    let local_secs = ts_ms.div_euclid(1000).saturating_add(offset);
    let day = local_secs.div_euclid(86_400);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    let hh = sec_of_day / 3600;
    let mm = (sec_of_day % 3600) / 60;

    let now_local_secs = now_ms.div_euclid(1000).saturating_add(offset);
    let (now_y, _, _) = civil_from_days(now_local_secs.div_euclid(86_400));
    if y == now_y {
        format!("{m:02}-{d:02} {hh:02}:{mm:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
    }
}

/// 将 `thread_id` 规范化为安全的会话目录名（Desktop 与 `qioqiod` 共享唯一规则）。
#[must_use]
pub fn sanitize_schedule_thread_dir_name(thread_id: &str) -> String {
    let safe: String = thread_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "default".to_owned()
    } else {
        safe
    }
}

/// 定时触发提示词头部解析结果（用于 Desktop 时间线渲染「定时触发 · 时间」角标）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedScheduledPrompt {
    pub timestamp: Option<String>,
    pub title: String,
    pub body: String,
}

/// 生成统一的定时触发提示词格式（Desktop 在线与 `qioqiod` 后台共用，使 Agent 感知触发间隔且 UI 可解析）。
#[must_use]
pub fn format_scheduled_trigger_prompt(
    title: &str,
    prompt: &str,
    triggered_at_ms: i64,
    tz_offset_secs: i32,
) -> String {
    let ts = format_local_datetime_full(triggered_at_ms, tz_offset_secs);
    let clean_title: String = title
        .replace(['\r', '\n'], " ")
        .replace(']', "）")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let clean_title = if clean_title.is_empty() {
        "Scheduled".to_owned()
    } else {
        clean_title
    };
    format!("[Scheduled · {ts} · {clean_title}]\n{}", prompt.trim())
}

/// 解析定时触发提示词（支持新版 `[Scheduled · YYYY-MM-DD HH:MM · 标题]\n正文` 与旧版 `[Schedule · 标题] 正文`）。
#[must_use]
pub fn parse_scheduled_trigger_prompt(raw: &str) -> Option<ParsedScheduledPrompt> {
    let trimmed = raw.trim_start();
    if let Some(after_prefix) = trimmed.strip_prefix("[Scheduled · ") {
        let end = after_prefix.find(']')?;
        let meta = &after_prefix[..end];
        let body = after_prefix[end + 1..].trim_start_matches(['\r', '\n', ' ']);
        let (ts, title) = match meta.split_once(" · ") {
            Some((left, right)) => (Some(left.trim().to_owned()), right.trim().to_owned()),
            None => (None, meta.trim().to_owned()),
        };
        if !title.is_empty() {
            return Some(ParsedScheduledPrompt {
                timestamp: ts.filter(|s| !s.is_empty()),
                title,
                body: body.to_owned(),
            });
        }
    }
    if let Some(after_prefix) = trimmed.strip_prefix("[Schedule · ") {
        let end = after_prefix.find(']')?;
        let title = after_prefix[..end].trim();
        let body = after_prefix[end + 1..].trim_start_matches(['\r', '\n', ' ']);
        if !title.is_empty() {
            return Some(ParsedScheduledPrompt {
                timestamp: None,
                title: title.to_owned(),
                body: body.to_owned(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip_and_weekday_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(weekday_from_days(0), 4); // Thursday
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(weekday_from_days(19_782), 4);
    }

    #[test]
    fn cron_weekday_and_leap_day_next_run() {
        // 2026-12-09 (Wed) 08:30 UTC+8 -> next `0 9 * * 1-5` is 2026-12-09 09:00 UTC+8
        let tz = 8 * 3600;
        let base = parse_datetime_or_delay_ms("2026-12-09 08:30", 0, tz).unwrap();
        let trig = ScheduleTrigger::Cron {
            expr: "0 9 * * 1-5".into(),
        };
        let runs = preview_next_runs(&trig, base, tz, 4);
        assert_eq!(runs.len(), 4);
        assert_eq!(
            runs[0],
            parse_datetime_or_delay_ms("2026-12-09 09:00", 0, tz).unwrap()
        );
        assert_eq!(
            runs[1],
            parse_datetime_or_delay_ms("2026-12-10 09:00", 0, tz).unwrap()
        );
        assert_eq!(
            runs[2],
            parse_datetime_or_delay_ms("2026-12-11 09:00", 0, tz).unwrap()
        );
        // Skips Sat 12-12 and Sun 12-13 -> Mon 12-14
        assert_eq!(
            runs[3],
            parse_datetime_or_delay_ms("2026-12-14 09:00", 0, tz).unwrap()
        );

        // Leap day cron: 0 0 29 2 * from 2026 jumps to 2028-02-29
        let leap_trig = ScheduleTrigger::Cron {
            expr: "0 0 29 2 *".into(),
        };
        let leap_next = compute_next_run_ms(&leap_trig, base, 0).unwrap();
        assert_eq!(
            leap_next,
            parse_datetime_or_delay_ms("2028-02-29T00:00:00Z", 0, 0).unwrap()
        );
    }

    #[test]
    fn cron_rejects_invalid_syntax_and_interval_enforces_floor() {
        assert!(CronSpec::parse("*/0 * * * *").is_err());
        assert!(CronSpec::parse("60 * * * *").is_err());
        assert!(CronSpec::parse("0 9 * *").is_err());
        assert!(
            ScheduleTrigger::Interval { every_secs: 30 }
                .validate()
                .is_err()
        );
        assert!(
            ScheduleTrigger::Interval { every_secs: 60 }
                .validate()
                .is_ok()
        );
        assert!(parse_datetime_or_delay_ms("2026-02-30 09:00", 0, 0).is_err());
    }

    #[test]
    fn parses_relative_delays_and_once_runs() {
        assert_eq!(parse_relative_delay_secs("10m").unwrap(), 600);
        assert_eq!(parse_relative_delay_secs("+1h30m").unwrap(), 5400);
        assert_eq!(parse_relative_delay_secs("2d").unwrap(), 172_800);
        let now = 1_700_000_000_000i64;
        let ts = parse_datetime_or_delay_ms("+15m", now, 0).unwrap();
        assert_eq!(ts, now + 900_000);
        assert_eq!(
            compute_next_run_ms(&ScheduleTrigger::Once { run_at_ms: ts }, now, 0),
            Some(ts)
        );
        assert_eq!(
            compute_next_run_ms(&ScheduleTrigger::Once { run_at_ms: ts }, ts, 0),
            None
        );
    }

    #[test]
    fn cron_macros_named_fields_and_impossible_dates() {
        let tz = 8 * 3600;
        let base = parse_datetime_or_delay_ms("2026-12-09 08:30", 0, tz).unwrap();

        let weekday_named = CronSpec::parse("0 9 * * MON-FRI").unwrap();
        let weekday_num = CronSpec::parse("0 9 * * 1-5").unwrap();
        assert_eq!(
            weekday_named.next_after_ms(base, tz),
            weekday_num.next_after_ms(base, tz)
        );

        let daily = CronSpec::parse("@daily").unwrap();
        assert_eq!(
            daily.next_after_ms(base, tz),
            Some(parse_datetime_or_delay_ms("2026-12-10 00:00", 0, tz).unwrap())
        );

        let hourly = CronSpec::parse("@hourly").unwrap();
        assert_eq!(
            hourly.next_after_ms(base, tz),
            Some(parse_datetime_or_delay_ms("2026-12-09 09:00", 0, tz).unwrap())
        );

        let biannual = CronSpec::parse("0 0 1 JAN,JUL *").unwrap();
        assert_eq!(
            biannual.next_after_ms(base, tz),
            Some(parse_datetime_or_delay_ms("2027-01-01 00:00", 0, tz).unwrap())
        );

        assert!(CronSpec::parse("0 0 31 2 *").is_err());
        assert!(CronSpec::parse("0 0 31 4 *").is_err());
        assert!(CronSpec::parse("@bogus").is_err());
    }

    #[test]
    fn full_datetime_roundtrip_past_once_and_retry_helpers() {
        let tz = 8 * 3600;
        let ts = parse_datetime_or_delay_ms("2026-12-11 09:30", 0, tz).unwrap();
        let full = format_local_datetime_full(ts, tz);
        assert_eq!(full, "2026-12-11 09:30");
        assert_eq!(parse_datetime_or_delay_ms(&full, 0, tz).unwrap(), ts);

        let now = ts + 60_000;
        assert!(
            ScheduleTrigger::Once { run_at_ms: ts }
                .validate_for_schedule(now, true)
                .is_err()
        );
        assert!(
            ScheduleTrigger::Once { run_at_ms: ts }
                .validate_for_schedule(now, false)
                .is_ok()
        );

        assert!(validate_webhook_url("https://example.com/hook").is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:8080/cb").is_ok());
        assert!(validate_webhook_url("ftp://example.com").is_err());
        assert!(validate_webhook_url("https://").is_err());

        assert_eq!(compute_retry_backoff_ms(1, Some(60)), 60_000);
        assert_eq!(compute_retry_backoff_ms(2, Some(60)), 120_000);
        assert_eq!(compute_retry_backoff_ms(3, Some(60)), 240_000);
        assert_eq!(compute_retry_backoff_ms(10, Some(600)), 3_600_000);
    }

    #[test]
    fn scheduled_prompt_format_parse_and_session_mode_roundtrip() {
        let tz = 8 * 3600;
        let ts = parse_datetime_or_delay_ms("2026-12-22 09:00", 0, tz).unwrap();
        let formatted = format_scheduled_trigger_prompt("每日巡检", "检查 git status 并跑测试", ts, tz);
        assert_eq!(
            formatted,
            "[Scheduled · 2026-12-22 09:00 · 每日巡检]\n检查 git status 并跑测试"
        );
        let parsed = parse_scheduled_trigger_prompt(&formatted).expect("parse new header");
        assert_eq!(parsed.timestamp.as_deref(), Some("2026-12-22 09:00"));
        assert_eq!(parsed.title, "每日巡检");
        assert_eq!(parsed.body, "检查 git status 并跑测试");

        let legacy = parse_scheduled_trigger_prompt("[Schedule · Nightly] Run tests")
            .expect("parse legacy header");
        assert_eq!(legacy.timestamp, None);
        assert_eq!(legacy.title, "Nightly");
        assert_eq!(legacy.body, "Run tests");
        assert!(parse_scheduled_trigger_prompt("normal user message").is_none());

        assert_eq!(
            ScheduleSessionMode::parse_loose("reuse"),
            Some(ScheduleSessionMode::ReuseThread)
        );
        assert_eq!(
            ScheduleSessionMode::parse_loose("new_thread_each_run"),
            Some(ScheduleSessionMode::NewThreadEachRun)
        );
        assert_eq!(sanitize_schedule_thread_dir_name("th/123:abc"), "th_123_abc");
        assert_eq!(sanitize_schedule_thread_dir_name(""), "default");
        assert_eq!(schedule_auto_compact_threshold_tokens(None), 60_000);
        assert_eq!(schedule_auto_compact_threshold_tokens(Some(0)), 60_000);
        assert_eq!(schedule_auto_compact_threshold_tokens(Some(200_000)), 140_000);
        assert_eq!(schedule_auto_compact_target_tokens(140_000), 70_000);
        assert_eq!(schedule_auto_compact_target_tokens(60_000), 30_000);
    }
}

#[cfg(test)]
mod named_zone_tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        text.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn named_cron_skips_dst_gap_and_does_not_repeat_the_fold() {
        let gap = CronSpec::parse("CRON_TZ=America/New_York 30 2 * * *").unwrap();
        assert_eq!(gap.next_after_ms(ms("2026-03-08T05:00:00Z"), 0),
            Some(ms("2026-03-09T06:30:00Z")));
        let fold = CronSpec::parse("CRON_TZ=America/New_York 30 1 * * *").unwrap();
        let first = ms("2026-11-01T05:30:00Z");
        assert_eq!(fold.next_after_ms(ms("2026-11-01T04:00:00Z"), 0), Some(first));
        assert_eq!(fold.next_after_ms(first, 0), Some(ms("2026-11-02T06:30:00Z")));
        assert_eq!(fold.next_after_ms(ms("2026-11-01T06:10:00Z"), 0),
            Some(ms("2026-11-02T06:30:00Z")));
    }

    #[test]
    fn named_cron_overrides_fixed_offset_without_changing_legacy_schedules() {
        let from = ms("2026-12-11T00:00:00Z");
        let named = CronSpec::parse("CRON_TZ=Asia/Shanghai 0 9 * * *").unwrap();
        assert_eq!(named.next_after_ms(from, -7 * 3600), Some(ms("2026-12-11T01:00:00Z")));
        let fixed = CronSpec::parse("0 9 * * *").unwrap();
        assert_eq!(fixed.next_after_ms(from, 0), Some(ms("2026-12-11T09:00:00Z")));
        assert!(CronSpec::parse("CRON_TZ=Not/AZone 0 9 * * *").is_err());
    }
}
