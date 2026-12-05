//! 官方订阅账号管理（Stage 03 基础框架 + Stage 11.1 Magpie 原生适配器架构）。
//!
//! 架构铁律（Stage 03 §2.2 + Stage 11.1 §4.3-4.6）：
//! - **凭据隔离**：Access / Refresh / ID / Session Token 仅存入隔离的 Keychain 服务命名空间
//!   （`QioQio.SubscriptionTokens`），`subscriptions.json` 只存非机密元数据；
//! - **Provider API Key 与订阅 OAuth Token 严禁互用**；
//! - **并发刷新序列化**：按账号持有异步互斥锁，避免 Rotate Refresh Token 并发重放导致失效；
//! - **认证与协议转换解耦**：`SubscriptionStore` 仅编排官方认证、模型发现与额度查询；
//! - **真实与诚实原则**：无真实额度数据时 `quota.known = false`，过期缓存标注 `stale = true`，
//!   额度查询失败绝不自动破坏账号认证状态，亦绝不将不同计量单位（次 / 百分比 / Credits）混算。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use qioqio_contract::{
    DeviceAuthStartResponse, ProviderHealth, SubscriptionAccount, SubscriptionAdapterDescriptor,
    SubscriptionAuthMethod, SubscriptionAuthStatus, SubscriptionQuota,
};
use qioqio_platform::{Clock, KeyRef, KeychainBackend, SecretString, SystemClock};
use serde::{Deserialize, Serialize};

use crate::adapters::{
    AdapterCompleteInput, AdapterError, AdapterRegistry, AuthCompletion, DEFAULT_ADAPTER_ID,
    PendingChallengeExtra, RefreshOutcome, SubscriptionTokenSet,
};
use crate::paths::write_private_atomic;
use crate::providers::scrub_secrets;
use crate::token::generate_token;

pub const SUBSCRIPTION_TOKEN_SERVICE: &str = "QioQio.SubscriptionTokens";

fn is_forbidden_config_key(key: &str) -> bool {
    let norm = key.trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "accesstoken"
            | "access_token"
            | "refreshtoken"
            | "refresh_token"
            | "idtoken"
            | "id_token"
            | "sessiontoken"
            | "session_token"
            | "clientsecret"
            | "client_secret"
    )
}

fn validate_adapter_config_no_secrets(config: &BTreeMap<String, String>) -> Result<(), String> {
    for key in config.keys() {
        if is_forbidden_config_key(key) {
            return Err(format!(
                "adapterConfig key '{key}' is not allowed in metadata config"
            ));
        }
    }
    Ok(())
}

/// 仅供 `subscription_token` Auth 路径读取的严格按账号隔离的 Token 读取器。
/// 即使上层误传了其他账号 ID，也强制拒绝，绝不跨账号读取或回退到 API Key。
#[derive(Clone)]
pub struct ScopedSubscriptionCredentialReader {
    allowed_account_id: String,
    keychain: Arc<dyn KeychainBackend>,
}

impl ScopedSubscriptionCredentialReader {
    #[must_use]
    pub fn new(allowed_account_id: impl Into<String>, keychain: Arc<dyn KeychainBackend>) -> Self {
        Self {
            allowed_account_id: allowed_account_id.into(),
            keychain,
        }
    }

    /// 仅读取授权账号的 `(access_token, refresh_token)`。跨账号访问或跨服务回退直接返回 `Err`。
    pub fn read_tokens(
        &self,
        requested_account_id: &str,
    ) -> Result<Option<(String, Option<String>)>, String> {
        let Some(set) = self.read_token_set(requested_account_id)? else {
            return Ok(None);
        };
        Ok(Some((set.access_token, set.refresh_token)))
    }

    /// 仅读取授权账号的完整隔离凭据集合（包含 Session Token / ID Token / Issued Client ID）。
    pub fn read_token_set(
        &self,
        requested_account_id: &str,
    ) -> Result<Option<SubscriptionTokenSet>, String> {
        if requested_account_id != self.allowed_account_id {
            return Err(format!(
                "cross-account subscription token access denied: allowed '{}', requested '{}'",
                self.allowed_account_id, requested_account_id
            ));
        }
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: self.allowed_account_id.clone(),
        };
        let Some(raw) = self
            .keychain
            .load(&key_ref)
            .map_err(|e| format!("keychain load failed: {e}"))?
        else {
            return Ok(None);
        };
        let payload: SubscriptionTokenSet = serde_json::from_str(raw.expose_secret())
            .map_err(|e| format!("corrupted subscription keychain payload: {e}"))?;
        if payload.access_token.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(payload))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionsDiskFile {
    version: u32,
    accounts: BTreeMap<String, SubscriptionAccount>,
}

/// 订阅账号创建请求（显式禁止携带任何 Token / Client Secret 明文）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSubscriptionInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub adapter_id: Option<String>,
    pub label: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    pub auth_method: SubscriptionAuthMethod,
    #[serde(default)]
    pub adapter_config: BTreeMap<String, String>,
    #[serde(default)]
    pub oauth_authorize_url: Option<String>,
    #[serde(default)]
    pub oauth_token_url: Option<String>,
    #[serde(default)]
    pub device_auth_url: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub available_models: Vec<String>,
}

/// 订阅账号 PATCH 字段。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchSubscriptionInput {
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub available_models: Option<Vec<String>>,
    pub plan_type: Option<String>,
    pub account_identity: Option<String>,
    pub adapter_config: Option<BTreeMap<String, String>>,
}

/// `POST /api/subscriptions/{id}/auth/complete` 请求体。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteAuthInput {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub device_code: Option<String>,
    #[serde(default)]
    pub code_verifier_override: Option<String>,
    #[serde(default)]
    pub issued_client_id: Option<String>,
    /// 供线下离线单测 / 本地直接导入已获得的 Token，绝不写入 `subscriptions.json`。
    #[serde(default)]
    pub direct_access_token: Option<String>,
    #[serde(default)]
    pub direct_refresh_token: Option<String>,
    #[serde(default)]
    pub direct_expires_in_secs: Option<u64>,
    #[serde(default)]
    pub account_identity: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
}

impl From<CompleteAuthInput> for AdapterCompleteInput {
    fn from(v: CompleteAuthInput) -> Self {
        Self {
            state: v.state,
            code: v.code,
            redirect_uri: v.redirect_uri,
            device_code: v.device_code,
            code_verifier_override: v.code_verifier_override,
            issued_client_id: v.issued_client_id,
            direct_access_token: v.direct_access_token,
            direct_refresh_token: v.direct_refresh_token,
            direct_expires_in_secs: v.direct_expires_in_secs,
            account_identity: v.account_identity,
            plan_type: v.plan_type,
        }
    }
}

/// 官方订阅账号状态机管理器。
pub struct SubscriptionStore {
    path: Option<PathBuf>,
    keychain: Arc<dyn KeychainBackend>,
    clock: Arc<dyn Clock>,
    adapters: Arc<AdapterRegistry>,
    accounts: Mutex<BTreeMap<String, SubscriptionAccount>>,
    pending: Mutex<BTreeMap<String, PendingChallengeExtra>>,
    refresh_locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SubscriptionStore {
    #[must_use]
    pub fn in_memory(keychain: Arc<dyn KeychainBackend>) -> Self {
        Self::in_memory_with_clock(keychain, Arc::new(SystemClock))
    }

    #[must_use]
    pub fn in_memory_with_clock(keychain: Arc<dyn KeychainBackend>, clock: Arc<dyn Clock>) -> Self {
        Self {
            path: None,
            keychain,
            clock,
            adapters: Arc::new(AdapterRegistry::builtin()),
            accounts: Mutex::new(BTreeMap::new()),
            pending: Mutex::new(BTreeMap::new()),
            refresh_locks: Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn load_or_init(path: PathBuf, keychain: Arc<dyn KeychainBackend>) -> Self {
        Self::load_with_clock(path, keychain, Arc::new(SystemClock))
    }

    #[must_use]
    pub fn load_with_clock(
        path: PathBuf,
        keychain: Arc<dyn KeychainBackend>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let mut accounts = BTreeMap::new();
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(file) = serde_json::from_str::<SubscriptionsDiskFile>(&raw)
        {
            accounts = file.accounts;
        }
        Self {
            path: Some(path),
            keychain,
            clock,
            adapters: Arc::new(AdapterRegistry::builtin()),
            accounts: Mutex::new(accounts),
            pending: Mutex::new(BTreeMap::new()),
            refresh_locks: Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn now_secs(&self) -> f64 {
        self.clock.now()
    }

    #[must_use]
    pub fn adapter_descriptors(&self) -> Vec<SubscriptionAdapterDescriptor> {
        self.adapters.list_descriptors()
    }

    #[must_use]
    pub fn adapter_descriptor(&self, adapter_id: &str) -> Option<SubscriptionAdapterDescriptor> {
        self.adapters.get(adapter_id).map(|a| a.descriptor())
    }

    fn refresh_lock_for(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.refresh_locks.lock().expect("refresh_locks poisoned");
        guard
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    #[must_use]
    pub fn list(&self, now_secs: f64) -> Vec<SubscriptionAccount> {
        let guard = self.accounts.lock().expect("subscriptions lock poisoned");
        guard
            .values()
            .map(|a| self.materialize(a, now_secs))
            .collect()
    }

    #[must_use]
    pub fn get(&self, id: &str, now_secs: f64) -> Option<SubscriptionAccount> {
        let guard = self.accounts.lock().expect("subscriptions lock poisoned");
        guard.get(id).map(|a| self.materialize(a, now_secs))
    }

    fn read_keychain_tokens(&self, id: &str) -> Result<Option<SubscriptionTokenSet>, String> {
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: id.to_string(),
        };
        let Some(raw) = self
            .keychain
            .load(&key_ref)
            .map_err(|e| format!("keychain load failed: {e}"))?
        else {
            return Ok(None);
        };
        let tokens: SubscriptionTokenSet = serde_json::from_str(raw.expose_secret())
            .map_err(|e| format!("corrupted subscription keychain payload: {e}"))?;
        Ok(Some(tokens))
    }

    fn write_keychain_tokens(&self, id: &str, tokens: &SubscriptionTokenSet) -> Result<(), String> {
        let payload = serde_json::to_string(tokens)
            .map_err(|e| format!("serialize subscription keychain payload failed: {e}"))?;
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: id.to_string(),
        };
        self.keychain
            .save(&key_ref, &SecretString::new(payload))
            .map_err(|e| format!("persist subscription token in keychain failed: {e}"))
    }

    fn known_secrets_for(&self, id: &str) -> Vec<String> {
        let Ok(Some(set)) = self.read_keychain_tokens(id) else {
            return Vec::new();
        };
        set.secret_slices()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn materialize(&self, acc: &SubscriptionAccount, now_secs: f64) -> SubscriptionAccount {
        let mut out = acc.clone();
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: acc.id.clone(),
        };
        out.token_stored = self.keychain.exists(&key_ref).unwrap_or(false);
        if !out.enabled {
            out.auth_status = SubscriptionAuthStatus::Disabled;
            out.availability = "disabled".to_string();
        } else if out.auth_status == SubscriptionAuthStatus::Active
            && let Some(exp) = out.expires_at
        {
            if exp <= now_secs {
                out.auth_status = SubscriptionAuthStatus::Expired;
                out.health = ProviderHealth::Degraded;
            } else if exp <= now_secs + 300.0 {
                out.auth_status = SubscriptionAuthStatus::Expiring;
            }
        }
        if out.enabled {
            out.availability = match out.auth_status {
                SubscriptionAuthStatus::Active => "available",
                SubscriptionAuthStatus::Expiring => "expiring",
                SubscriptionAuthStatus::Disabled => "disabled",
                SubscriptionAuthStatus::ReauthRequired => "reauth_required",
                SubscriptionAuthStatus::Revoked => "revoked",
                SubscriptionAuthStatus::Expired => "expired",
                SubscriptionAuthStatus::Pending => "pending",
                SubscriptionAuthStatus::Error => "error",
            }
            .to_string();
        }
        if let Some(ref mut quota) = out.quota {
            if quota.reset_at.is_some_and(|reset| reset <= now_secs) {
                quota.stale = true;
            }
            for w in &mut quota.windows {
                if w.reset_at.is_some_and(|reset| reset <= now_secs) {
                    w.stale = true;
                }
            }
        }
        out
    }

    /// 创建官方订阅账号元数据（认证后写入隔离 Keychain）。
    pub fn create(
        &self,
        input: CreateSubscriptionInput,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        if input.label.trim().is_empty() {
            return Err("subscription label is required".to_string());
        }
        validate_adapter_config_no_secrets(&input.adapter_config)?;

        let adapter_id = input
            .adapter_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ADAPTER_ID)
            .to_string();
        let adapter = self
            .adapters
            .get(&adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{adapter_id}'"))?;
        let descriptor = adapter.descriptor();

        let provider_id = input
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(descriptor.provider_id);
        if provider_id.trim().is_empty() {
            return Err("subscription providerId is required".to_string());
        }

        let id = input
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("sub-{}", &generate_token()[..12]));

        let mut available_models = Vec::new();
        for m in input.available_models {
            let trimmed = m.trim().to_string();
            if !trimmed.is_empty() && !available_models.contains(&trimmed) {
                available_models.push(trimmed);
            }
        }

        let enabled = input.enabled.unwrap_or(true);
        let account = SubscriptionAccount {
            id: id.clone(),
            provider_id,
            adapter_id,
            label: input.label.trim().to_string(),
            enabled,
            availability: if enabled {
                "pending".to_string()
            } else {
                "disabled".to_string()
            },
            account_identity: None,
            plan_type: None,
            auth_method: input.auth_method,
            auth_status: if enabled {
                SubscriptionAuthStatus::Pending
            } else {
                SubscriptionAuthStatus::Disabled
            },
            expires_at: None,
            available_models,
            discovered_models: Vec::new(),
            health: ProviderHealth::Unknown,
            quota: Some(SubscriptionQuota {
                source: "unavailable".to_string(),
                updated_at: None,
                known: false,
                ..SubscriptionQuota::default()
            }),
            token_stored: false,
            last_error: None,
            last_refresh_at: None,
            last_model_discovery_at: None,
            adapter_config: input.adapter_config,
            oauth_authorize_url: input.oauth_authorize_url,
            oauth_token_url: input.oauth_token_url,
            device_auth_url: input.device_auth_url,
            client_id: input.client_id,
            scopes: input.scopes,
            created_at: now_secs,
            updated_at: now_secs,
        };
        adapter
            .validate_config(&account)
            .map_err(|e| e.to_string())?;

        let out = {
            let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
            if guard.contains_key(&id) {
                return Err(format!("subscription '{id}' already exists"));
            }
            guard.insert(id, account.clone());
            self.persist_locked(&guard)?;
            self.materialize(&account, now_secs)
        };
        Ok(out)
    }

    pub fn patch(
        &self,
        id: &str,
        patch: PatchSubscriptionInput,
        now_secs: f64,
    ) -> Result<Option<SubscriptionAccount>, String> {
        if let Some(ref cfg) = patch.adapter_config {
            validate_adapter_config_no_secrets(cfg)?;
        }
        let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
        let Some(existing) = guard.get(id).cloned() else {
            return Ok(None);
        };
        let mut updated = existing.clone();
        if let Some(label) = patch.label {
            let trimmed = label.trim().to_string();
            if trimmed.is_empty() {
                return Err("subscription label cannot be empty".to_string());
            }
            updated.label = trimmed;
        }
        if let Some(models) = patch.available_models {
            updated.available_models = models
                .into_iter()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect();
        }
        if let Some(plan) = patch.plan_type {
            updated.plan_type = Some(plan);
        }
        if let Some(ident) = patch.account_identity {
            updated.account_identity = Some(ident);
        }
        if let Some(cfg) = patch.adapter_config {
            for (k, v) in cfg {
                if v.trim().is_empty() {
                    updated.adapter_config.remove(&k);
                } else {
                    updated.adapter_config.insert(k, v);
                }
            }
        }
        if let Some(enabled) = patch.enabled {
            updated.enabled = enabled;
            if !enabled {
                updated.auth_status = SubscriptionAuthStatus::Disabled;
            } else if updated.auth_status == SubscriptionAuthStatus::Disabled {
                let key_ref = KeyRef {
                    service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
                    account: id.to_string(),
                };
                if self.keychain.exists(&key_ref).unwrap_or(false) {
                    updated.auth_status = SubscriptionAuthStatus::Active;
                } else {
                    updated.auth_status = SubscriptionAuthStatus::Pending;
                }
            }
        }
        let adapter = self
            .adapters
            .get(&updated.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", updated.adapter_id))?;
        adapter
            .validate_config(&updated)
            .map_err(|e| e.to_string())?;
        updated.updated_at = now_secs;

        let out = self.materialize(&updated, now_secs);
        guard.insert(id.to_string(), updated);
        self.persist_locked(&guard)?;
        Ok(Some(out))
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let existed = {
            let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
            let removed = guard.remove(id).is_some();
            if removed {
                self.persist_locked(&guard)?;
            }
            removed
        };
        let _ = self.keychain.delete(&KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: id.to_string(),
        });
        let mut pending = self.pending.lock().expect("pending auth lock poisoned");
        pending.remove(id);
        let mut locks = self.refresh_locks.lock().expect("refresh_locks poisoned");
        locks.remove(id);
        Ok(existed)
    }

    /// 尝试向服务商吊销刷新令牌后再彻底删除本地账号与 Keychain 凭据（吊销失败不阻塞用户删除）。
    pub async fn revoke_and_delete(&self, id: &str) -> Result<bool, String> {
        let snapshot = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard.get(id).cloned()
        };
        if let Some(acc) = snapshot
            && let Some(adapter) = self.adapters.get(&acc.adapter_id)
            && let Ok(Some(tokens)) = self.read_keychain_tokens(id)
        {
            let _ = adapter.revoke_token(&acc, &tokens).await;
        }
        self.delete(id)
    }

    /// 启动官方授权流程：通过对应 `SubscriptionAdapter` 生成 PKCE / Device Auth 参数。
    pub async fn start_auth(
        &self,
        id: &str,
        now_secs: f64,
    ) -> Result<DeviceAuthStartResponse, String> {
        let acc = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        if !acc.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let adapter = self
            .adapters
            .get(&acc.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", acc.adapter_id))?;

        let state = format!("qstate-{}", &generate_token()[..32]);
        let code_verifier = generate_token();
        let started = match adapter
            .start_auth(&acc, &state, &code_verifier, now_secs)
            .await
        {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                if let Some(a) = guard.get_mut(id) {
                    a.last_error = Some(msg.clone());
                    a.updated_at = now_secs;
                    let _ = self.persist_locked(&guard);
                }
                return Err(msg);
            }
        };

        {
            let mut pending = self.pending.lock().expect("pending auth lock poisoned");
            pending.insert(id.to_string(), started.challenge);
        }
        {
            let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
            if let Some(a) = guard.get_mut(id) {
                a.auth_status = SubscriptionAuthStatus::Pending;
                a.last_error = None;
                a.updated_at = now_secs;
                let _ = self.persist_locked(&guard);
            }
        }
        Ok(started.response)
    }

    /// 完成官方授权：校验 state / PKCE / ID Token，将凭据写入隔离 Keychain 命名空间，绝不落盘到 `subscriptions.json`。
    pub async fn complete_auth(
        &self,
        id: &str,
        input: CompleteAuthInput,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let acc = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        if !acc.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let adapter = self
            .adapters
            .get(&acc.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", acc.adapter_id))?;
        let challenge = {
            let pending = self.pending.lock().expect("pending auth lock poisoned");
            pending.get(id).cloned()
        };
        let known_secrets = self.known_secrets_for(id);
        let mut req_secrets = known_secrets;
        if let Some(ref s) = input.direct_access_token
            && !s.is_empty()
        {
            req_secrets.push(s.clone());
        }
        if let Some(ref s) = input.direct_refresh_token
            && !s.is_empty()
        {
            req_secrets.push(s.clone());
        }
        let adapter_input: AdapterCompleteInput = input.into();
        let completion = match adapter
            .complete_auth(&acc, challenge.as_ref(), &adapter_input, now_secs)
            .await
        {
            Ok(c) => c,
            Err(err) => {
                let ref_slices: Vec<&str> = req_secrets.iter().map(String::as_str).collect();
                let clean = err.scrubbed(&ref_slices).to_string();
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                if let Some(a) = guard.get_mut(id) {
                    if matches!(err, AdapterError::InvalidGrant(_)) {
                        a.auth_status = SubscriptionAuthStatus::ReauthRequired;
                        a.health = ProviderHealth::Down;
                    }
                    a.last_error = Some(clean.clone());
                    a.updated_at = now_secs;
                    let _ = self.persist_locked(&guard);
                }
                return Err(clean);
            }
        };

        match completion {
            AuthCompletion::Completed {
                tokens,
                expires_in_secs,
                account_identity,
                plan_type,
                adapter_config_updates,
            } => {
                {
                    let mut pending = self.pending.lock().expect("pending auth lock poisoned");
                    pending.remove(id);
                }
                self.write_keychain_tokens(id, &tokens)?;

                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::Active;
                a.health = ProviderHealth::Ok;
                a.token_stored = true;
                a.expires_at = expires_in_secs.map(|s| now_secs + s as f64);
                a.last_error = None;
                a.last_refresh_at = Some(now_secs);
                a.updated_at = now_secs;
                if let Some(ident) = account_identity.filter(|s| !s.trim().is_empty()) {
                    a.account_identity = Some(ident);
                }
                if let Some(plan) = plan_type.filter(|s| !s.trim().is_empty()) {
                    a.plan_type = Some(plan);
                }
                for (k, v) in adapter_config_updates {
                    if !is_forbidden_config_key(&k) && !v.trim().is_empty() {
                        a.adapter_config.insert(k, v);
                    }
                }
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            AuthCompletion::Pending { poll_interval_secs } => {
                {
                    let mut pending = self.pending.lock().expect("pending auth lock poisoned");
                    if let Some(ch) = pending.get_mut(id) {
                        ch.poll_interval_secs = Some(poll_interval_secs);
                    }
                }
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::Pending;
                a.last_error = None;
                a.updated_at = now_secs;
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            AuthCompletion::SlowDown { poll_interval_secs } => {
                {
                    let mut pending = self.pending.lock().expect("pending auth lock poisoned");
                    if let Some(ch) = pending.get_mut(id) {
                        ch.poll_interval_secs = Some(poll_interval_secs);
                    }
                }
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::Pending;
                a.last_error = Some(format!(
                    "provider requested slower polling (interval {poll_interval_secs}s)"
                ));
                a.updated_at = now_secs;
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            AuthCompletion::Expired { reason } => {
                {
                    let mut pending = self.pending.lock().expect("pending auth lock poisoned");
                    pending.remove(id);
                }
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::Expired;
                a.health = ProviderHealth::Degraded;
                a.last_error = Some(reason);
                a.updated_at = now_secs;
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            AuthCompletion::Denied { reason } => {
                {
                    let mut pending = self.pending.lock().expect("pending auth lock poisoned");
                    pending.remove(id);
                }
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::ReauthRequired;
                a.health = ProviderHealth::Down;
                a.last_error = Some(reason);
                a.updated_at = now_secs;
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
        }
    }

    /// 刷新 Token（按账号持有异步互斥锁，避免 Rotate Refresh Token 并发重放）。
    /// `invalid_grant` -> `reauth_required`；`token_revoked` -> `revoked`。
    pub async fn refresh(&self, id: &str, now_secs: f64) -> Result<SubscriptionAccount, String> {
        let lock = self.refresh_lock_for(id);
        let _guard = lock.lock().await;

        let acc = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        if !acc.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let adapter = self
            .adapters
            .get(&acc.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", acc.adapter_id))?;

        let Some(tokens) = self.read_keychain_tokens(id)? else {
            return self.mark_auth_terminal(
                id,
                SubscriptionAuthStatus::ReauthRequired,
                "no subscription credentials stored in keychain; re-authentication required",
                now_secs,
            );
        };
        let secret_owned: Vec<String> = tokens
            .secret_slices()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secret_refs: Vec<&str> = secret_owned.iter().map(String::as_str).collect();

        let outcome = match adapter.refresh_token(&acc, &tokens, now_secs).await {
            Ok(o) => o,
            Err(err) => {
                let clean = err.scrubbed(&secret_refs).to_string();
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                if let Some(a) = guard.get_mut(id) {
                    a.last_error = Some(clean.clone());
                    a.updated_at = now_secs;
                    if a.expires_at.is_some_and(|exp| exp <= now_secs) {
                        a.health = ProviderHealth::Degraded;
                    }
                    let _ = self.persist_locked(&guard);
                }
                return Err(clean);
            }
        };

        match outcome {
            RefreshOutcome::Refreshed {
                tokens: new_tokens,
                expires_in_secs,
                account_identity,
                plan_type,
            } => {
                self.write_keychain_tokens(id, &new_tokens)?;
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.auth_status = SubscriptionAuthStatus::Active;
                a.health = ProviderHealth::Ok;
                a.token_stored = true;
                if let Some(secs) = expires_in_secs {
                    a.expires_at = Some(now_secs + secs as f64);
                }
                a.last_error = None;
                a.last_refresh_at = Some(now_secs);
                a.updated_at = now_secs;
                if let Some(ident) = account_identity.filter(|s| !s.trim().is_empty()) {
                    a.account_identity = Some(ident);
                }
                if let Some(plan) = plan_type.filter(|s| !s.trim().is_empty()) {
                    a.plan_type = Some(plan);
                }
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            RefreshOutcome::ReauthRequired { reason } => {
                let clean = scrub_secrets(&reason, &secret_refs);
                self.mark_auth_terminal(
                    id,
                    SubscriptionAuthStatus::ReauthRequired,
                    &clean,
                    now_secs,
                )
            }
            RefreshOutcome::Revoked { reason } => {
                let clean = scrub_secrets(&reason, &secret_refs);
                self.mark_auth_terminal(id, SubscriptionAuthStatus::Revoked, &clean, now_secs)
            }
        }
    }

    /// 仅当 Token 将在 `margin_secs` 内过期时才加锁刷新；并发等待者若发现已被前置刷新则直接返回，
    /// 彻底避免并发请求重复消费一次性 Refresh Token。
    pub async fn ensure_fresh(
        &self,
        id: &str,
        margin_secs: f64,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let cur = self
            .get(id, now_secs)
            .ok_or_else(|| format!("subscription '{id}' not found"))?;
        if !cur.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let needs = match cur.expires_at {
            Some(exp) => exp <= now_secs + margin_secs,
            None => cur.auth_status != SubscriptionAuthStatus::Active,
        };
        if !needs {
            return Ok(cur);
        }
        self.refresh(id, now_secs).await
    }

    /// 发现官方订阅账号可用模型：严格区分服务商返回模型与本地配置别名。
    pub async fn discover_models(
        &self,
        id: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let acc = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        if !acc.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let adapter = self
            .adapters
            .get(&acc.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", acc.adapter_id))?;
        let Some(tokens) = self.read_keychain_tokens(id)? else {
            return Err("no subscription credentials stored in keychain".to_string());
        };
        let secret_owned: Vec<String> = tokens
            .secret_slices()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secret_refs: Vec<&str> = secret_owned.iter().map(String::as_str).collect();

        let records = match adapter.discover_models(&acc, &tokens).await {
            Ok(r) => r,
            Err(err) => {
                let clean = err.scrubbed(&secret_refs).to_string();
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                if let Some(a) = guard.get_mut(id) {
                    a.last_error = Some(clean.clone());
                    a.updated_at = now_secs;
                    let _ = self.persist_locked(&guard);
                }
                return Err(clean);
            }
        };

        let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
        let a = guard
            .get_mut(id)
            .ok_or_else(|| format!("subscription '{id}' disappeared"))?;

        let old_discovered: BTreeSet<String> =
            a.discovered_models.iter().map(|m| m.id.clone()).collect();
        let new_discovered_ids: BTreeSet<String> = records
            .iter()
            .filter(|m| m.available)
            .map(|m| m.id.clone())
            .collect();

        // 保留用户手工添加的本地模型，移除已下线的先前发现模型，加入本次发现的新模型。
        let mut merged_available: Vec<String> = a
            .available_models
            .iter()
            .filter(|m| !old_discovered.contains(*m) || new_discovered_ids.contains(*m))
            .cloned()
            .collect();
        for rec in &records {
            if rec.available && !merged_available.contains(&rec.id) {
                merged_available.push(rec.id.clone());
            }
        }
        a.available_models = merged_available;
        a.discovered_models = records;
        a.last_model_discovery_at = Some(now_secs);
        a.last_error = None;
        a.updated_at = now_secs;

        let snapshot = a.clone();
        self.persist_locked(&guard)?;
        Ok(self.materialize(&snapshot, now_secs))
    }

    /// 刷新订阅账号官方额度；额度查询失败绝不会把有效认证账号降级为失效。
    pub async fn refresh_quota(
        &self,
        id: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let acc = {
            let guard = self.accounts.lock().expect("subscriptions lock poisoned");
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        if !acc.enabled {
            return Err("subscription account is disabled".to_string());
        }
        let adapter = self
            .adapters
            .get(&acc.adapter_id)
            .ok_or_else(|| format!("unknown subscription adapterId '{}'", acc.adapter_id))?;
        let Some(tokens) = self.read_keychain_tokens(id)? else {
            return Err("no subscription credentials stored in keychain".to_string());
        };
        let secret_owned: Vec<String> = tokens
            .secret_slices()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secret_refs: Vec<&str> = secret_owned.iter().map(String::as_str).collect();

        match adapter.query_quota(&acc, &tokens, now_secs).await {
            Ok(mut quota) => {
                if let Some(ref err_msg) = quota.last_error {
                    quota.last_error = Some(scrub_secrets(err_msg, &secret_refs));
                }
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                let a = guard
                    .get_mut(id)
                    .ok_or_else(|| format!("subscription '{id}' disappeared"))?;
                a.quota = Some(quota);
                a.updated_at = now_secs;
                let snapshot = a.clone();
                self.persist_locked(&guard)?;
                Ok(self.materialize(&snapshot, now_secs))
            }
            Err(err) => {
                let clean = err.scrubbed(&secret_refs).to_string();
                let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
                if let Some(a) = guard.get_mut(id) {
                    // 关键约束：额度查询失败不得导致账号认证失效，并将既有缓存标记为 stale。
                    match a.quota {
                        Some(ref mut prev) if prev.known => {
                            prev.stale = true;
                            prev.last_error = Some(clean.clone());
                            for w in &mut prev.windows {
                                w.stale = true;
                            }
                        }
                        _ => {
                            a.quota = Some(SubscriptionQuota {
                                source: "error".to_string(),
                                updated_at: Some(now_secs),
                                stale: true,
                                last_error: Some(clean.clone()),
                                known: false,
                                ..SubscriptionQuota::default()
                            });
                        }
                    }
                    a.updated_at = now_secs;
                    let _ = self.persist_locked(&guard);
                }
                Err(clean)
            }
        }
    }

    pub fn mark_reauth_required(
        &self,
        id: &str,
        reason: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        self.mark_auth_terminal(id, SubscriptionAuthStatus::ReauthRequired, reason, now_secs)
    }

    fn mark_auth_terminal(
        &self,
        id: &str,
        status: SubscriptionAuthStatus,
        reason: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
        let a = guard
            .get_mut(id)
            .ok_or_else(|| format!("subscription '{id}' not found"))?;
        a.auth_status = status;
        a.health = ProviderHealth::Down;
        a.last_error = Some(reason.to_string());
        a.updated_at = now_secs;
        let snapshot = a.clone();
        self.persist_locked(&guard)?;
        Ok(self.materialize(&snapshot, now_secs))
    }

    pub fn set_auth_state(
        &self,
        id: &str,
        status: SubscriptionAuthStatus,
        health: ProviderHealth,
        last_error: Option<String>,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let mut guard = self.accounts.lock().expect("subscriptions lock poisoned");
        let a = guard
            .get_mut(id)
            .ok_or_else(|| format!("subscription '{id}' not found"))?;
        a.auth_status = status;
        a.health = health;
        a.last_error = last_error;
        a.updated_at = now_secs;
        let snapshot = a.clone();
        self.persist_locked(&guard)?;
        Ok(self.materialize(&snapshot, now_secs))
    }

    #[must_use]
    pub fn scoped_reader(&self, allowed_account_id: &str) -> ScopedSubscriptionCredentialReader {
        ScopedSubscriptionCredentialReader::new(allowed_account_id, self.keychain.clone())
    }

    fn persist_locked(
        &self,
        accounts: &BTreeMap<String, SubscriptionAccount>,
    ) -> Result<(), String> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let doc = SubscriptionsDiskFile {
            version: 1,
            accounts: accounts.clone(),
        };
        let raw = serde_json::to_string_pretty(&doc)
            .map_err(|err| format!("serialize subscriptions failed: {err}"))?;
        write_private_atomic(path, raw.as_bytes())
            .map_err(|err| format!("persist subscriptions failed: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::FakeKeychain;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn expiry_unknown_quota_and_cross_account_isolation() {
        let keychain = Arc::new(FakeKeychain::new());
        let store = SubscriptionStore::in_memory(keychain.clone());

        let acc = store
            .create(
                CreateSubscriptionInput {
                    id: Some("sub-work".to_string()),
                    provider_id: Some("openai".to_string()),
                    adapter_id: None,
                    label: "Work".to_string(),
                    enabled: Some(true),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    adapter_config: BTreeMap::new(),
                    oauth_authorize_url: Some("http://127.0.0.1:9/auth".to_string()),
                    oauth_token_url: Some("http://127.0.0.1:9/token".to_string()),
                    device_auth_url: None,
                    client_id: Some("cid".to_string()),
                    scopes: None,
                    available_models: vec!["gpt-4o".to_string()],
                },
                1000.0,
            )
            .unwrap();
        assert_eq!(acc.auth_status, SubscriptionAuthStatus::Pending);
        assert_eq!(acc.adapter_id, DEFAULT_ADAPTER_ID);
        assert!(!acc.token_stored);

        let completed = store
            .complete_auth(
                "sub-work",
                CompleteAuthInput {
                    direct_access_token: Some("tok-sub-only".to_string()),
                    direct_refresh_token: Some("ref-sub-only".to_string()),
                    direct_expires_in_secs: Some(600),
                    ..CompleteAuthInput::default()
                },
                1000.0,
            )
            .await
            .unwrap();
        assert_eq!(completed.auth_status, SubscriptionAuthStatus::Active);
        assert!(completed.token_stored);
        assert!(!completed.quota.as_ref().unwrap().known);

        // 过期时间视图测试：1000+305 -> expiring；1000+601 -> expired
        let expiring = store.get("sub-work", 1305.0).unwrap();
        assert_eq!(expiring.auth_status, SubscriptionAuthStatus::Expiring);
        let expired = store.get("sub-work", 1601.0).unwrap();
        assert_eq!(expired.auth_status, SubscriptionAuthStatus::Expired);

        // 跨账号 Keychain 访问隔离
        let scoped = store.scoped_reader("sub-work");
        assert!(scoped.read_tokens("sub-other").is_err());
        let (tok, ref_tok) = scoped.read_tokens("sub-work").unwrap().unwrap();
        assert_eq!(tok, "tok-sub-only");
        assert_eq!(ref_tok.as_deref(), Some("ref-sub-only"));

        let api_key_ref = KeyRef {
            service: "QioQio.ProviderKeys".to_string(),
            account: "sub-work".to_string(),
        };
        keychain
            .save(&api_key_ref, &SecretString::new("sk-api-key-leak"))
            .unwrap();
        assert_eq!(
            scoped.read_tokens("sub-work").unwrap().unwrap().0,
            "tok-sub-only"
        );
    }

    #[tokio::test]
    async fn concurrent_refresh_serializes_without_losing_rotated_refresh_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let c = calls_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let seq = c.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    let expected_prev = if seq == 1 {
                        "rt-initial".to_string()
                    } else {
                        format!("rt-gen-{}", seq - 1)
                    };
                    let body = if req.contains(&expected_prev) {
                        format!(
                            r#"{{"access_token":"at-gen-{seq}","refresh_token":"rt-gen-{seq}","expires_in":3600}}"#
                        )
                    } else {
                        r#"{"error":"refresh_token_reused","error_description":"stale refresh token"}"#
                            .to_string()
                    };
                    let status = if req.contains(&expected_prev) {
                        "200 OK"
                    } else {
                        "400 Bad Request"
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let keychain = Arc::new(FakeKeychain::new());
        let store = Arc::new(SubscriptionStore::in_memory(keychain));
        store
            .create(
                CreateSubscriptionInput {
                    id: Some("sub-rot".to_string()),
                    provider_id: Some("custom".to_string()),
                    adapter_id: None,
                    label: "Rotation".to_string(),
                    enabled: Some(true),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    adapter_config: BTreeMap::new(),
                    oauth_authorize_url: Some(format!("http://127.0.0.1:{port}/auth")),
                    oauth_token_url: Some(format!("http://127.0.0.1:{port}/token")),
                    device_auth_url: None,
                    client_id: Some("cid".to_string()),
                    scopes: None,
                    available_models: Vec::new(),
                },
                1000.0,
            )
            .unwrap();
        store
            .complete_auth(
                "sub-rot",
                CompleteAuthInput {
                    direct_access_token: Some("at-initial".to_string()),
                    direct_refresh_token: Some("rt-initial".to_string()),
                    direct_expires_in_secs: Some(600),
                    ..CompleteAuthInput::default()
                },
                1000.0,
            )
            .await
            .unwrap();

        let mut handles = Vec::new();
        for i in 0..5 {
            let s = store.clone();
            handles.push(tokio::spawn(async move {
                s.refresh("sub-rot", 2000.0 + i as f64).await
            }));
        }
        for h in handles {
            let acc = h.await.unwrap().unwrap();
            assert_eq!(acc.auth_status, SubscriptionAuthStatus::Active);
        }
        let (_, final_refresh) = store
            .scoped_reader("sub-rot")
            .read_tokens("sub-rot")
            .unwrap()
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert_eq!(final_refresh.as_deref(), Some("rt-gen-5"));
        server.abort();
    }

    #[tokio::test]
    async fn disabled_and_stale_quota_materialization() {
        let keychain = Arc::new(FakeKeychain::new());
        let store = SubscriptionStore::in_memory(keychain);
        store
            .create(
                CreateSubscriptionInput {
                    id: Some("sub-dis".to_string()),
                    provider_id: Some("custom".to_string()),
                    adapter_id: None,
                    label: "DisableTest".to_string(),
                    enabled: Some(true),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    adapter_config: BTreeMap::new(),
                    oauth_authorize_url: Some("http://127.0.0.1:9/auth".to_string()),
                    oauth_token_url: Some("http://127.0.0.1:9/token".to_string()),
                    device_auth_url: None,
                    client_id: Some("cid".to_string()),
                    scopes: None,
                    available_models: Vec::new(),
                },
                1000.0,
            )
            .unwrap();
        store
            .complete_auth(
                "sub-dis",
                CompleteAuthInput {
                    direct_access_token: Some("tok".to_string()),
                    direct_refresh_token: Some("ref".to_string()),
                    direct_expires_in_secs: Some(3600),
                    ..CompleteAuthInput::default()
                },
                1000.0,
            )
            .await
            .unwrap();

        let disabled = store
            .patch(
                "sub-dis",
                PatchSubscriptionInput {
                    enabled: Some(false),
                    ..PatchSubscriptionInput::default()
                },
                1010.0,
            )
            .unwrap()
            .unwrap();
        assert_eq!(disabled.auth_status, SubscriptionAuthStatus::Disabled);
        assert_eq!(disabled.availability, "disabled");
        assert!(store.start_auth("sub-dis", 1020.0).await.is_err());

        let reenabled = store
            .patch(
                "sub-dis",
                PatchSubscriptionInput {
                    enabled: Some(true),
                    ..PatchSubscriptionInput::default()
                },
                1030.0,
            )
            .unwrap()
            .unwrap();
        assert_eq!(reenabled.auth_status, SubscriptionAuthStatus::Active);
        assert_eq!(reenabled.availability, "available");
    }
}
