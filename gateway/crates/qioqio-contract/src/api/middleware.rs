//! Middleware and lifecycle hook wire types.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/* ------------------------------------------------------------------ */
/* 1.11 Gateway Middleware & Lifecycle Hooks（Stage 06）              */
/* ------------------------------------------------------------------ */

/// Gateway Middleware 内建确定性变换类型（不引入脚本运行时或 Tool Calling Loop）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareKind {
    ParamTransform,
    ModelAlias,
    HeaderNormalize,
    SystemPromptInject,
    HistoryTrim,
    SensitiveRedact,
    ResponseHeaderFix,
}

/// Middleware 挂接阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewarePhase {
    #[default]
    Request,
    ResponseHeaders,
}

/// Middleware 超时或内部异常时的隔离策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareErrorPolicy {
    #[default]
    FailOpen,
    FailClosed,
}

/// 单次请求中一条 Middleware 的实际执行结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareStatus {
    Applied,
    Skipped,
    TimedOut,
    ErrorFailOpen,
    ErrorFailClosed,
    BlockedSecurity,
}

fn default_mw_timeout_ms() -> u64 {
    50
}

fn default_hook_timeout_ms() -> u64 {
    100
}

fn default_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// 一条可声明顺序、超时、错误策略与副作用的 Gateway Middleware 配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewareSpec {
    pub id: String,
    pub name: String,
    pub kind: MiddlewareKind,
    #[serde(default)]
    pub phase: MiddlewarePhase,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub order: i32,
    #[serde(default = "default_mw_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub error_policy: MiddlewareErrorPolicy,
    #[serde(default)]
    pub side_effects: Vec<String>,
    #[serde(default)]
    pub io_spec: String,
    #[serde(default = "default_json_object")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// 单次请求中每条 Middleware 的执行 Trace（不含完整敏感正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewareTraceEntry {
    pub id: String,
    pub kind: MiddlewareKind,
    pub phase: MiddlewarePhase,
    pub order: i32,
    pub duration_us: u64,
    pub status: MiddlewareStatus,
    pub modified: bool,
    pub prompt_mutated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Gateway 生命周期 Hook 事件（只覆盖当前架构真实存在的生命周期节点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayHookEvent {
    RequestReceived,
    RequestNormalized,
    RequestBeforeRoute,
    RequestAfterRoute,
    UpstreamBeforeSend,
    UpstreamHeaders,
    UpstreamChunk,
    ResponseCompleted,
    RequestFailed,
    RequestCancelled,
}

/// Hook 派发模式（默认异步，不阻塞响应完成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookMode {
    #[default]
    Async,
    Sync,
}

/// 内建安全 Hook 实现类型（禁止在 Gateway 内嵌入任意代码脚本/Tool Runtime）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    RuntimeEventBridge,
    MetricsCounter,
    AuditLog,
    LocalWebhook,
}

/// 一条 Gateway Hook 订阅规则。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayHookSpec {
    pub id: String,
    pub name: String,
    pub kind: HookKind,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub events: Vec<GatewayHookEvent>,
    #[serde(default)]
    pub mode: HookMode,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Hook 最近投递与隔离状态记录（供控制面观测与错误排查）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDeliveryRecord {
    pub hook_id: String,
    pub event: GatewayHookEvent,
    pub connection_id: String,
    pub ts_ms: u64,
    pub duration_us: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `POST /api/middleware/preview` 响应契约。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewarePreviewResult {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub modified: bool,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    #[serde(default)]
    pub trace: Vec<MiddlewareTraceEntry>,
}
