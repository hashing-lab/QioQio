//! Provider 注册表与路由期 fallback（archive `router/providers.py` 迁移）。
//!
//! - 元数据只有 `keyStored`/`keyUpdatedAt`；密钥材料永远不进本 crate、
//!   不回显、不落盘（ARCH §10）。真实 Keychain 由 platform 提供的
//!   [`KeyStore`] 实现承载，自动化测试注入内存实现。
//! - `resolve_route` 只在请求提交上游**之前**解析 provider/fallback
//!   （ARCH §7）：已提交上游的请求绝不重试或改指其他 provider。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use qioqio_contract::{FallbackInfo, ProviderHealth, ProviderProtocol};

use crate::error::PolicyError;
use qioqio_contract::RuleAction;

/// 适配器 → 兼容的 Provider 协议集合（route 规则只应指向协议匹配的 provider）。
pub fn adapter_protocol_compatible(adapter: &str, protocol: ProviderProtocol) -> bool {
    let accepted: &[ProviderProtocol] = match adapter {
        "openai_chat" => &[ProviderProtocol::OpenaiChat, ProviderProtocol::OpenaiCompat],
        "openai_compat" => &[ProviderProtocol::OpenaiCompat, ProviderProtocol::OpenaiChat],
        "openai_responses" => &[ProviderProtocol::OpenaiResponses],
        "anthropic_messages" => &[ProviderProtocol::Anthropic],
        "gemini" => &[ProviderProtocol::Gemini],
        _ => &[],
    };
    accepted.contains(&protocol)
}

/// 密钥存在性元数据（只有布尔与时间戳，永不接触密钥材料）。
pub trait KeyStore: Send + Sync {
    /// provider 是否已存密钥。查询失败如实返回 false，绝不伪造。
    fn has_key(&self, provider_id: &str) -> bool;
    /// 密钥更新时间；未知时返回 None（不编造时间戳）。
    fn key_updated_at(&self, provider_id: &str) -> Option<f64>;
}

/// 内存密钥元数据存储（测试/离线；永不持久化）。
/// `Clone` 共享同一底层表，便于测试与注册表句柄并存。
#[derive(Debug, Default, Clone)]
pub struct InMemoryKeyStore {
    keys: Arc<Mutex<BTreeMap<String, f64>>>,
}

impl InMemoryKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入密钥元数据（调用方持有真实材料；本 crate 只记时间戳）。
    pub fn set_key(&self, provider_id: &str, stored_at: f64) {
        self.keys
            .lock()
            .expect("key store lock")
            .insert(provider_id.to_string(), stored_at);
    }

    pub fn delete_key(&self, provider_id: &str) -> bool {
        self.keys
            .lock()
            .expect("key store lock")
            .remove(provider_id)
            .is_some()
    }
}

impl KeyStore for InMemoryKeyStore {
    fn has_key(&self, provider_id: &str) -> bool {
        self.keys
            .lock()
            .expect("key store lock")
            .contains_key(provider_id)
    }

    fn key_updated_at(&self, provider_id: &str) -> Option<f64> {
        self.keys
            .lock()
            .expect("key store lock")
            .get(provider_id)
            .copied()
    }
}

/// 共享密钥元数据句柄。
#[derive(Clone)]
pub struct KeyStoreHandle(Arc<dyn KeyStore>);

impl KeyStoreHandle {
    pub fn new(store: Arc<dyn KeyStore>) -> Self {
        Self(store)
    }

    fn inner(&self) -> &dyn KeyStore {
        self.0.as_ref()
    }
}

impl Default for KeyStoreHandle {
    fn default() -> Self {
        Self::new(Arc::new(InMemoryKeyStore::new()))
    }
}

impl std::fmt::Debug for KeyStoreHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyStoreHandle")
    }
}

/// Provider 元数据（providers.json 条目形状；无密钥字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMeta {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "default_protocol")]
    pub protocol: ProviderProtocol,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub local: bool,
    #[serde(default = "default_health")]
    pub health: ProviderHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<f64>,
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
    pub model_limits: qioqio_contract::ProviderModelLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

impl Default for ProviderMeta {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            base_url: String::new(),
            protocol: ProviderProtocol::OpenaiCompat,
            hosts: Vec::new(),
            enabled: true,
            local: false,
            health: ProviderHealth::Unknown,
            p50: None,
            err_rate: None,
            last_check_at: None,
            price: None,
            auth_type: None,
            config_source: None,
            last_error: None,
            discovered_models: None,
            model_limits: BTreeMap::new(),
            created_at: None,
            updated_at: None,
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_protocol() -> ProviderProtocol {
    ProviderProtocol::OpenaiCompat
}
fn default_health() -> ProviderHealth {
    ProviderHealth::Unknown
}

impl ProviderMeta {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.id.trim().is_empty() {
            return Err(PolicyError::InvalidProviderId);
        }
        Ok(())
    }

    /// 是否可用（enabled 且非 down；degraded 仍可用并如实携带健康值）。
    pub fn usable(&self) -> bool {
        self.enabled && self.health != ProviderHealth::Down
    }
}

/// providers.json 文档。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProvidersDocument {
    #[serde(default = "default_doc_version")]
    pub version: u32,
    #[serde(default)]
    pub providers: Vec<ProviderMeta>,
}

fn default_doc_version() -> u32 {
    1
}

/// 路由期 provider 解析结果。
#[derive(Debug, Clone, PartialEq)]
pub struct RouteTarget {
    pub provider: String,
    pub model: String,
    /// 发生 fallback 时记录 from/to/reason（RequestLog.fallback 同形）。
    pub fallback: Option<FallbackInfo>,
    pub note: String,
}

/// Provider 注册表（纯内存；按 id 排序输出）。
#[derive(Debug, Clone, Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, ProviderMeta>,
    keystore: KeyStoreHandle,
}

impl ProviderRegistry {
    /// 默认注册表：内置 mock provider（gateway 测试后端）。
    pub fn with_defaults() -> Self {
        let mut registry = Self::empty();
        for provider in default_providers() {
            registry.providers.insert(provider.id.clone(), provider);
        }
        registry
    }

    /// 空注册表（默认密钥句柄 = 内存实现）。
    pub fn empty() -> Self {
        Self {
            providers: BTreeMap::new(),
            keystore: KeyStoreHandle::default(),
        }
    }

    /// 注入密钥元数据实现（daemon 注入 Keychain-backed；测试注入内存实现）。
    pub fn with_keystore(mut self, keystore: KeyStoreHandle) -> Self {
        self.keystore = keystore;
        self
    }

    /// 从文档构造（严格校验 protocol/health/id）。
    pub fn from_document(doc: &ProvidersDocument) -> Result<Self, PolicyError> {
        let mut registry = Self::empty();
        for provider in &doc.providers {
            provider.validate()?;
            registry
                .providers
                .insert(provider.id.clone(), provider.clone());
        }
        Ok(registry)
    }

    /// 序列化为 providers.json 文档（按 id 排序；0600 写盘归 daemon）。
    pub fn to_document(&self) -> ProvidersDocument {
        ProvidersDocument {
            version: 1,
            providers: self.list().into_iter().cloned().collect(),
        }
    }

    pub fn get(&self, provider_id: &str) -> Option<&ProviderMeta> {
        self.providers.get(provider_id)
    }

    /// 按 id 升序。
    pub fn list(&self) -> Vec<&ProviderMeta> {
        self.providers.values().collect()
    }

    /// upsert（校验后插入；daemon 负责原子写盘）。
    pub fn upsert(&mut self, provider: ProviderMeta) -> Result<ProviderMeta, PolicyError> {
        provider.validate()?;
        self.providers.insert(provider.id.clone(), provider.clone());
        Ok(provider)
    }

    pub fn delete(&mut self, provider_id: &str) -> bool {
        self.providers.remove(provider_id).is_some()
    }

    pub fn mark_health(
        &mut self,
        provider_id: &str,
        health: ProviderHealth,
    ) -> Option<ProviderMeta> {
        let provider = self.providers.get_mut(provider_id)?;
        provider.health = health;
        Some(provider.clone())
    }

    /// 密钥元数据：已存储？
    pub fn key_stored(&self, provider_id: &str) -> bool {
        self.keystore.inner().has_key(provider_id)
    }

    /// 密钥元数据：更新时间（未知如实 None）。
    pub fn key_updated_at(&self, provider_id: &str) -> Option<f64> {
        self.keystore.inner().key_updated_at(provider_id)
    }

    /// canonical ProviderConfig 视图（contract §1.9；只有 keyStored 布尔）。
    pub fn to_contract(&self, provider: &ProviderMeta) -> qioqio_contract::ProviderConfig {
        qioqio_contract::ProviderConfig {
            id: provider.id.clone(),
            name: provider.name.clone(),
            base_url: provider.base_url.clone(),
            protocol: provider.protocol,
            hosts: provider.hosts.clone(),
            key_stored: self.key_stored(&provider.id),
            key_updated_at: self.key_updated_at(&provider.id),
            local: Some(provider.local),
            enabled: provider.enabled,
            health: provider.health,
            p50: provider.p50,
            err_rate: provider.err_rate,
            last_check_at: provider.last_check_at,
            price: provider.price,
            auth_type: provider.auth_type.clone(),
            config_source: provider.config_source.clone(),
            last_error: provider.last_error.clone(),
            discovered_models: provider.discovered_models.clone(),
            model_limits: provider.model_limits.clone(),
            created_at: provider.created_at,
            updated_at: provider.updated_at,
        }
    }

    /// 原地修改既有 Provider 元数据。
    pub fn patch_in_place<F>(&mut self, provider_id: &str, f: F) -> Option<ProviderMeta>
    where
        F: FnOnce(&mut ProviderMeta),
    {
        let provider = self.providers.get_mut(provider_id)?;
        f(provider);
        Some(provider.clone())
    }

    /// 路由期解析（route-time only；ARCH §7）。
    ///
    /// 返回 None 表示配置的 provider 与 fallback 都不可用：调用方必须降级为
    /// keep（观察不改写），绝不静默失败或不安全重试。
    pub fn resolve_route(&self, action: &RuleAction) -> Option<RouteTarget> {
        let (model, requested, fallback_id) = match action {
            RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => (
                model.clone(),
                provider.clone(),
                fallback_provider.clone().unwrap_or_default(),
            ),
            _ => return None,
        };
        let primary: Option<&ProviderMeta> = if requested.is_empty() {
            None
        } else {
            self.get(&requested)
        };
        if primary.is_none() && !requested.is_empty() {
            // 未知 provider id：没有安全的自动选择。
            return None;
        }
        if primary.is_some_and(ProviderMeta::usable) {
            let primary = primary.unwrap();
            return Some(RouteTarget {
                provider: primary.id.clone(),
                model,
                fallback: None,
                note: "primary provider usable".to_string(),
            });
        }
        let primary_id = primary
            .map(|p| p.id.as_str())
            .unwrap_or(requested.as_str())
            .to_string();
        let fallback: Option<&ProviderMeta> = if fallback_id.is_empty() {
            None
        } else {
            self.get(&fallback_id)
        };
        if fallback.is_some_and(|f| f.usable() && f.id != primary_id) {
            let fallback = fallback.unwrap();
            let reason = match primary {
                Some(p) => format!("provider_unavailable:{}", health_word(p.health)),
                None => "provider_unavailable:missing".to_string(),
            };
            return Some(RouteTarget {
                provider: fallback.id.clone(),
                model,
                fallback: Some(FallbackInfo {
                    from: if primary_id.is_empty() {
                        "(none)".to_string()
                    } else {
                        primary_id
                    },
                    to: fallback.id.clone(),
                    reason,
                }),
                note: "primary provider unavailable; explicit fallback used".to_string(),
            });
        }
        None
    }
}

fn health_word(health: ProviderHealth) -> &'static str {
    match health {
        ProviderHealth::Ok => "ok",
        ProviderHealth::Degraded => "degraded",
        ProviderHealth::Down => "down",
        ProviderHealth::Unknown => "unknown",
    }
}

/// 内置默认 provider（archive `DEFAULT_PROVIDERS`；8787 = 本地 gateway）。
pub fn default_providers() -> Vec<ProviderMeta> {
    vec![ProviderMeta {
        id: "mock".to_string(),
        name: "QioQio Mock Provider".to_string(),
        base_url: "http://127.0.0.1:8787".to_string(),
        protocol: ProviderProtocol::OpenaiCompat,
        hosts: vec!["127.0.0.1".to_string()],
        enabled: true,
        local: true,
        health: ProviderHealth::Ok,
        config_source: Some("builtin".to_string()),
        ..ProviderMeta::default()
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, health: ProviderHealth, enabled: bool) -> ProviderMeta {
        ProviderMeta {
            id: id.to_string(),
            name: id.to_string(),
            base_url: format!("https://{id}.example"),
            protocol: ProviderProtocol::OpenaiChat,
            hosts: vec![],
            enabled,
            local: false,
            health,
            ..ProviderMeta::default()
        }
    }

    fn route(provider: &str, fallback: &str) -> RuleAction {
        RuleAction::Route {
            model: "mock-strong".into(),
            provider: provider.into(),
            fallback_provider: if fallback.is_empty() {
                None
            } else {
                Some(fallback.into())
            },
        }
    }

    #[test]
    fn invalid_protocol_and_health_rejected_on_parse() {
        // serde 层直接拒绝未知词表。
        assert!(
            serde_json::from_value::<ProviderMeta>(serde_json::json!({
                "id": "x", "protocol": "unknown-proto"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ProviderMeta>(serde_json::json!({
                "id": "x", "protocol": "openai-chat", "health": "exploded"
            }))
            .is_err()
        );
    }

    #[test]
    fn upsert_patch_delete_roundtrip() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("openai", ProviderHealth::Unknown, true))
            .unwrap();
        assert!(reg.get("openai").is_some());
        let patched = reg.mark_health("openai", ProviderHealth::Degraded).unwrap();
        assert_eq!(patched.health, ProviderHealth::Degraded);
        // degraded 仍可用。
        assert!(patched.usable());
        let disabled = ProviderMeta {
            enabled: false,
            ..provider("openai", ProviderHealth::Ok, false)
        };
        assert!(!disabled.usable());
        assert!(reg.delete("openai"));
        assert!(!reg.delete("openai"));
        assert!(reg.get("openai").is_none());
    }

    #[test]
    fn primary_usable_no_fallback() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("primary", ProviderHealth::Ok, true))
            .unwrap();
        let target = reg.resolve_route(&route("primary", "")).unwrap();
        assert_eq!(target.provider, "primary");
        assert!(target.fallback.is_none());
    }

    #[test]
    fn primary_down_with_healthy_fallback() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("primary", ProviderHealth::Down, true))
            .unwrap();
        reg.upsert(provider("backup", ProviderHealth::Ok, true))
            .unwrap();
        let target = reg.resolve_route(&route("primary", "backup")).unwrap();
        assert_eq!(target.provider, "backup");
        assert_eq!(
            target.fallback,
            Some(FallbackInfo {
                from: "primary".into(),
                to: "backup".into(),
                reason: "provider_unavailable:down".into(),
            })
        );
    }

    #[test]
    fn primary_down_no_fallback_returns_none() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("primary", ProviderHealth::Down, true))
            .unwrap();
        assert!(reg.resolve_route(&route("primary", "")).is_none());
    }

    #[test]
    fn down_fallback_not_used() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("primary", ProviderHealth::Down, true))
            .unwrap();
        reg.upsert(provider("backup", ProviderHealth::Down, true))
            .unwrap();
        assert!(reg.resolve_route(&route("primary", "backup")).is_none());
    }

    #[test]
    fn unknown_primary_provider_returns_none() {
        let reg = ProviderRegistry::empty();
        assert!(reg.resolve_route(&route("ghost", "")).is_none());
    }

    #[test]
    fn disabled_provider_is_unusable() {
        // test_dry_run_provider_fallback_matches_data_plane：enabled=false → 不可用。
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("anthropic", ProviderHealth::Ok, true))
            .unwrap();
        reg.mark_health("anthropic", ProviderHealth::Ok);
        let disabled = ProviderMeta {
            enabled: false,
            ..provider("anthropic", ProviderHealth::Ok, false)
        };
        reg.upsert(disabled).unwrap();
        assert!(reg.resolve_route(&route("anthropic", "")).is_none());
    }

    #[test]
    fn key_metadata_only_never_material() {
        let mut reg = ProviderRegistry::empty();
        reg.upsert(provider("prov", ProviderHealth::Unknown, true))
            .unwrap();
        assert!(!reg.key_stored("prov"));
        // InMemoryKeyStore 只存时间戳；密钥材料留在调用方。
        let store = InMemoryKeyStore::new();
        store.set_key("prov", 1710000000.0);
        let reg = reg.with_keystore(KeyStoreHandle::new(Arc::new(store)));
        assert!(reg.key_stored("prov"));
        assert_eq!(reg.key_updated_at("prov"), Some(1710000000.0));
        let meta = reg.get("prov").unwrap();
        let json = serde_json::to_value(reg.to_contract(meta)).unwrap();
        assert!(json.get("key").is_none());
        assert_eq!(json["keyStored"], true);
    }

    #[test]
    fn default_registry_has_mock_provider() {
        let reg = ProviderRegistry::with_defaults();
        assert!(reg.get("mock").is_some());
    }

    #[test]
    fn adapter_protocol_compat_table() {
        assert!(adapter_protocol_compatible(
            "openai_chat",
            ProviderProtocol::OpenaiChat
        ));
        assert!(adapter_protocol_compatible(
            "openai_chat",
            ProviderProtocol::OpenaiCompat
        ));
        assert!(!adapter_protocol_compatible(
            "openai_responses",
            ProviderProtocol::OpenaiChat
        ));
        assert!(adapter_protocol_compatible(
            "anthropic_messages",
            ProviderProtocol::Anthropic
        ));
        assert!(adapter_protocol_compatible(
            "gemini",
            ProviderProtocol::Gemini
        ));
        assert!(!adapter_protocol_compatible(
            "gemini",
            ProviderProtocol::Anthropic
        ));
    }
}
