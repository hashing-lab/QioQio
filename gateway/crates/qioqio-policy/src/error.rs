//! qioqio-policy 错误类型。

use thiserror::Error;

/// 策略层错误。纯数据校验错误；不含任何 I/O 错误（本 crate 无 I/O）。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PolicyError {
    #[error("rule id {0:?} must match [A-Za-z0-9._:-]{{1,120}}")]
    InvalidRuleId(String),
    #[error("duplicate rule id: {0}")]
    DuplicateRuleId(String),
    #[error("rule id already exists: {0}")]
    RuleExists(String),
    #[error("unknown rule ids: {0:?}")]
    UnknownRuleIds(Vec<String>),
    #[error("reorder ids must not contain duplicates")]
    DuplicateReorderIds,
    #[error("rule origin must be agent|custom|default")]
    InvalidRuleOrigin,
    /// `default` 是保留 id/origin，不接受存储（plan §3.1：保留 id default 拒绝）。
    #[error("id/origin 'default' is reserved; the default rule is synthesized last")]
    ReservedDefaultRule,
    #[error("route action needs a target model")]
    RouteNeedsModel,
    #[error("inherit is a UI state; delete the rule instead")]
    InheritNotStorable,
    #[error("rule action kind must be one of route|keep|passthrough|bypass")]
    InvalidRuleAction,
    #[error("unsupported adapter: {0}")]
    UnsupportedAdapter(String),
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),
    #[error("invalid document: {0}")]
    InvalidDocument(String),
    #[error(
        "provider protocol must be anthropic|openai-chat|openai-responses|gemini|openai-compat"
    )]
    InvalidProviderProtocol,
    #[error("provider health must be ok|degraded|down|unknown")]
    InvalidProviderHealth,
    #[error("provider needs a non-empty id")]
    InvalidProviderId,
    #[error("stable key {0:?} is a diagnostic fallback, not a persistent rule key")]
    InvalidStableKey(String),
    #[error("model config must be an object")]
    InvalidModelDocument,
    #[error("{0} entry {1:?} needs a model")]
    ModelEntryNeedsModel(String, String),
    #[error("unsupported model: {0}")]
    UnsupportedModel(String),
    #[error("sessions must be a map of string to string")]
    InvalidSessions,
    #[error("phase must be pre_tls|request")]
    InvalidPhase,
}
