//! Provider 管理、Keychain 凭据元数据隔离、HTTP/HTTPS 严格 TLS 探测与模型发现。
//!
//! 安全红线：
//! - 密钥永不落盘 `providers.json` 或 `key-meta.json`，永不进入错误/日志/响应体；
//! - `ScopedCredentialReader` 强制按 `provider_id` 隔离 Keychain 访问，拒绝跨 Provider 读取；
//! - 探测与模型发现复用 [`UpstreamTls`] 强制系统 CA 与 Hostname 校验，绝不绕过 TLS Pinning；
//! - 删除 Provider 前检测是否有 `RuleAction::Route` 引用它，无 `force=true` 返回 409 `provider_in_use`，
//!   强制删除时同步清理/降级关联路由（先推 fallback，无可用 fallback 则降级 `keep`），绝不留下悬空引用。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use qioqio_contract::{ProviderHealth, ProviderProtocol, ProviderTestResult, RuleAction};
use qioqio_gateway::PolicyPlane;
use qioqio_gateway::tls::UpstreamTls;
use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};
use qioqio_policy::providers::{KeyStore, ProviderMeta, ProviderRegistry};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use crate::launch::format_unix_rfc3339;
use crate::paths::write_private_atomic;

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// 仅记录各 Provider Key 更新时间戳（`<home>/config/key-meta.json`），绝不含任何密钥材料。
pub struct KeychainKeyStore {
    keychain: Arc<dyn KeychainBackend>,
    meta_path: Option<PathBuf>,
    updated_at: Mutex<BTreeMap<String, f64>>,
}

impl std::fmt::Debug for KeychainKeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeychainKeyStore")
            .field("meta_path", &self.meta_path)
            .finish()
    }
}

impl KeychainKeyStore {
    #[must_use]
    pub fn load_or_init(keychain: Arc<dyn KeychainBackend>, meta_path: Option<PathBuf>) -> Self {
        let initial: BTreeMap<String, f64> = meta_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<KeyMetaDoc>(&raw).ok())
            .map(|doc| doc.updated_at)
            .unwrap_or_default();
        Self {
            keychain,
            meta_path,
            updated_at: Mutex::new(initial),
        }
    }

    /// 写入（或更新）指定 Provider 的 API Key 到 Keychain，并记录更新时间。
    ///
    /// # Errors
    /// Provider 密钥为空或 Keychain 写入失败（错误文本已剥离密钥）。
    pub fn set_key(&self, provider_id: &str, raw_key: &str, now_secs: f64) -> Result<(), String> {
        let trimmed = raw_key.trim();
        if trimmed.is_empty() {
            return Err("provider key cannot be empty".into());
        }
        let secret = SecretString::new(trimmed);
        self.keychain
            .save(&KeyRef::provider(provider_id), &secret)
            .map_err(|err| scrub_secrets(&format!("save key failed: {err}"), &[trimmed]))?;
        let doc = {
            let mut guard = self
                .updated_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(provider_id.to_string(), now_secs);
            KeyMetaDoc {
                version: 1,
                updated_at: guard.clone(),
            }
        };
        if let Some(path) = self.meta_path.as_deref() {
            write_json_private(path, &doc)?;
        }
        Ok(())
    }

    /// 从 Keychain 删除指定 Provider 的 API Key。
    ///
    /// # Errors
    /// Keychain 删除失败或元数据落盘失败。
    pub fn delete_key(&self, provider_id: &str) -> Result<bool, String> {
        let deleted = self
            .keychain
            .delete(&KeyRef::provider(provider_id))
            .map_err(|err| format!("delete key failed: {err}"))?;
        let doc = {
            let mut guard = self
                .updated_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(provider_id);
            KeyMetaDoc {
                version: 1,
                updated_at: guard.clone(),
            }
        };
        if let Some(path) = self.meta_path.as_deref() {
            write_json_private(path, &doc)?;
        }
        Ok(deleted)
    }

    /// 读取指定 Provider 密钥（严格通过 `ScopedCredentialReader` 校验作用域）。
    #[must_use]
    pub fn scoped_reader(&self, allowed_provider_id: &str) -> ScopedCredentialReader {
        ScopedCredentialReader {
            allowed_provider_id: allowed_provider_id.to_string(),
            keychain: Arc::clone(&self.keychain),
        }
    }
}

impl KeyStore for KeychainKeyStore {
    fn has_key(&self, provider_id: &str) -> bool {
        self.keychain
            .exists(&KeyRef::provider(provider_id))
            .unwrap_or(false)
    }

    fn key_updated_at(&self, provider_id: &str) -> Option<f64> {
        let local = self
            .updated_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(provider_id)
            .copied();
        local.or_else(|| {
            self.keychain
                .updated_at(&KeyRef::provider(provider_id))
                .ok()
                .flatten()
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct KeyMetaDoc {
    version: u32,
    updated_at: BTreeMap<String, f64>,
}

/// 隔离作用域凭据读取器：单个 Provider 适配器仅允许读取自己 ID 对应的密钥。
#[derive(Clone)]
pub struct ScopedCredentialReader {
    allowed_provider_id: String,
    keychain: Arc<dyn KeychainBackend>,
}

impl ScopedCredentialReader {
    #[must_use]
    pub fn new(allowed_provider_id: impl Into<String>, keychain: Arc<dyn KeychainBackend>) -> Self {
        Self {
            allowed_provider_id: allowed_provider_id.into(),
            keychain,
        }
    }

    /// 读取当前作用域允许的 Provider 密钥；请求其他 `provider_id` 一律拒绝。
    ///
    /// # Errors
    /// 跨 Provider 越权访问或底层 Keychain 错误。
    pub fn read_key(&self, requested_provider_id: &str) -> Result<Option<SecretString>, String> {
        if requested_provider_id != self.allowed_provider_id {
            return Err(format!(
                "cross_provider_credential_denied: '{}' cannot read key of '{}'",
                self.allowed_provider_id, requested_provider_id
            ));
        }
        self.keychain
            .load(&KeyRef::provider(requested_provider_id))
            .map_err(|err| format!("load provider key failed: {err}"))
    }
}

/// 剥离日志/错误字符串中可能残留的密钥材料与 Bearer/x-api-key 值。
#[must_use]
pub fn scrub_secrets(raw: &str, known_secrets: &[&str]) -> String {
    let mut out = raw.to_string();
    for secret in known_secrets {
        let s = secret.trim();
        if !s.is_empty() && s.len() >= 4 {
            out = out.replace(s, "[REDACTED]");
        }
    }
    out = scrub_prefix_tokens(&out, "sk-");
    out = scrub_prefix_tokens(&out, "ghu_");
    out = scrub_prefix_tokens(&out, "gho_");
    out = scrub_prefix_tokens(&out, "ghp_");
    out = scrub_header_token(&out, "Bearer ");
    out = scrub_header_token(&out, "bearer ");
    out = scrub_header_token(&out, "token ");
    out
}

fn scrub_prefix_tokens(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let token_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(after.len());
        if token_len >= 10 {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(&after[..token_len]);
        }
        rest = &after[token_len..];
    }
    out.push_str(rest);
    out
}

fn scrub_header_token(input: &str, marker: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(marker) {
        out.push_str(&rest[..idx + marker.len()]);
        let after = &rest[idx + marker.len()..];
        let token_len = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
            .unwrap_or(after.len());
        if token_len >= 4 {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(&after[..token_len]);
        }
        rest = &after[token_len..];
    }
    out.push_str(rest);
    out
}

/// Provider PATCH 请求字段。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPatchInput {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<ProviderProtocol>,
    pub hosts: Option<Vec<String>>,
    pub local: Option<bool>,
    pub enabled: Option<bool>,
    pub health: Option<ProviderHealth>,
    pub price: Option<(f64, f64)>,
    pub auth_type: Option<String>,
    pub discovered_models: Option<Vec<String>>,
    #[serde(default)]
    pub model_limits: qioqio_contract::ProviderModelLimits,
}

fn validate_limits(limits: &qioqio_contract::ProviderModelLimits) -> Result<(), String> {
    for (model, entry) in limits {
        if model.trim().is_empty() || model != model.trim() || model.chars().any(char::is_control) {
            return Err("invalid model ID for token limits".into());
        }
        if !entry.is_valid() {
            return Err("token limits must be positive and output cannot exceed context".into());
        }
    }
    Ok(())
}

fn register_configured_models(meta: &mut ProviderMeta) {
    for model in meta.model_limits.keys() {
        let ids = meta.discovered_models.get_or_insert_default();
        if !ids.contains(model) {
            ids.push(model.clone());
        }
    }
}

/// Provider 删除错误。
#[derive(Debug)]
pub enum ProviderDeleteError {
    NotFound,
    InUse(Vec<String>),
    Storage(String),
}

/// 创建新 Provider 并原子落盘（禁止携带明文 `key` 字段）。
///
/// # Errors
/// ID 重复、参数非法或写盘失败。
pub fn create_provider(
    input: ProviderMeta,
    plane: &PolicyPlane,
    providers_path: &Path,
    now_ms: f64,
) -> Result<ProviderMeta, String> {
    let mut meta = input;
    validate_limits(&meta.model_limits)?;
    meta.model_limits.retain(|_, v| *v != qioqio_contract::ModelTokenLimits::default());
    register_configured_models(&mut meta);
    meta.id = meta.id.trim().to_string();
    if meta.id.is_empty() {
        return Err("provider id cannot be empty".into());
    }
    if meta.base_url.trim().is_empty() {
        return Err("provider baseUrl cannot be empty".into());
    }
    meta.base_url = meta.base_url.trim().to_string();
    if meta.name.trim().is_empty() {
        meta.name = meta.id.clone();
    }
    if meta.hosts.is_empty()
        && let Ok((host, _, _)) = parse_http_url(&meta.base_url)
    {
        meta.hosts.push(host);
    }
    if meta.config_source.is_none() {
        meta.config_source = Some("manual".to_string());
    }
    if meta.auth_type.is_none() {
        meta.auth_type = Some(if meta.local { "none" } else { "api_key" }.to_string());
    }
    meta.created_at = Some(now_ms);
    meta.updated_at = Some(now_ms);

    let mut reg = plane
        .providers()
        .map(|p| (*p).clone())
        .unwrap_or_else(ProviderRegistry::empty);
    if reg.get(&meta.id).is_some() {
        return Err(format!("provider '{}' already exists", meta.id));
    }
    let created = reg.upsert(meta).map_err(|e| e.to_string())?;
    persist_providers_strict(providers_path, &reg)?;
    plane.update_providers(reg);
    Ok(created)
}

/// 更新 Provider 配置并热更新到 `PolicyPlane`。
///
/// # Errors
/// 校验或写盘失败。
pub fn patch_provider(
    provider_id: &str,
    patch: ProviderPatchInput,
    plane: &PolicyPlane,
    providers_path: &Path,
    now_ms: f64,
) -> Result<Option<ProviderMeta>, String> {
    let mut reg = plane
        .providers()
        .map(|p| (*p).clone())
        .unwrap_or_else(ProviderRegistry::empty);
    validate_limits(&patch.model_limits)?;
    let Some(updated) = reg.patch_in_place(provider_id, |meta| {
        for (id, limits) in patch.model_limits {
            if limits == qioqio_contract::ModelTokenLimits::default() {
                meta.model_limits.remove(&id);
            } else {
                meta.model_limits.insert(id, limits);
            }
        }
        register_configured_models(meta);
        if let Some(ref name) = patch.name
            && !name.trim().is_empty()
        {
            meta.name = name.trim().to_string();
        }
        let prev_base_url = meta.base_url.clone();
        if let Some(ref url) = patch.base_url
            && !url.trim().is_empty()
        {
            meta.base_url = url.trim().to_string();
        }
        if let Some(protocol) = patch.protocol {
            meta.protocol = protocol;
        }
        if let Some(ref hosts) = patch.hosts {
            meta.hosts = hosts.clone();
        } else if meta.base_url != prev_base_url
            && let Ok((new_host, _, _)) = parse_http_url(&meta.base_url)
        {
            if let Ok((old_host, _, _)) = parse_http_url(&prev_base_url)
                && !old_host.eq_ignore_ascii_case(&new_host)
            {
                meta.hosts.retain(|h| !h.eq_ignore_ascii_case(&old_host));
            }
            if !meta.hosts.iter().any(|h| h.eq_ignore_ascii_case(&new_host)) {
                meta.hosts.push(new_host);
            }
        }
        if let Some(local) = patch.local {
            meta.local = local;
        }
        if let Some(enabled) = patch.enabled {
            meta.enabled = enabled;
        }
        if let Some(health) = patch.health {
            meta.health = health;
        }
        if let Some(price) = patch.price {
            meta.price = Some(price);
        }
        if let Some(ref auth_type) = patch.auth_type {
            meta.auth_type = Some(auth_type.clone());
        }
        if let Some(ref incoming_models) = patch.discovered_models {
            let mut merged = meta.discovered_models.clone().unwrap_or_default();
            for m in incoming_models {
                let clean = m.trim();
                if !clean.is_empty() && !merged.iter().any(|x| x == clean) {
                    merged.push(clean.to_string());
                }
            }
            if !merged.is_empty() {
                meta.discovered_models = Some(merged);
            }
        }
        meta.updated_at = Some(now_ms);
    }) else {
        return Ok(None);
    };
    persist_providers_strict(providers_path, &reg)?;
    plane.update_providers(reg);
    Ok(Some(updated))
}

/// 删除 Provider；若存在路由规则引用且 `force=false` 返回 `InUse`；`force=true` 自动迁移关联规则避免悬空。
pub fn delete_provider(
    provider_id: &str,
    force: bool,
    plane: &PolicyPlane,
    key_store: &KeychainKeyStore,
    providers_path: &Path,
    rules_path: &Path,
) -> Result<(), ProviderDeleteError> {
    let mut reg = plane
        .providers()
        .map(|p| (*p).clone())
        .unwrap_or_else(ProviderRegistry::empty);
    if reg.get(provider_id).is_none() {
        return Err(ProviderDeleteError::NotFound);
    }

    let current_rules = plane.rules();
    let referencing_ids: Vec<String> = current_rules
        .ordered_rules()
        .iter()
        .filter_map(|rule| match &rule.action {
            RuleAction::Route {
                provider,
                fallback_provider,
                ..
            } if provider == provider_id || fallback_provider.as_deref() == Some(provider_id) => {
                Some(rule.id.clone())
            }
            _ => None,
        })
        .collect();

    if !referencing_ids.is_empty() && !force {
        return Err(ProviderDeleteError::InUse(referencing_ids));
    }

    if !referencing_ids.is_empty() {
        let mut doc = current_rules.to_document();
        for rule in &mut doc.rules {
            if let RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } = &rule.action
            {
                if provider == provider_id {
                    if let Some(fb) = fallback_provider
                        .clone()
                        .filter(|f| !f.is_empty() && f != provider_id)
                    {
                        rule.action = RuleAction::Route {
                            model: model.clone(),
                            provider: fb,
                            fallback_provider: None,
                        };
                    } else {
                        // 无安全替代 Provider 时降级为 `keep`，绝不留下指向已删除 Provider 的悬空路由。
                        rule.action = RuleAction::Keep;
                    }
                } else if fallback_provider.as_deref() == Some(provider_id) {
                    rule.action = RuleAction::Route {
                        model: model.clone(),
                        provider: provider.clone(),
                        fallback_provider: None,
                    };
                }
            }
        }
        let next_rules = qioqio_policy::rules::OrderedRuleStore::from_document(&doc)
            .map_err(|e| ProviderDeleteError::Storage(e.to_string()))?;
        write_json_private(rules_path, &next_rules.to_document())
            .map_err(ProviderDeleteError::Storage)?;
        plane.update_rules(next_rules);
    }

    reg.delete(provider_id);
    persist_providers_strict(providers_path, &reg).map_err(ProviderDeleteError::Storage)?;
    plane.update_providers(reg);
    let _ = key_store.delete_key(provider_id);
    Ok(())
}

/// 执行真实 HTTP/HTTPS（严格 TLS 校验）连通性与模型目录探测。
pub async fn probe_provider(
    provider_id: &str,
    plane: &PolicyPlane,
    key_store: &KeychainKeyStore,
    providers_path: &Path,
) -> Result<ProviderTestResult, String> {
    let mut reg = plane
        .providers()
        .map(|p| (*p).clone())
        .unwrap_or_else(ProviderRegistry::empty);
    let Some(meta) = reg.get(provider_id).cloned() else {
        return Err(format!("provider '{provider_id}' not found"));
    };

    let reader = key_store.scoped_reader(provider_id);
    let secret = reader.read_key(provider_id)?;
    let secret_str = secret
        .as_ref()
        .map(|s| s.expose_secret().to_string())
        .unwrap_or_default();

    let (probe_url, extra_headers) = build_models_probe_request(&meta, &secret_str);
    let started = Instant::now();
    let probe_res =
        http_request_bytes(Method::GET, &probe_url, &extra_headers, None, PROBE_TIMEOUT).await;
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let now_secs = now_unix_secs_f64();
    let now_ms = now_secs * 1000.0;
    let checked_at = format_unix_rfc3339(now_secs as u64);

    let (ok, new_health, err_msg, discovered) = match probe_res {
        Ok((status, body_bytes)) => {
            if (200..300).contains(&status) {
                let models = extract_model_ids(&body_bytes);
                (true, ProviderHealth::Ok, None, models)
            } else if status == 401 || status == 403 {
                (
                    false,
                    ProviderHealth::Degraded,
                    Some(format!("authentication failed (HTTP {status})")),
                    None,
                )
            } else {
                (
                    false,
                    ProviderHealth::Degraded,
                    Some(format!("provider responded HTTP {status}")),
                    None,
                )
            }
        }
        Err(raw_err) => {
            let clean = scrub_secrets(&raw_err, &[secret_str.as_str()]);
            (false, ProviderHealth::Down, Some(clean), None)
        }
    };

    reg.patch_in_place(provider_id, |m| {
        m.health = new_health;
        m.last_check_at = Some(now_ms);
        if ok {
            m.p50 = Some((latency_ms * 10.0).round() / 10.0);
        }
        m.last_error.clone_from(&err_msg);
        if let Some(ref mods) = discovered {
            let mut merged = m.discovered_models.clone().unwrap_or_default();
            for item in mods {
                let clean = item.trim();
                if !clean.is_empty() && !merged.iter().any(|x| x == clean) {
                    merged.push(clean.to_string());
                }
            }
            if !merged.is_empty() {
                m.discovered_models = Some(merged);
            }
        }
        m.updated_at = Some(now_ms);
    });
    persist_providers_strict(providers_path, &reg)?;
    plane.update_providers(reg);

    Ok(ProviderTestResult {
        ok,
        latency_ms: ok.then_some((latency_ms * 10.0).round() / 10.0),
        error: err_msg,
        checked_at,
        discovered_models: discovered,
        status_code: None,
        tested_model: None,
        reply_preview: None,
        input_tokens: None,
        output_tokens: None,
    })
}

/// 可选覆盖参数：供 `POST /api/providers/{id}/test` 执行真实消耗额度的 ping/pong 推理连通性测试。
#[derive(Debug, Clone, Default)]
pub struct ProviderPingOptions {
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<ProviderProtocol>,
}

const PING_TIMEOUT: Duration = Duration::from_secs(25);

/// 使用本机密钥库中存储的 API Key 发送真实极简 `ping`/`pong` 推理请求，测量端到端延迟与回复。
pub async fn ping_provider(
    provider_id: &str,
    opts: ProviderPingOptions,
    plane: &PolicyPlane,
    key_store: &KeychainKeyStore,
    providers_path: &Path,
) -> Result<ProviderTestResult, String> {
    let mut reg = plane
        .providers()
        .map(|p| (*p).clone())
        .unwrap_or_else(ProviderRegistry::empty);
    let Some(meta) = reg.get(provider_id).cloned() else {
        return Err(format!("provider '{provider_id}' not found"));
    };

    let reader = key_store.scoped_reader(provider_id);
    let secret = reader.read_key(provider_id)?;
    let secret_str = secret
        .as_ref()
        .map(|s| s.expose_secret().to_string())
        .unwrap_or_default();

    let mut effective_meta = meta.clone();
    if let Some(ref u) = opts.base_url
        && !u.trim().is_empty()
    {
        effective_meta.base_url = u.trim().to_string();
    }
    if let Some(proto) = opts.protocol {
        effective_meta.protocol = proto;
    }

    let mut chosen_model = opts
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            effective_meta
                .discovered_models
                .as_ref()
                .and_then(|v| v.iter().find(|m| !m.trim().is_empty()).cloned())
        });

    if chosen_model.is_none() {
        let (models_url, models_headers) = build_models_probe_request(&effective_meta, &secret_str);
        if let Ok((st, bytes)) = http_request_bytes(
            Method::GET,
            &models_url,
            &models_headers,
            None,
            Duration::from_secs(5),
        )
        .await
            && (200..300).contains(&st)
            && let Some(first) = extract_model_ids(&bytes).and_then(|v| v.into_iter().next())
        {
            chosen_model = Some(first);
        }
    }

    let model = match chosen_model {
        Some(m) => m,
        None => {
            let now_secs = now_unix_secs_f64();
            return Ok(ProviderTestResult {
                ok: false,
                latency_ms: None,
                error: Some("please specify a test model ID for ping/pong test".into()),
                checked_at: format_unix_rfc3339(now_secs as u64),
                discovered_models: None,
                status_code: None,
                tested_model: None,
                reply_preview: None,
                input_tokens: None,
                output_tokens: None,
            });
        }
    };

    let (ping_url, headers, body_bytes) =
        build_ping_inference_request(&effective_meta, &secret_str, &model);
    let started = Instant::now();
    let ping_res = http_request_bytes(
        Method::POST,
        &ping_url,
        &headers,
        Some(body_bytes),
        PING_TIMEOUT,
    )
    .await;
    let latency_ms = (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
    let now_secs = now_unix_secs_f64();
    let now_ms = now_secs * 1000.0;
    let checked_at = format_unix_rfc3339(now_secs as u64);

    let (ok, new_health, status_code, reply_preview, actual_model, in_tok, out_tok, err_msg) =
        match ping_res {
            Ok((status, bytes)) => {
                if (200..300).contains(&status) {
                    let (reply, resp_model, inp, outp) =
                        parse_ping_inference_reply(effective_meta.protocol, &bytes);
                    (
                        true,
                        ProviderHealth::Ok,
                        Some(status),
                        reply,
                        resp_model.unwrap_or_else(|| model.clone()),
                        inp,
                        outp,
                        None,
                    )
                } else {
                    let snippet = extract_upstream_error_snippet(&bytes, &[secret_str.as_str()]);
                    let msg = if snippet.is_empty() {
                        format!("provider responded HTTP {status}")
                    } else {
                        format!("HTTP {status}: {snippet}")
                    };
                    (
                        false,
                        ProviderHealth::Degraded,
                        Some(status),
                        None,
                        model.clone(),
                        None,
                        None,
                        Some(msg),
                    )
                }
            }
            Err(raw_err) => {
                let clean = scrub_secrets(&raw_err, &[secret_str.as_str()]);
                (
                    false,
                    ProviderHealth::Down,
                    None,
                    None,
                    model.clone(),
                    None,
                    None,
                    Some(clean),
                )
            }
        };

    reg.patch_in_place(provider_id, |m| {
        m.health = new_health;
        m.last_check_at = Some(now_ms);
        if ok {
            m.p50 = Some(latency_ms);
        }
        m.last_error.clone_from(&err_msg);
        m.updated_at = Some(now_ms);
    });
    persist_providers_strict(providers_path, &reg)?;
    plane.update_providers(reg);

    Ok(ProviderTestResult {
        ok,
        latency_ms: Some(latency_ms),
        error: err_msg,
        checked_at,
        discovered_models: None,
        status_code,
        tested_model: Some(actual_model),
        reply_preview,
        input_tokens: in_tok,
        output_tokens: out_tok,
    })
}

fn build_ping_inference_request(
    meta: &ProviderMeta,
    secret: &str,
    model: &str,
) -> (String, Vec<(String, String)>, Vec<u8>) {
    let base = meta.base_url.trim_end_matches('/');
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    match meta.protocol {
        ProviderProtocol::Anthropic => {
            let url = if base.ends_with("/messages") {
                base.to_string()
            } else if has_versioned_api_path_tail(base) {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            if !secret.is_empty() {
                headers.push(("x-api-key".to_string(), secret.to_string()));
            }
            headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            let payload = serde_json::json!({
                "model": model,
                "max_tokens": 16,
                "system": "Reply with exactly: pong",
                "messages": [{ "role": "user", "content": "ping" }]
            });
            (url, headers, serde_json::to_vec(&payload).unwrap_or_default())
        }
        ProviderProtocol::Gemini if !base.ends_with("/openai") => {
            let url = if base.ends_with(":generateContent") {
                base.to_string()
            } else if base.ends_with("/models") {
                format!("{base}/{model}:generateContent")
            } else if has_versioned_api_path_tail(base) {
                format!("{base}/models/{model}:generateContent")
            } else {
                format!("{base}/v1beta/models/{model}:generateContent")
            };
            if !secret.is_empty() {
                headers.push(("x-goog-api-key".to_string(), secret.to_string()));
            }
            let payload = serde_json::json!({
                "contents": [{ "role": "user", "parts": [{ "text": "Reply with exactly: pong" }] }],
                "generationConfig": { "maxOutputTokens": 16, "temperature": 0 }
            });
            (url, headers, serde_json::to_vec(&payload).unwrap_or_default())
        }
        _ => {
            let url = if base.ends_with("/chat/completions") {
                base.to_string()
            } else if has_versioned_api_path_tail(base) || base.ends_with("/openai") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            if !secret.is_empty() {
                headers.push(("authorization".to_string(), format!("Bearer {secret}")));
            }
            let payload = serde_json::json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": "Reply with exactly: pong" },
                    { "role": "user", "content": "ping" }
                ],
                "max_tokens": 16,
                "temperature": 0,
                "stream": false
            });
            (url, headers, serde_json::to_vec(&payload).unwrap_or_default())
        }
    }
}

fn parse_ping_inference_reply(
    protocol: ProviderProtocol,
    bytes: &[u8],
) -> (Option<String>, Option<String>, Option<u64>, Option<u64>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return (None, None, None, None);
    };
    let resp_model = val
        .get("model")
        .or_else(|| val.get("modelVersion"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let reply = match protocol {
        ProviderProtocol::Anthropic => val
            .get("content")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
        ProviderProtocol::Gemini => val
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|cand| cand.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .or_else(|| {
                val.get("choices")
                    .and_then(|c| c.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("content").and_then(|v| v.as_str()))
                    .map(str::to_string)
            }),
        _ => val
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| {
                m.get("content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| m.get("reasoning_content").and_then(|v| v.as_str()))
            })
            .map(str::to_string),
    }
    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
    .filter(|s| !s.is_empty())
    .map(|s| {
        if s.chars().count() > 48 {
            format!("{}…", s.chars().take(48).collect::<String>())
        } else {
            s
        }
    });
    let (in_tok, out_tok) = if let Some(u) = val.get("usage") {
        (
            u.get("input_tokens")
                .or_else(|| u.get("prompt_tokens"))
                .and_then(serde_json::Value::as_u64),
            u.get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
                .and_then(serde_json::Value::as_u64),
        )
    } else if let Some(u) = val.get("usageMetadata") {
        (
            u.get("promptTokenCount").and_then(serde_json::Value::as_u64),
            u.get("candidatesTokenCount")
                .and_then(serde_json::Value::as_u64),
        )
    } else {
        (None, None)
    };
    (reply, resp_model, in_tok, out_tok)
}

fn extract_upstream_error_snippet(bytes: &[u8], secrets: &[&str]) -> String {
    let raw = if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
        val.get("error")
            .and_then(|e| {
                e.get("message")
                    .and_then(|m| m.as_str())
                    .or_else(|| e.as_str())
            })
            .or_else(|| val.get("message").and_then(|m| m.as_str()))
            .or_else(|| val.get("msg").and_then(|m| m.as_str()))
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let clean = scrub_secrets(&raw, secrets)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.chars().count() > 160 {
        format!("{}…", clean.chars().take(160).collect::<String>())
    } else {
        clean
    }
}

fn has_versioned_api_path_tail(base: &str) -> bool {
    let seg = base.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut chars = seg.chars();
    matches!(chars.next(), Some('v' | 'V')) && chars.next().is_some_and(|c| c.is_ascii_digit())
}

fn build_models_probe_request(
    meta: &ProviderMeta,
    secret: &str,
) -> (String, Vec<(String, String)>) {
    let base = meta.base_url.trim_end_matches('/');
    let url = match meta.protocol {
        ProviderProtocol::Gemini => {
            if base.ends_with("/models") {
                base.to_string()
            } else if has_versioned_api_path_tail(base) {
                format!("{base}/models")
            } else {
                format!("{base}/v1beta/models")
            }
        }
        _ => {
            if base.ends_with("/models") {
                base.to_string()
            } else if has_versioned_api_path_tail(base) {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            }
        }
    };
    let mut headers = Vec::new();
    if !secret.is_empty() {
        match meta.protocol {
            ProviderProtocol::Anthropic => {
                headers.push(("x-api-key".to_string(), secret.to_string()));
                headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            }
            ProviderProtocol::Gemini => {
                headers.push(("x-goog-api-key".to_string(), secret.to_string()));
            }
            _ => {
                headers.push(("authorization".to_string(), format!("Bearer {secret}")));
            }
        }
    }
    (url, headers)
}

fn extract_model_ids(bytes: &[u8]) -> Option<Vec<String>> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let mut out = Vec::new();
    if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str())
                && !id.trim().is_empty()
                && !out.iter().any(|x| x == id)
            {
                out.push(id.to_string());
            }
        }
    } else if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            let raw = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str());
            if let Some(id) = raw {
                let clean = id.strip_prefix("models/").unwrap_or(id);
                if !clean.trim().is_empty() && !out.iter().any(|x| x == clean) {
                    out.push(clean.to_string());
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// 解析 HTTP/HTTPS URL -> `(host, port, path_and_query)` + `is_tls`。
///
/// # Errors
/// 非 `http://`/`https://`、缺失 host 或非法端口。
pub fn parse_http_url_full(raw: &str) -> Result<(String, u16, String, bool), String> {
    let trimmed = raw.trim();
    let (is_tls, rest, default_port) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r, 443u16)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r, 80u16)
    } else {
        return Err("URL must begin with http:// or https://".into());
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = if authority.starts_with('[') {
        if let Some(end) = authority.find(']') {
            let h = &authority[1..end];
            let port_part = authority[end + 1..].strip_prefix(':');
            let p = port_part
                .map(|s| s.parse::<u16>().map_err(|_| "invalid port".to_string()))
                .transpose()?
                .unwrap_or(default_port);
            (h.to_string(), p)
        } else {
            return Err("malformed IPv6 host".into());
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{p_str}'"))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), default_port)
    };
    if host.trim().is_empty() {
        return Err("missing host in URL".into());
    }
    let path_str = if path.is_empty() { "/" } else { path }.to_string();
    Ok((host, port, path_str, is_tls))
}

fn parse_http_url(raw: &str) -> Result<(String, u16, String), String> {
    let (h, p, pq, _) = parse_http_url_full(raw)?;
    Ok((h, p, pq))
}

/// 统一 HTTP/1.1 + 严格系统 CA TLS 客户端（供 Provider 探测与 OAuth 令牌请求共用）。
///
/// # Errors
/// URL 非法、连接超时/失败、TLS 证书校验失败或响应超限。
pub async fn http_request_bytes(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    request_timeout: Duration,
) -> Result<(u16, Bytes), String> {
    let (status, _resp_headers, bytes) =
        http_request_with_headers(method, url, headers, body, request_timeout).await?;
    Ok((status, bytes))
}

/// 统一 HTTP/1.1 + 严格系统 CA TLS 客户端（附带小写化的响应头，供速率限制/重试解析）。
///
/// # Errors
/// URL 非法、连接超时/失败、TLS 证书校验失败或响应超限。
pub async fn http_request_with_headers(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    request_timeout: Duration,
) -> Result<(u16, BTreeMap<String, String>, Bytes), String> {
    let (host, port, path_and_query, is_tls) = parse_http_url_full(url)?;
    let host_header = if (is_tls && port == 443) || (!is_tls && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(http::header::HOST, host_header);
    let has_accept = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept"));
    if !has_accept {
        builder = builder.header(http::header::ACCEPT, "application/json");
    }
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|err| format!("invalid header name: {err}"))?;
        let val = HeaderValue::from_str(v).map_err(|err| format!("invalid header value: {err}"))?;
        builder = builder.header(name, val);
    }
    let payload = body.map(Bytes::from).unwrap_or_default();
    let req = builder
        .body(Full::new(payload))
        .map_err(|err| format!("build HTTP request failed: {err}"))?;

    let tcp = tokio::time::timeout(request_timeout, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| format!("connect timeout after {}ms", request_timeout.as_millis()))?
        .map_err(|err| format!("connect failed: {err}"))?;

    if is_tls {
        // 严格启用系统 CA + Hostname 校验，绝不关闭或绕过 TLS 验证。
        let upstream_tls =
            UpstreamTls::new(&[]).map_err(|err| format!("init upstream TLS failed: {err}"))?;
        let tls_stream = upstream_tls
            .connect(&host, port, tcp, request_timeout)
            .await
            .map_err(|err| format!("TLS handshake failed: {err}"))?;
        send_h1_over_io(TokioIo::new(tls_stream), req, request_timeout).await
    } else {
        send_h1_over_io(TokioIo::new(tcp), req, request_timeout).await
    }
}

async fn send_h1_over_io<IO>(
    io: IO,
    req: Request<Full<Bytes>>,
    request_timeout: Duration,
) -> Result<(u16, BTreeMap<String, String>, Bytes), String>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|err| format!("HTTP handshake failed: {err}"))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let resp = tokio::time::timeout(request_timeout, sender.send_request(req))
        .await
        .map_err(|_| {
            format!(
                "HTTP request timed out after {}ms",
                request_timeout.as_millis()
            )
        })?
        .map_err(|err| format!("HTTP send failed: {err}"))?;
    let status = resp.status().as_u16();
    let mut resp_headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        if let Ok(val) = v.to_str() {
            resp_headers.insert(k.as_str().to_ascii_lowercase(), val.to_string());
        }
    }
    let limited = Limited::new(resp.into_body(), MAX_HTTP_RESPONSE_BYTES);
    let collected = tokio::time::timeout(request_timeout, limited.collect())
        .await
        .map_err(|_| {
            format!(
                "HTTP response body timed out after {}ms",
                request_timeout.as_millis()
            )
        })?
        .map_err(|err| format!("read HTTP response failed: {err}"))?;
    Ok((status, resp_headers, collected.to_bytes()))
}

fn persist_providers_strict(path: &Path, reg: &ProviderRegistry) -> Result<(), String> {
    write_json_private(path, &reg.to_document())
}

fn write_json_private<T: Serialize>(path: &Path, val: &T) -> Result<(), String> {
    let raw =
        serde_json::to_vec_pretty(val).map_err(|err| format!("serialize JSON failed: {err}"))?;
    write_private_atomic(path, &raw)
        .map_err(|err| format!("write {} failed: {err}", path.display()))
}

fn now_unix_secs_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::keychain::FakeKeychain;
    use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore, RoutingRule};

    #[test]
    fn scoped_credential_reader_forbids_cross_provider_reads() {
        let kc = Arc::new(FakeKeychain::new());
        let ks = KeychainKeyStore::load_or_init(kc.clone(), None);
        ks.set_key("openai", "sk-openai-secret-9999", 100.0)
            .unwrap();
        ks.set_key("anthropic", "sk-ant-secret-8888", 100.0)
            .unwrap();

        let scoped_openai = ks.scoped_reader("openai");
        assert_eq!(
            scoped_openai
                .read_key("openai")
                .unwrap()
                .unwrap()
                .expose_secret(),
            "sk-openai-secret-9999"
        );
        let denied = scoped_openai.read_key("anthropic").unwrap_err();
        assert!(denied.contains("cross_provider_credential_denied"));
    }

    #[test]
    fn scrub_secrets_redacts_keys_and_tokens() {
        let leaked = scrub_secrets(
            "HTTP 401 with Bearer sk-ant-live-abcdef123456 and my-secret-token",
            &["my-secret-token"],
        );
        assert!(!leaked.contains("sk-ant-live-abcdef123456"));
        assert!(!leaked.contains("my-secret-token"));
        assert!(leaked.contains("[REDACTED]"));
    }

    #[test]
    fn model_limits_persist_patch_validate_and_clear_independently() {
        let dir = std::env::temp_dir().join(format!("qioqio-limits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("providers.json");
        let plane = PolicyPlane::new(BypassConfig::empty(), OrderedRuleStore::new(), EndpointRegistry::builtin())
            .with_providers(ProviderRegistry::empty());
        let meta = ProviderMeta {
            id: "example".into(), base_url: "http://localhost:1234/v1".into(),
            model_limits: serde_json::from_str(r#"{"a":{"contextWindow":65536,"maxOutputTokens":2048}}"#).unwrap(),
            ..ProviderMeta::default()
        };
        let created = create_provider(meta, &plane, &path, 0.).unwrap();
        assert_eq!(created.discovered_models.unwrap(), ["a"]);
        let patch = |raw: &str| patch_provider("example", serde_json::from_str(raw).unwrap(), &plane, &path, 1.);
        patch(r#"{"modelLimits":{"b":{"maxOutputTokens":512}}}"#).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let doc: qioqio_policy::providers::ProvidersDocument = serde_json::from_slice(&saved).unwrap();
        assert_eq!(doc.providers[0].model_limits["a"].context_window, Some(65536));
        assert_eq!(doc.providers[0].model_limits["b"].max_output_tokens, Some(512));
        for bad in [r#"{"modelLimits":{"a":{"contextWindow":0}}}"#,
                    r#"{"modelLimits":{"a":{"contextWindow":10,"maxOutputTokens":11}}}"#,
                    r#"{"modelLimits":{"":{"maxOutputTokens":123}}}"#] {
            assert!(patch(bad).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), saved);
        }
        let after = patch(r#"{"modelLimits":{"a":{}}}"#).unwrap().unwrap();
        assert!(!after.model_limits.contains_key("a"));
        assert_eq!(after.model_limits["b"].max_output_tokens, Some(512));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_provider_guards_and_cleans_dangling_routes() {
        let dir = std::env::temp_dir().join(format!("qioqio-prov-del-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let kc = Arc::new(FakeKeychain::new());
        let ks = KeychainKeyStore::load_or_init(kc.clone(), Some(dir.join("key-meta.json")));
        let providers_path = dir.join("providers.json");
        let rules_path = dir.join("rules.json");

        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                RoutingRule::from_value(&serde_json::json!({
                    "id": "r-route",
                    "name": "Route to OpenAI",
                    "origin": "custom",
                    "order": 10,
                    "match": {},
                    "action": { "kind": "route", "model": "gpt-4o", "provider": "openai", "fallbackProvider": "mock" }
                }))
                .unwrap(),
                1.0,
            )
            .unwrap();
        let plane = PolicyPlane::new(BypassConfig::empty(), rules, EndpointRegistry::builtin())
            .with_providers(ProviderRegistry::with_defaults());
        create_provider(
            ProviderMeta {
                id: "openai".into(),
                name: "OpenAI".into(),
                base_url: "https://api.openai.com/v1".into(),
                protocol: ProviderProtocol::OpenaiResponses,
                ..ProviderMeta::default()
            },
            &plane,
            &providers_path,
            1000.0,
        )
        .unwrap();
        ks.set_key("openai", "sk-test-secret", 1.0).unwrap();

        // 非强制删除被规则引用的 Provider 必须拒绝并返回关联规则 ID
        let err = delete_provider("openai", false, &plane, &ks, &providers_path, &rules_path)
            .unwrap_err();
        assert!(
            matches!(err, ProviderDeleteError::InUse(ref ids) if ids == &vec!["r-route".to_string()])
        );

        // force=true 自动把规则主 Provider 切换到可用 fallback（mock），清空悬空引用并清除钥匙串密钥
        delete_provider("openai", true, &plane, &ks, &providers_path, &rules_path).unwrap();
        assert!(plane.providers().unwrap().get("openai").is_none());
        assert!(!ks.has_key("openai"));
        let updated_rule = plane.rules().rule("r-route").unwrap().clone();
        assert_eq!(
            updated_rule.action,
            RuleAction::Route {
                model: "gpt-4o".into(),
                provider: "mock".into(),
                fallback_provider: None,
            }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_models_probe_request_handles_v3_and_v4_versioned_paths() {
        let bigmodel = ProviderMeta {
            id: "bigmodel-glm".into(),
            name: "BigModel".into(),
            base_url: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            ..ProviderMeta::default()
        };
        let (url_v4, _) = build_models_probe_request(&bigmodel, "sk-test");
        assert_eq!(url_v4, "https://open.bigmodel.cn/api/coding/paas/v4/models");

        let ark = ProviderMeta {
            id: "volcengine".into(),
            name: "Volcengine".into(),
            base_url: "https://ark.cn-beijing.volces.com/api/v3/".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            ..ProviderMeta::default()
        };
        let (url_v3, _) = build_models_probe_request(&ark, "sk-test");
        assert_eq!(url_v3, "https://ark.cn-beijing.volces.com/api/v3/models");

        let bare = ProviderMeta {
            id: "custom".into(),
            name: "Custom".into(),
            base_url: "https://api.example.com".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            ..ProviderMeta::default()
        };
        let (url_bare, _) = build_models_probe_request(&bare, "sk-test");
        assert_eq!(url_bare, "https://api.example.com/v1/models");
    }

    #[test]
    fn build_and_parse_ping_inference_covers_bigmodel_anthropic_and_gemini() {
        let bigmodel = ProviderMeta {
            id: "bigmodel-glm".into(),
            name: "BigModel".into(),
            base_url: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            ..ProviderMeta::default()
        };
        let (glm_url, glm_headers, glm_body) =
            build_ping_inference_request(&bigmodel, "sk-glm-secret", "glm-4.7");
        assert_eq!(
            glm_url,
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"
        );
        assert!(glm_headers.contains(&(
            "authorization".to_string(),
            "Bearer sk-glm-secret".to_string()
        )));
        let glm_val: serde_json::Value = serde_json::from_slice(&glm_body).unwrap();
        assert_eq!(glm_val["model"], "glm-4.7");
        let (reply, model, inp, outp) = parse_ping_inference_reply(
            ProviderProtocol::OpenaiCompat,
            br#"{"model":"glm-4.7","choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":12,"completion_tokens":2}}"#,
        );
        assert_eq!(reply.as_deref(), Some("pong"));
        assert_eq!(model.as_deref(), Some("glm-4.7"));
        assert_eq!((inp, outp), (Some(12), Some(2)));

        let anthropic = ProviderMeta {
            id: "anthropic".into(),
            name: "Anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            protocol: ProviderProtocol::Anthropic,
            ..ProviderMeta::default()
        };
        let (ant_url, ant_headers, _) =
            build_ping_inference_request(&anthropic, "sk-ant-secret", "claude-haiku-4-5");
        assert_eq!(ant_url, "https://api.anthropic.com/v1/messages");
        assert!(ant_headers.contains(&("x-api-key".to_string(), "sk-ant-secret".to_string())));

        let gemini = ProviderMeta {
            id: "gemini".into(),
            name: "Gemini".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            protocol: ProviderProtocol::Gemini,
            ..ProviderMeta::default()
        };
        let (gem_url, gem_headers, _) =
            build_ping_inference_request(&gemini, "AIza-test", "gemini-2.5-flash");
        assert_eq!(
            gem_url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
        assert!(gem_headers.contains(&("x-goog-api-key".to_string(), "AIza-test".to_string())));
    }

    #[test]
    fn patch_provider_syncs_derived_host_when_base_url_changes() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-provider-host-sync-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let providers_path = dir.join("providers.json");
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        )
        .with_providers(ProviderRegistry::empty());

        let created = create_provider(
            ProviderMeta {
                id: "custom-tunnel".into(),
                name: "Custom Tunnel".into(),
                base_url: "https://old-tunnel.trycloudflare.com/v1".into(),
                protocol: ProviderProtocol::OpenaiCompat,
                ..ProviderMeta::default()
            },
            &plane,
            &providers_path,
            1000.0,
        )
        .unwrap();
        assert_eq!(created.hosts, vec!["old-tunnel.trycloudflare.com"]);

        // Updating base_url without explicit hosts replaces the old derived host.
        let updated = patch_provider(
            "custom-tunnel",
            ProviderPatchInput {
                base_url: Some("https://new-tunnel.trycloudflare.com/v1".into()),
                ..ProviderPatchInput::default()
            },
            &plane,
            &providers_path,
            2000.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(updated.base_url, "https://new-tunnel.trycloudflare.com/v1");
        assert_eq!(updated.hosts, vec!["new-tunnel.trycloudflare.com"]);

        // Extra manual hosts are preserved while replacing only the previous base_url host.
        let _ = patch_provider(
            "custom-tunnel",
            ProviderPatchInput {
                hosts: Some(vec![
                    "new-tunnel.trycloudflare.com".into(),
                    "alias.internal.example".into(),
                ]),
                ..ProviderPatchInput::default()
            },
            &plane,
            &providers_path,
            2500.0,
        )
        .unwrap();
        let updated2 = patch_provider(
            "custom-tunnel",
            ProviderPatchInput {
                base_url: Some("https://third-tunnel.trycloudflare.com/v1".into()),
                ..ProviderPatchInput::default()
            },
            &plane,
            &providers_path,
            3000.0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            updated2.hosts,
            vec!["alias.internal.example", "third-tunnel.trycloudflare.com"]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
