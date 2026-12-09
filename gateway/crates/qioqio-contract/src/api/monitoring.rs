//! Request/usage queries, sessions, and diagnostics wire types.

use super::request_log::{RequestLog, RequestStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/* ------------------------------------------------------------------ */
/* §3.9 Requests / Usage 查询形状                                       */
/* ------------------------------------------------------------------ */

/// `GET /api/requests` 查询参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RequestStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
}

/// `GET /api/requests` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestsPage {
    pub requests: Vec<RequestLog>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_since_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_matched: Option<u64>,
}

/// `GET /api/usage` 聚合维度。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroupBy {
    Agent,
    Endpoint,
    Provider,
    #[default]
    Model,
    Time,
}

/// `GET /api/usage` 查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<UsageGroupBy>,
}

/// usage 聚合桶。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    pub key: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    pub requests: u64,
    pub errors: u64,
    /// 无可靠价格数据时如实缺席（诚实性：不编造 cost）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    #[serde(default)]
    pub priced_requests: u64,
    #[serde(default)]
    pub unpriced_requests: u64,
    #[serde(default)]
    pub missing_usage_requests: u64,
}

/// Usage 统计采样与缺失诚实声明。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCoverageSummary {
    pub total_requests: u64,
    pub observed_usage_requests: u64,
    pub missing_usage_requests: u64,
    pub unparsed_or_passthrough_requests: u64,
    pub priced_requests: u64,
    pub unpriced_requests: u64,
    pub note: String,
}

/// `GET /api/usage` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    pub buckets: Vec<UsageBucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<UsageCoverageSummary>,
}

/* ------------------------------------------------------------------ */
/* 1.14 Session Aggregation & Timeline (Stage 09)                     */
/* ------------------------------------------------------------------ */

/// 会话汇总视图（支持可追溯来源说明，无法确定时明确标为 local_inferred）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub session_id: String,
    pub session_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub agent_label: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub request_count: u64,
    pub error_count: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    #[serde(default)]
    pub unpriced_requests: u64,
    pub started_at: u64,
    pub last_activity_at: u64,
}

/// `GET /api/sessions` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsPage {
    pub sessions: Vec<SessionSummary>,
    pub total: u64,
}

/// `GET /api/sessions/{id}` 响应（按时间正序关联该会话的所有元数据请求）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub session: SessionSummary,
    pub requests: Vec<RequestLog>,
}

/* ------------------------------------------------------------------ */
/* 1.11 DiagnosticEvent / RecoveryEvent / §3.10 Diagnostics             */
/* ------------------------------------------------------------------ */

/// 诊断事件组件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticComponent {
    Gateway,
    Frontend,
    Socks,
    SystemProxy,
    Upstream,
    Internet,
    Watchdog,
}

/// 诊断事件级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLevel {
    Info,
    Warn,
    Error,
    Ok,
}

/// 诊断事件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Incident,
    Repair,
}

/// 诊断事件（契约 §1.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    pub level: DiagnosticLevel,
    pub kind: DiagnosticKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<DiagnosticComponent>,
}

/// Recovery phase（journal 词表；不含 `prepared` 之外的暂态扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryPhase {
    Prepared,
    Applied,
    Active,
    Stopping,
    Restored,
    Failed,
    ExternalChange,
}

/// Recovery 事件（契约 §1.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    pub phase: RecoveryPhase,
    pub journal_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `GET /api/recovery` 响应：journal 当前内容 + 事件列表。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySnapshot {
    /// journal 原样内容（daemon 侧转发的 JSON 对象）。
    pub journal: Value,
    pub events: Vec<RecoveryEvent>,
}

/// `POST /api/diagnostics/checks` 请求。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsCheckRequest {
    /// 缺省执行全部检查。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<String>>,
}

/// 单项诊断结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsCheckResult {
    pub id: String,
    pub ok: bool,
    pub level: DiagnosticLevel,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `POST /api/diagnostics/checks` 响应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsCheckResponse {
    pub results: Vec<DiagnosticsCheckResult>,
}

/// `GET /api/diagnostics/events` 查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<DiagnosticLevel>,
}
