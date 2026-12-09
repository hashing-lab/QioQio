//! Runtime event and event evidence wire types.

use super::agents::AttributionConfidence;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/* ------------------------------------------------------------------ */
/* 1.12 RuntimeEvent                                                    */
/* ------------------------------------------------------------------ */

/// 事件来源（契约 §1.12）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventSource {
    Frontend,
    Gateway,
    Mitm,
    Watchdog,
    Control,
    Launch,
}

/// 事件作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventScope {
    Connection,
    Request,
    Session,
    System,
}

/// 观测性质：直接观测或推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventObservation {
    Observed,
    Inferred,
}

/// 证据引用（日志行 / flow id），不嵌正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEvidence {
    pub kind: String,
    pub r#ref: String,
}

/// 已知事件类型（开放集合；`type` 字段本身是 string，未知类型必须原样保留）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntimeEventType {
    #[serde(rename = "request.started")]
    RequestStarted,
    #[serde(rename = "request.completed")]
    RequestCompleted,
    #[serde(rename = "agent.seen")]
    AgentSeen,
    #[serde(rename = "launch.updated")]
    LaunchUpdated,
    #[serde(rename = "proxy.changed")]
    ProxyChanged,
    #[serde(rename = "proxy.external_change")]
    ProxyExternalChange,
    #[serde(rename = "health.changed")]
    HealthChanged,
    #[serde(rename = "recovery.phase")]
    RecoveryPhase,
    #[serde(rename = "session.failed")]
    SessionFailed,
}

impl RuntimeEventType {
    /// 事件类型字符串（`request.started` 等点分小写形式）。
    pub fn as_str(&self) -> &'static str {
        match self {
            RuntimeEventType::RequestStarted => "request.started",
            RuntimeEventType::RequestCompleted => "request.completed",
            RuntimeEventType::AgentSeen => "agent.seen",
            RuntimeEventType::LaunchUpdated => "launch.updated",
            RuntimeEventType::ProxyChanged => "proxy.changed",
            RuntimeEventType::ProxyExternalChange => "proxy.external_change",
            RuntimeEventType::HealthChanged => "health.changed",
            RuntimeEventType::RecoveryPhase => "recovery.phase",
            RuntimeEventType::SessionFailed => "session.failed",
        }
    }
}

/// 运行时事件（SSE `data` 载荷；契约 §1.12）。`payload` 只允许元数据，
/// 禁止 prompt/密钥/响应正文。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    /// 事件类型字符串（开放集合，如 `request.started`）。
    pub r#type: String,
    pub source: RuntimeEventSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Vec<EventEvidence>>,
    pub observation: RuntimeEventObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<AttributionConfidence>,
    pub scope: RuntimeEventScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl RuntimeEvent {
    /// 以已知事件类型构造（`type` 用 [`RuntimeEventType::as_str`]）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        at: u64,
        event_type: RuntimeEventType,
        source: RuntimeEventSource,
        observation: RuntimeEventObservation,
        scope: RuntimeEventScope,
    ) -> Self {
        Self {
            id: id.into(),
            at,
            r#type: event_type.as_str().to_string(),
            source,
            launch_session_id: None,
            request_id: None,
            agent_id: None,
            evidence: None,
            observation,
            confidence: None,
            scope,
            payload: None,
        }
    }
}
