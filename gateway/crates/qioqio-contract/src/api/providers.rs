//! Provider, model, and subscription wire types.

use super::default_true_bool;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/* ------------------------------------------------------------------ */
/* 1.9 Provider / Model                                                */
/* ------------------------------------------------------------------ */

/// Provider 协议（kebab-case，契约 §1.9）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderProtocol {
    Anthropic,
    OpenaiChat,
    OpenaiResponses,
    Gemini,
    OpenaiCompat,
}

/// Provider 健康四态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealth {
    Ok,
    Degraded,
    Down,
    Unknown,
}

/// Per-provider overrides keyed by the exact upstream model ID.
/// An empty pair in a PATCH clears the override for that ID.
pub type ProviderModelLimits = BTreeMap<String, ModelTokenLimits>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTokenLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}

impl ModelTokenLimits {
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.context_window != Some(0)
            && self.max_output_tokens != Some(0)
            && !matches!((self.context_window, self.max_output_tokens), (Some(c), Some(o)) if o > c)
    }
}

/// canonical Provider（**无密钥**：只有 `keyStored` 布尔，永不回显 Key）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: ProviderProtocol,
    pub hosts: Vec<String>,
    /// 只报布尔，永不回显 Key（ARCH §10）。
    pub key_stored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<bool>,
    pub enabled: bool,
    pub health: ProviderHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<f64>,
    /// $ per 1M tokens (in/out)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_limits: ProviderModelLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Model 能力声明（只有真实探测或验证后 `verified = true`，绝不伪造）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calling: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// 同名模型在不同 Provider 下的独立定价、上下文、API Family 与能力维度。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelEntry {
    pub provider_id: String,
    pub provider_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_in_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_out_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_cache_read_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ModelCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_route: Option<bool>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
}

/// Model 目录条目（支持多 Provider 同一逻辑模型）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_route: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_entries: Option<Vec<ProviderModelEntry>>,
}

/// 官方订阅账号授权方式（仅官方 OAuth 2.0 PKCE 或 RFC 8628 Device Auth，绝不做客户端逆向/Cookie 窃取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAuthMethod {
    OauthPkce,
    DeviceAuth,
}

/// 订阅账号认证状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAuthStatus {
    Active,
    Expiring,
    Expired,
    ReauthRequired,
    Revoked,
    Disabled,
    Pending,
    Error,
}

fn default_adapter_id() -> String {
    "generic_oauth".to_string()
}

fn default_availability() -> String {
    "pending".to_string()
}

/// 订阅账号单个额度时间窗口（百分比、请求次数或独立 Credits 不混合计算）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuotaWindow {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<f64>,
    #[serde(default)]
    pub unlimited: bool,
    #[serde(default)]
    pub stale: bool,
    pub known: bool,
}

/// 订阅账号额度（无法从官方来源获取时 `known = false` 且 `remaining`/`limit` 为 `None`，绝不估算冒充）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SubscriptionQuotaWindow>,
    pub known: bool,
}

impl Default for SubscriptionQuota {
    fn default() -> Self {
        Self {
            remaining: None,
            used: None,
            limit: None,
            unit: None,
            period: None,
            reset_at: None,
            plan_type: None,
            source: "unavailable".to_string(),
            updated_at: None,
            stale: false,
            last_error: None,
            windows: Vec::new(),
            known: false,
        }
    }
}

/// 订阅账号发现的模型记录（明确标注发现来源，绝不把本地推断伪装为官方返回）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `"provider_discovered" | "local_alias" | "inferred"`
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_apis: Vec<String>,
    #[serde(default = "default_true_bool")]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// 订阅适配器统一配置表单字段定义（供 UI 通用渲染，无需按厂商硬编码独立页面）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAdapterFieldSchema {
    pub key: String,
    pub label: String,
    pub field_type: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 已注册的订阅适配器能力描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAdapterDescriptor {
    pub adapter_id: String,
    pub provider_id: String,
    pub display_name: String,
    pub auth_methods: Vec<SubscriptionAuthMethod>,
    pub supports_model_discovery: bool,
    pub supports_quota_query: bool,
    pub supports_token_refresh: bool,
    #[serde(default)]
    pub config_schema: Vec<SubscriptionAdapterFieldSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// 官方订阅账号元数据（**无 Token 明文**：Access/Refresh Token 仅存隔离 Keychain）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAccount {
    pub id: String,
    pub provider_id: String,
    #[serde(default = "default_adapter_id")]
    pub adapter_id: String,
    pub label: String,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_availability")]
    pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    pub auth_method: SubscriptionAuthMethod,
    pub auth_status: SubscriptionAuthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
    #[serde(default)]
    pub available_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_models: Vec<SubscriptionModelRecord>,
    pub health: ProviderHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<SubscriptionQuota>,
    pub token_stored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_discovery_at: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_config: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    pub created_at: f64,
    pub updated_at: f64,
}

/// `POST /api/subscriptions/{id}/auth/start` 响应（PKCE 授权地址或 RFC 8628 User Code）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceAuthStartResponse {
    pub account_id: String,
    pub auth_method: SubscriptionAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    pub state: String,
    pub expires_in_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_secs: Option<u64>,
}

/// `POST /api/providers/{id}/test` 响应（真实连通性/Ping 探测 + 可选模型列表发现，绝不回显密钥）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// RFC3339。
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}
