//! Endpoint and rule registries, policy decisions, and dry-run DTOs.

use super::agents::IngressMode;
use super::default_true_bool;
use super::request_log::{DecisionTrace, FallbackInfo};
use super::routing::RoutingExplanation;
use serde::{Deserialize, Serialize};

/* ------------------------------------------------------------------ */
/* 1.5 Strategy                                                        */
/* ------------------------------------------------------------------ */

/// 五策略词表（`inherit` 只是 UI 选择态，不是数据面决策）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    Inherit,
    Route,
    Keep,
    Passthrough,
    Bypass,
}

/// canonical 策略（discriminated union，`kind` 判别；契约 §1.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Strategy {
    Inherit,
    Route {
        model: String,
        #[serde(default)]
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_provider: Option<String>,
    },
    Keep,
    Passthrough,
    Bypass,
}

/// 规则/数据面动作：`Exclude<Strategy, { kind: "inherit" }>`（契约 §1.6）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RuleAction {
    Route {
        model: String,
        #[serde(default)]
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_provider: Option<String>,
    },
    #[default]
    Keep,
    Passthrough,
    Bypass,
}

impl RuleAction {
    /// 动作的策略词。
    pub fn kind(&self) -> StrategyKind {
        match self {
            RuleAction::Route { .. } => StrategyKind::Route,
            RuleAction::Keep => StrategyKind::Keep,
            RuleAction::Passthrough => StrategyKind::Passthrough,
            RuleAction::Bypass => StrategyKind::Bypass,
        }
    }

    /// route 动作的 (model, provider, fallback_provider)。
    pub fn route_parts(&self) -> (&str, &str, Option<&str>) {
        match self {
            RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => (model, provider, fallback_provider.as_deref()),
            _ => ("", "", None),
        }
    }
}

impl From<&RuleAction> for Strategy {
    fn from(action: &RuleAction) -> Self {
        match action {
            RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => Strategy::Route {
                model: model.clone(),
                provider: provider.clone(),
                fallback_provider: fallback_provider.clone(),
            },
            RuleAction::Keep => Strategy::Keep,
            RuleAction::Passthrough => Strategy::Passthrough,
            RuleAction::Bypass => Strategy::Bypass,
        }
    }
}

/* ------------------------------------------------------------------ */
/* 1.6 RuleMatch / Rule                                                */
/* ------------------------------------------------------------------ */

/// 规则匹配条件：非空字段全部按 fnmatch 通配命中（大小写不敏感）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMatch {
    /// stableKey 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// endpoint id 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// original model 通配（仅 request 阶段生效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// executable basename / app name 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
}

impl RuleMatch {
    /// 无任何约束（匹配一切）。
    pub fn is_empty(&self) -> bool {
        self.app.as_deref().unwrap_or("").is_empty()
            && self.endpoint.as_deref().unwrap_or("").is_empty()
            && self.model.as_deref().unwrap_or("").is_empty()
            && self.process.as_deref().unwrap_or("").is_empty()
    }
}

/// 规则来源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    Agent,
    #[default]
    Custom,
    Default,
}

/// canonical 有序规则（契约 §1.6）。`hits24h` 如实上报（本阶段恒 0）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub origin: RuleOrigin,
    /// 显式顺序；default 规则固定最后。
    pub order: i64,
    #[serde(rename = "match")]
    pub match_: RuleMatch,
    pub action: RuleAction,
    pub hits24h: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hit_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/* ------------------------------------------------------------------ */
/* 1.7 Endpoint                                                        */
/* ------------------------------------------------------------------ */

/// endpoint 支持的协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointProtocol {
    Https,
    Websocket,
}

/// endpoint 内的路由条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRoute {
    pub path: String,
    pub methods: Vec<String>,
    pub protocols: Vec<EndpointProtocol>,
}

/// canonical Endpoint（契约 §1.7；`custom=false` 为内置注册表条目）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub hosts: Vec<String>,
    pub ports: Vec<u16>,
    pub protocols: Vec<EndpointProtocol>,
    /// `openai_responses | openai_chat | anthropic | …`
    pub adapter: String,
    pub routes: Vec<EndpointRoute>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_true_bool")]
    pub custom: bool,
}

/* ------------------------------------------------------------------ */
/* 1.8 BypassRule / BypassSnapshot                                     */
/* ------------------------------------------------------------------ */

/// bypass 作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassScope {
    Global,
    App,
    Endpoint,
}

/// canonical bypass 规则（契约 §1.8）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BypassRule {
    #[serde(default)]
    pub id: String,
    pub scope: BypassScope,
    /// global/endpoint：fnmatch 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// endpoint 可选；TLS 终止后才能匹配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// scope=app。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_stable_key: Option<String>,
    /// scope=app 时可用策略。
    pub policy: BypassPolicyKind,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// app 级 bypass 规则可承载的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassPolicyKind {
    Bypass,
    Keep,
    Route,
}

/// `/api/bypass` 快照（契约 §3.6）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BypassSnapshot {
    /// global bypass host 列表。
    pub global: Vec<String>,
    pub endpoints: Vec<BypassRule>,
    pub apps: Vec<BypassRule>,
}

/* ------------------------------------------------------------------ */
/* §2 PolicyEvaluator 输出 / dry-run                                    */
/* ------------------------------------------------------------------ */

/// 评估阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyPhase {
    PreTls,
    Request,
}

/// canonical 策略决策（唯一 PolicyEvaluator 输出；契约 §2）。
///
/// `decision` 是数据面动作；`strategy` 记录用户请求的策略（bypass 在某些入口
/// 只能降级为 passthrough——trace 解释差异）。`trace` 随 RequestLog 与 dry-run
/// 返回。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDecision {
    /// `route | keep | passthrough | bypass`。
    pub decision: String,
    /// 用户请求的策略（含 `inherit`，见 [`Strategy`]）。
    pub strategy: Strategy,
    pub reason: String,
    pub phase: PolicyPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackInfo>,
    pub request_modified: bool,
    /// legacy 视图的 application policy（`inherit|bypass_llm|bypass_all`）。
    pub app_policy_legacy: String,
    #[serde(default)]
    pub detail: String,
    pub trace: DecisionTrace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_explanation: Option<RoutingExplanation>,
}

impl PolicyDecision {
    /// 最小骨架（其余字段为缺省值）。
    pub fn empty(phase: PolicyPhase) -> Self {
        Self {
            decision: String::new(),
            strategy: Strategy::Inherit,
            reason: String::new(),
            phase,
            selected_rule_id: None,
            rule_name: None,
            endpoint_id: None,
            adapter: None,
            original_model: None,
            actual_model: None,
            provider: None,
            fallback_provider: None,
            fallback: None,
            request_modified: false,
            app_policy_legacy: "inherit".to_string(),
            detail: String::new(),
            trace: Vec::new(),
            routing_explanation: None,
        }
    }

    /// route/keep 都进 Gateway（legacy action `gateway`）；passthrough/bypass
    /// 都是 raw tunnel（legacy action `passthrough`）。默认规则命中的 legacy
    /// reason 归一为 `known_endpoint`（保持 Python 归档行为）。
    pub fn to_gateway(&self) -> bool {
        self.decision == "route" || self.decision == "keep"
    }

    /// legacy `Decision` 形状（frontend 等旧消费者使用）。
    pub fn legacy_view(&self) -> LegacyDecision {
        let mut reason = self.reason.clone();
        if self.to_gateway() {
            let rule = self.selected_rule_id.as_deref().unwrap_or("");
            if rule.is_empty() || rule == "default" {
                reason = "known_endpoint".to_string();
            }
        }
        LegacyDecision {
            action: if self.to_gateway() {
                "gateway".to_string()
            } else {
                "passthrough".to_string()
            },
            reason,
            phase: self.phase,
            endpoint_id: self.endpoint_id.clone(),
            application_policy: self.app_policy_legacy.clone(),
            request_modified: self.request_modified,
            detail: self.detail.clone(),
        }
    }
}

/// legacy `Decision`（`router/policy.py` Decision 同形，proxy frontend 消费）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LegacyDecision {
    /// `gateway | passthrough`。
    pub action: String,
    pub reason: String,
    pub phase: PolicyPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// 字段名沿用 Python `application_policy`。
    #[serde(default)]
    pub application_policy: String,
    pub request_modified: bool,
    #[serde(default)]
    pub detail: String,
}

/// dry-run 输入（契约 §3.7 `POST /api/rules/dry-run`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_stable_key: Option<String>,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub ingress_mode: IngressMode,
}

/// dry-run 两阶段结果（键名沿用 Python `dry_run` 的 `pre_tls`/`request`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunPhases {
    pub pre_tls: PolicyDecision,
    pub request: PolicyDecision,
}

/// dry-run 响应：主决策（有 path 时为 request 阶段）展开在顶层 +
/// 两阶段完整结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunResponse {
    #[serde(flatten)]
    pub primary: PolicyDecision,
    pub phases: DryRunPhases,
}

/* ------------------------------------------------------------------ */
/* §3.5 / §3.7 注册表请求形状                                            */
/* ------------------------------------------------------------------ */

/// `GET /api/endpoints` 响应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointsResponse {
    pub endpoints: Vec<EndpointConfig>,
    /// 注册表文档版本，恒 1。
    pub version: u32,
}

/// `GET /api/rules` / reorder / lifecycle 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesResponse {
    /// 按 order 升序，default 规则固定最后。
    pub rules: Vec<Rule>,
}

/// `POST /api/rules/reorder` 请求：全序 id 列表（必须覆盖全部非 default 规则）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesReorderRequest {
    pub ids: Vec<String>,
}
