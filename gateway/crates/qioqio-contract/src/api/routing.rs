//! Routing, affinity, retry, circuit, and intent wire types.

use super::default_true_bool;
use serde::{Deserialize, Serialize};

/* ------------------------------------------------------------------ */
/* 1.9.1 Stage 04: Routing Groups, Strategies & Intent Routing        */
/* ------------------------------------------------------------------ */

/// 可解释路由策略（12 种）。每种策略均定义输入数据源、缺失数据处理、并列规则与回退语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    Fixed,
    #[default]
    InOrder,
    RoundRobin,
    Weighted,
    LeastUsed,
    SpeedFirst,
    CheapestFirst,
    SmallContextFirst,
    QuotaFirst,
    UseBeforeExpiry,
    FreeFirst,
    Drain,
}

fn default_weight_one() -> u32 {
    1
}

/* ------------------------------------------------------------------ */
/* 1.9.2 Stage 05: Session Affinity, Retry / Failover & Circuit       */
/* ------------------------------------------------------------------ */

/// Session Affinity 模式（5 种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AffinityMode {
    /// 根据缓存收益、健康与当前会话状态自动维持粘性（默认）。
    #[default]
    Auto,
    /// 同一 Session 固定候选账号 / Provider（不健康时允许切换）。
    Session,
    /// 同一轮请求内固定（跨请求不保持）。
    Turn,
    /// 明确关闭粘性。
    Off,
    /// 严格固定：目标不可用时报错拒绝，绝不静默切换。
    Strict,
}

/// Session Key 来源（透明标记是否退化到局部派生键，绝不假装存在全局精确会话 ID）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionKeySource {
    ExplicitHeader,
    ExplicitBody,
    LaunchSession,
    LocalDerived,
    #[default]
    None,
}

/// 请求失败细粒度分类（禁止把部分流输出 / 认证 / 客户端取消混为一般错误盲目重放）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    ConnectFailed,
    TlsHandshakeFailed,
    TlsVerifyFailed,
    HttpAuthError,
    HttpRateLimited,
    HttpServerError,
    HttpClientError,
    UpstreamTimeout,
    ResponseAborted,
    PartialStreamDelivered,
    ClientCancelled,
    ProtocolIncompatible,
}

/// 熔断器三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    #[default]
    Closed,
    Open,
    HalfOpen,
}

fn default_max_attempts() -> u8 {
    2
}
fn default_cooldown_secs() -> u64 {
    30
}
fn default_probe_limit() -> u32 {
    1
}

/// Failover 与安全重试策略（避免分层重试引发请求风暴，禁止部分流式输出后盲目重放）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailoverPolicy {
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u8,
    #[serde(default = "default_true_bool")]
    pub retry_on_connect_error: bool,
    #[serde(default = "default_true_bool")]
    pub retry_on_rate_limit: bool,
    #[serde(default = "default_true_bool")]
    pub retry_on_server_error: bool,
    #[serde(default)]
    pub retry_on_timeout: bool,
    #[serde(default)]
    pub allow_non_idempotent_retry: bool,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_probe_limit")]
    pub half_open_probe_limit: u32,
}

impl Default for FailoverPolicy {
    fn default() -> Self {
        Self {
            max_attempts: default_max_attempts(),
            retry_on_connect_error: true,
            retry_on_rate_limit: true,
            retry_on_server_error: true,
            retry_on_timeout: false,
            allow_non_idempotent_retry: false,
            cooldown_secs: default_cooldown_secs(),
            half_open_probe_limit: default_probe_limit(),
        }
    }
}

/// 单次尝试记录（每次候选选择、失败分类与切换理由）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptRecord {
    pub attempt: u8,
    pub candidate_id: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub latency_ms: f64,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Provider 熔断与渐进恢复状态快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCircuitSnapshot {
    pub provider_id: String,
    pub state: CircuitState,
    pub failure_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<f64>,
    pub probes_in_flight: u32,
    pub recovery_ramp_pct: u8,
}

/// RequestLog 携带的 Session Affinity 观测字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestAffinityInfo {
    pub mode: AffinityMode,
    pub hit: bool,
    pub session_key_source: SessionKeySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_limitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_candidate_id: Option<String>,
    #[serde(default)]
    pub switched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_reason: Option<String>,
}

/// Routing Group 单个候选目标（可绑定 Provider / Model / 官方订阅账号，或浅层嵌套子 Group）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_group_id: Option<String>,
    #[serde(default = "default_weight_one")]
    pub weight: u32,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub is_free: bool,
}

/// Routing Group 定义（支持版本冻结、优先级列表与确定性 fallback Group）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub strategy: RoutingStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub candidates: Vec<RoutingCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_group_id: Option<String>,
    #[serde(default)]
    pub affinity_mode: AffinityMode,
    #[serde(default)]
    pub failover_policy: FailoverPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Intent 规则匹配条件（只消费真实可获取请求元数据）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentMatchConditions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// 单个 Intent 分类定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentCategory {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub target_group_id: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub match_conditions: IntentMatchConditions,
}

fn default_intent_timeout_ms() -> u64 {
    2000
}

/// 可选 Intent Routing 配置（默认关闭；分类模型与候选路由解耦）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentRouterConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_model_id: Option<String>,
    #[serde(default = "default_intent_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_group_id: Option<String>,
    #[serde(default)]
    pub session_intent_persistence: bool,
    #[serde(default = "default_true_bool")]
    pub minimize_input: bool,
    #[serde(default)]
    pub categories: Vec<IntentCategory>,
}

impl Default for IntentRouterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            classifier_provider_id: None,
            classifier_model_id: None,
            timeout_ms: default_intent_timeout_ms(),
            default_group_id: None,
            session_intent_persistence: false,
            minimize_input: true,
            categories: Vec::new(),
        }
    }
}

/// 被资格过滤器排除的候选及原因（可解释路由轨迹）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedCandidate {
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub reason: String,
}

/// 策略排序后的合格候选列表条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedCandidate {
    pub rank: usize,
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub score_summary: String,
}

/// Intent Routing 分类与回退轨迹。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentDecisionTrace {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_intent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub inherited_from_session: bool,
}

/// 单次请求的完整可解释路由决策说明（版本、规则/意图、过滤与排序、粘性、故障切换、最终选择）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingExplanation {
    pub config_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<RoutingStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentDecisionTrace>,
    #[serde(default)]
    pub excluded_candidates: Vec<ExcludedCandidate>,
    #[serde(default)]
    pub ranked_candidates: Vec<RankedCandidate>,
    #[serde(default)]
    pub affinity_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_mode: Option<AffinityMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_source: Option<SessionKeySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_limitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_error: Option<String>,
    #[serde(default)]
    pub failover_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failover_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<AttemptRecord>,
}
