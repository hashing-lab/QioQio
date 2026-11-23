//! 官方订阅账号管理（OAuth 2.0 PKCE + RFC 8628 Device Authorization）。
//!
//! 严格红线（`03_PROVIDER_MODEL_SUBSCRIPTION.md`）：
//! - **仅**支持官方公开或服务条款允许的标准 OAuth 2.0 PKCE 与 RFC 8628 Device Auth；
//! - 绝不做任何客户端破解、会话 Cookie 窃取、风控绕过或伪造身份；
//! - Access/Refresh Token 仅存于独立 Keychain 命名空间 `QioQio.SubscriptionTokens`，
//!   `<home>/config/subscriptions.json` 只存非机密元数据；
//! - 账号/Adapter 之间凭据严格隔离（[`ScopedSubscriptionCredentialReader`]）；
//! - 额度无法从官方接口可靠读取时一律标记 `known = false`（UI 展示为 Unknown），绝不估算冒充。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use http::Method;
use qioqio_contract::{
    DeviceAuthStartResponse, ProviderHealth, SubscriptionAccount, SubscriptionAuthMethod,
    SubscriptionAuthStatus, SubscriptionQuota,
};
use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::write_private_atomic;
use crate::providers::{http_request_bytes, scrub_secrets};
use crate::token::generate_token;

pub const SUBSCRIPTION_TOKEN_SERVICE: &str = "QioQio.SubscriptionTokens";
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionSecretPayload {
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
}

/// 隔离作用域的订阅凭据访问器：单个账号只能读取自身 `account_id` 的密钥。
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

    /// 读取该订阅账号自身的 OAuth Token 载荷；跨账号访问拒绝。
    ///
    /// # Errors
    /// 跨账号越权访问或 Keychain 读取失败。
    pub fn read_tokens(&self, requested_account_id: &str) -> Result<Option<(String, Option<String>)>, String> {
        if requested_account_id != self.allowed_account_id {
            return Err(format!(
                "cross_subscription_credential_denied: '{}' cannot read '{}'",
                self.allowed_account_id, requested_account_id
            ));
        }
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: requested_account_id.to_string(),
        };
        let Some(secret) = self
            .keychain
            .load(&key_ref)
            .map_err(|err| format!("load subscription token failed: {err}"))?
        else {
            return Ok(None);
        };
        let parsed: SubscriptionSecretPayload = serde_json::from_str(secret.expose_secret())
            .map_err(|err| format!("corrupt subscription token payload: {err}"))?;
        Ok(Some((parsed.access_token, parsed.refresh_token)))
    }
}

#[derive(Debug, Clone)]
struct PendingAuthChallenge {
    state: String,
    code_verifier: String,
    device_code: Option<String>,
    expires_at_secs: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionsFileDoc {
    version: u32,
    #[serde(default)]
    accounts: BTreeMap<String, SubscriptionAccount>,
}

/// 新增订阅账号请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSubscriptionInput {
    #[serde(default)]
    pub id: Option<String>,
    pub provider_id: String,
    pub label: String,
    pub auth_method: SubscriptionAuthMethod,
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
    pub available_models: Option<Vec<String>>,
    pub plan_type: Option<String>,
    pub account_identity: Option<String>,
}

/// 完成授权请求体（授权码回传或 Device Code 轮询结果）。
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
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
    #[serde(default)]
    pub account_identity: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
}

/// 线程安全官方订阅账号状态存储。
pub struct SubscriptionStore {
    path: Option<PathBuf>,
    keychain: Arc<dyn KeychainBackend>,
    accounts: Mutex<BTreeMap<String, SubscriptionAccount>>,
    pending: Mutex<BTreeMap<String, PendingAuthChallenge>>,
}

impl std::fmt::Debug for SubscriptionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriptionStore")
            .field("path", &self.path)
            .finish()
    }
}

impl SubscriptionStore {
    #[must_use]
    pub fn in_memory(keychain: Arc<dyn KeychainBackend>) -> Self {
        Self {
            path: None,
            keychain,
            accounts: Mutex::new(BTreeMap::new()),
            pending: Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn load_or_init(path: PathBuf, keychain: Arc<dyn KeychainBackend>) -> Self {
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<SubscriptionsFileDoc>(&raw).ok())
            .map(|doc| doc.accounts)
            .unwrap_or_default();
        Self {
            path: Some(path),
            keychain,
            accounts: Mutex::new(loaded),
            pending: Mutex::new(BTreeMap::new()),
        }
    }

    /// 列出订阅账号（按 `now_secs` 实时计算过期/即将过期状态与 `tokenStored` 布尔）。
    #[must_use]
    pub fn list(&self, now_secs: f64) -> Vec<SubscriptionAccount> {
        self.accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|acc| self.materialize(acc, now_secs))
            .collect()
    }

    #[must_use]
    pub fn get(&self, id: &str, now_secs: f64) -> Option<SubscriptionAccount> {
        self.accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|acc| self.materialize(acc, now_secs))
    }

    fn materialize(&self, acc: &SubscriptionAccount, now_secs: f64) -> SubscriptionAccount {
        let mut out = acc.clone();
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: acc.id.clone(),
        };
        out.token_stored = self.keychain.exists(&key_ref).unwrap_or(false);
        if out.auth_status == SubscriptionAuthStatus::Active
            && let Some(exp) = out.expires_at
        {
            if exp <= now_secs {
                out.auth_status = SubscriptionAuthStatus::Expired;
                out.health = ProviderHealth::Degraded;
            } else if exp <= now_secs + 300.0 {
                out.auth_status = SubscriptionAuthStatus::Expiring;
            }
        }
        out
    }

    /// 新增官方订阅账号配置（无任何明文 Token）。
    ///
    /// # Errors
    /// 参数非法或持久化失败。
    pub fn create(
        &self,
        input: CreateSubscriptionInput,
        now_ms: f64,
    ) -> Result<SubscriptionAccount, String> {
        let label = input.label.trim().to_string();
        if label.is_empty() {
            return Err("subscription label cannot be empty".into());
        }
        let provider_id = input.provider_id.trim().to_string();
        if provider_id.is_empty() {
            return Err("providerId cannot be empty".into());
        }
        let id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("sub-{}", &generate_token()[..10]));

        let account = SubscriptionAccount {
            id: id.clone(),
            provider_id,
            label,
            account_identity: None,
            plan_type: None,
            auth_method: input.auth_method,
            auth_status: SubscriptionAuthStatus::Pending,
            expires_at: None,
            available_models: input.available_models,
            health: ProviderHealth::Unknown,
            quota: Some(SubscriptionQuota {
                remaining: None,
                limit: None,
                unit: None,
                reset_at: None,
                source: "unavailable".to_string(),
                updated_at: None,
                known: false,
            }),
            token_stored: false,
            last_error: None,
            oauth_authorize_url: input.oauth_authorize_url,
            oauth_token_url: input.oauth_token_url,
            device_auth_url: input.device_auth_url,
            client_id: input.client_id,
            scopes: input.scopes,
            created_at: now_ms,
            updated_at: now_ms,
        };

        let doc = {
            let mut guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&id) {
                return Err(format!("subscription '{id}' already exists"));
            }
            guard.insert(id, account.clone());
            SubscriptionsFileDoc {
                version: 1,
                accounts: guard.clone(),
            }
        };
        if let Some(path) = self.path.as_deref() {
            persist_doc(path, &doc)?;
        }
        Ok(account)
    }

    /// PATCH 账号元数据。
    ///
    /// # Errors
    /// 写盘失败。
    pub fn patch(
        &self,
        id: &str,
        patch: PatchSubscriptionInput,
        now_ms: f64,
    ) -> Result<Option<SubscriptionAccount>, String> {
        let (updated, doc) = {
            let mut guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(acc) = guard.get_mut(id) else {
                return Ok(None);
            };
            if let Some(ref label) = patch.label
                && !label.trim().is_empty()
            {
                acc.label = label.trim().to_string();
            }
            if let Some(models) = patch.available_models {
                acc.available_models = models;
            }
            if let Some(plan) = patch.plan_type {
                acc.plan_type = Some(plan);
            }
            if let Some(ident) = patch.account_identity {
                acc.account_identity = Some(ident);
            }
            acc.updated_at = now_ms;
            (
                acc.clone(),
                SubscriptionsFileDoc {
                    version: 1,
                    accounts: guard.clone(),
                },
            )
        };
        if let Some(path) = self.path.as_deref() {
            persist_doc(path, &doc)?;
        }
        Ok(Some(self.materialize(&updated, now_ms / 1000.0)))
    }

    /// 删除订阅账号并清理 Keychain 中的令牌。
    ///
    /// # Errors
    /// 写盘失败。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let doc = {
            let mut guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.remove(id).is_none() {
                return Ok(false);
            }
            SubscriptionsFileDoc {
                version: 1,
                accounts: guard.clone(),
            }
        };
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let _ = self.keychain.delete(&KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: id.to_string(),
        });
        if let Some(path) = self.path.as_deref() {
            persist_doc(path, &doc)?;
        }
        Ok(true)
    }

    /// 发起官方 OAuth 2.0 PKCE 或 RFC 8628 Device Authorization 授权流程。
    ///
    /// # Errors
    /// 账号不存在、缺少官方 URL、或网络请求失败。
    pub async fn start_auth(
        &self,
        id: &str,
        now_secs: f64,
    ) -> Result<DeviceAuthStartResponse, String> {
        let acc = {
            let guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        let state = generate_token()[..24].to_string();
        let code_verifier = format!("{}{}", generate_token(), generate_token())[..64].to_string();
        let mut hasher = Sha256::new();
        hasher.update(code_verifier.as_bytes());
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());

        match acc.auth_method {
            SubscriptionAuthMethod::OauthPkce => {
                let auth_url = acc
                    .oauth_authorize_url
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "oauthAuthorizeUrl is required for oauth_pkce".to_string())?;
                let client_id = acc.client_id.as_deref().unwrap_or("qioqio-cli");
                let scope_str = acc
                    .scopes
                    .as_ref()
                    .map(|v| v.join(" "))
                    .unwrap_or_else(|| "openid profile".to_string());
                let sep = if auth_url.contains('?') { '&' } else { '?' };
                let full_url = format!(
                    "{auth_url}{sep}response_type=code&client_id={}&scope={}&state={state}&code_challenge={challenge}&code_challenge_method=S256",
                    form_encode(client_id),
                    form_encode(&scope_str),
                );
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        id.to_string(),
                        PendingAuthChallenge {
                            state: state.clone(),
                            code_verifier,
                            device_code: None,
                            expires_at_secs: now_secs + 600.0,
                        },
                    );
                Ok(DeviceAuthStartResponse {
                    account_id: id.to_string(),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    verification_uri: None,
                    user_code: None,
                    authorize_url: Some(full_url),
                    state,
                    expires_in_secs: 600,
                })
            }
            SubscriptionAuthMethod::DeviceAuth => {
                let device_url = acc
                    .device_auth_url
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "deviceAuthUrl is required for device_auth".to_string())?;
                let client_id = acc.client_id.as_deref().unwrap_or("qioqio-cli");
                let scope_str = acc
                    .scopes
                    .as_ref()
                    .map(|v| v.join(" "))
                    .unwrap_or_else(|| "openid profile offline_access".to_string());
                let form = format!(
                    "client_id={}&scope={}",
                    form_encode(client_id),
                    form_encode(&scope_str)
                );
                let headers = vec![(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )];
                let (status, bytes) = http_request_bytes(
                    Method::POST,
                    device_url,
                    &headers,
                    Some(form.into_bytes()),
                    AUTH_TIMEOUT,
                )
                .await?;
                if !(200..300).contains(&status) {
                    return Err(format!("device authorization endpoint returned HTTP {status}"));
                }
                let val: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("invalid device auth JSON response: {e}"))?;
                let device_code = val
                    .get("device_code")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "device_auth response missing device_code".to_string())?
                    .to_string();
                let user_code = val
                    .get("user_code")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned);
                let verification_uri = val
                    .get("verification_uri_complete")
                    .or_else(|| val.get("verification_uri"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned);
                let expires_in = val
                    .get("expires_in")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(600);
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        id.to_string(),
                        PendingAuthChallenge {
                            state: state.clone(),
                            code_verifier,
                            device_code: Some(device_code),
                            expires_at_secs: now_secs + expires_in as f64,
                        },
                    );
                Ok(DeviceAuthStartResponse {
                    account_id: id.to_string(),
                    auth_method: SubscriptionAuthMethod::DeviceAuth,
                    verification_uri,
                    user_code,
                    authorize_url: None,
                    state,
                    expires_in_secs: expires_in,
                })
            }
        }
    }

    /// 完成官方授权：用 Authorization Code（PKCE）或 Device Code 兑换 Token 并存入 Keychain。
    ///
    /// # Errors
    /// state CSRF 校验失败、过期或令牌兑换失败（绝不暴露明文 Token）。
    pub async fn complete_auth(
        &self,
        id: &str,
        input: CompleteAuthInput,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let acc = {
            let guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned();

        if let Some(ref chal) = pending {
            if chal.expires_at_secs <= now_secs {
                return Err("pending auth challenge expired; restart auth flow".into());
            }
            if let Some(ref provided_state) = input.state
                && provided_state != &chal.state
            {
                return Err("oauth state mismatch (CSRF guard)".into());
            }
        }

        let (access_token, refresh_token, expires_in) = if let Some(direct_token) =
            input.access_token.as_deref().filter(|s| !s.trim().is_empty())
        {
            (
                direct_token.to_string(),
                input.refresh_token.clone(),
                input.expires_in_secs,
            )
        } else {
            let token_url = acc
                .oauth_token_url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "oauthTokenUrl is required to exchange code".to_string())?;
            let client_id = acc.client_id.as_deref().unwrap_or("qioqio-cli");
            let form = match acc.auth_method {
                SubscriptionAuthMethod::OauthPkce => {
                    let code = input
                        .code
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "authorization code is required".to_string())?;
                    let verifier = pending
                        .as_ref()
                        .map(|p| p.code_verifier.as_str())
                        .unwrap_or("");
                    let mut body = format!(
                        "grant_type=authorization_code&client_id={}&code={}&code_verifier={verifier}",
                        form_encode(client_id),
                        form_encode(code),
                    );
                    if let Some(ref redir) = input.redirect_uri {
                        body.push_str(&format!("&redirect_uri={}", form_encode(redir)));
                    }
                    body
                }
                SubscriptionAuthMethod::DeviceAuth => {
                    let dev_code = input
                        .device_code
                        .as_deref()
                        .or_else(|| pending.as_ref().and_then(|p| p.device_code.as_deref()))
                        .ok_or_else(|| "deviceCode is required".to_string())?;
                    format!(
                        "grant_type=urn:ietf:params:oauth:grant-type:device_code&client_id={}&device_code={}",
                        form_encode(client_id),
                        form_encode(dev_code),
                    )
                }
            };
            let headers = vec![(
                "content-type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            )];
            let (status, bytes) = http_request_bytes(
                Method::POST,
                token_url,
                &headers,
                Some(form.into_bytes()),
                AUTH_TIMEOUT,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("token endpoint rejected exchange (HTTP {status})"));
            }
            let val: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("invalid token endpoint JSON: {e}"))?;
            let at = val
                .get("access_token")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "token response missing access_token".to_string())?
                .to_string();
            let rt = val
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let exp = val.get("expires_in").and_then(|v| v.as_u64());
            (at, rt, exp)
        };

        let payload = SubscriptionSecretPayload {
            access_token: access_token.clone(),
            refresh_token: refresh_token.clone(),
        };
        let serialized = serde_json::to_string(&payload)
            .map_err(|e| format!("serialize token failed: {e}"))?;
        let key_ref = KeyRef {
            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
            account: id.to_string(),
        };
        self.keychain
            .save(&key_ref, &SecretString::new(serialized))
            .map_err(|e| scrub_secrets(&format!("save token failed: {e}"), &[&access_token]))?;

        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);

        let now_ms = now_secs * 1000.0;
        let (updated, doc) = {
            let mut guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let acc_mut = guard
                .get_mut(id)
                .ok_or_else(|| format!("subscription '{id}' not found"))?;
            acc_mut.auth_status = SubscriptionAuthStatus::Active;
            acc_mut.health = ProviderHealth::Ok;
            acc_mut.token_stored = true;
            acc_mut.last_error = None;
            acc_mut.expires_at = expires_in.map(|secs| now_secs + secs as f64);
            if let Some(ident) = input.account_identity {
                acc_mut.account_identity = Some(ident);
            }
            if let Some(plan) = input.plan_type {
                acc_mut.plan_type = Some(plan);
            }
            acc_mut.updated_at = now_ms;
            (
                acc_mut.clone(),
                SubscriptionsFileDoc {
                    version: 1,
                    accounts: guard.clone(),
                },
            )
        };
        if let Some(path) = self.path.as_deref() {
            persist_doc(path, &doc)?;
        }
        Ok(self.materialize(&updated, now_secs))
    }

    /// 刷新官方 OAuth Refresh Token；若上游返回 400/401，状态精准转为 `reauth_required`。
    ///
    /// # Errors
    /// 缺少 refresh token、配置不完整或写入失败。
    pub async fn refresh(&self, id: &str, now_secs: f64) -> Result<SubscriptionAccount, String> {
        let acc = {
            let guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(id)
                .cloned()
                .ok_or_else(|| format!("subscription '{id}' not found"))?
        };
        let token_url = acc
            .oauth_token_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "oauthTokenUrl is required for refresh".to_string())?;
        let scoped = ScopedSubscriptionCredentialReader::new(id, Arc::clone(&self.keychain));
        let tokens = scoped.read_tokens(id)?;
        let Some((old_access, Some(refresh_tok))) = tokens else {
            return self.mark_reauth_required(
                id,
                "no refresh token available; re-authentication required",
                now_secs,
            );
        };

        let client_id = acc.client_id.as_deref().unwrap_or("qioqio-cli");
        let form = format!(
            "grant_type=refresh_token&client_id={}&refresh_token={}",
            form_encode(client_id),
            form_encode(&refresh_tok),
        );
        let headers = vec![(
            "content-type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        )];
        let res = http_request_bytes(
            Method::POST,
            token_url,
            &headers,
            Some(form.into_bytes()),
            AUTH_TIMEOUT,
        )
        .await;

        let now_ms = now_secs * 1000.0;
        match res {
            Ok((status, bytes)) if (200..300).contains(&status) => {
                let val: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("invalid refresh JSON response: {e}"))?;
                let new_access = val
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "refresh response missing access_token".to_string())?
                    .to_string();
                let new_refresh = val
                    .get("refresh_token")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .or(Some(refresh_tok));
                let expires_in = val.get("expires_in").and_then(|v| v.as_u64());
                let payload = SubscriptionSecretPayload {
                    access_token: new_access.clone(),
                    refresh_token: new_refresh,
                };
                let serialized = serde_json::to_string(&payload)
                    .map_err(|e| format!("serialize refreshed token failed: {e}"))?;
                self.keychain
                    .save(
                        &KeyRef {
                            service: SUBSCRIPTION_TOKEN_SERVICE.to_string(),
                            account: id.to_string(),
                        },
                        &SecretString::new(serialized),
                    )
                    .map_err(|e| scrub_secrets(&format!("save token failed: {e}"), &[&new_access]))?;

                let (updated, doc) = {
                    let mut guard = self
                        .accounts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let acc_mut = guard
                        .get_mut(id)
                        .ok_or_else(|| format!("subscription '{id}' not found"))?;
                    acc_mut.auth_status = SubscriptionAuthStatus::Active;
                    acc_mut.health = ProviderHealth::Ok;
                    acc_mut.token_stored = true;
                    acc_mut.last_error = None;
                    acc_mut.expires_at = expires_in.map(|secs| now_secs + secs as f64);
                    acc_mut.updated_at = now_ms;
                    (
                        acc_mut.clone(),
                        SubscriptionsFileDoc {
                            version: 1,
                            accounts: guard.clone(),
                        },
                    )
                };
                if let Some(path) = self.path.as_deref() {
                    persist_doc(path, &doc)?;
                }
                Ok(self.materialize(&updated, now_secs))
            }
            Ok((status, _bytes)) if status == 400 || status == 401 || status == 403 => self
                .mark_reauth_required(
                    id,
                    &format!("token refresh rejected (HTTP {status}); re-authentication required"),
                    now_secs,
                ),
            Ok((status, _)) => self.mark_error(
                id,
                &format!("token refresh failed (HTTP {status})"),
                now_secs,
            ),
            Err(err) => {
                let clean = scrub_secrets(&err, &[&old_access, &refresh_tok]);
                self.mark_error(id, &clean, now_secs)
            }
        }
    }

    fn mark_reauth_required(
        &self,
        id: &str,
        reason: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        self.set_auth_state(
            id,
            SubscriptionAuthStatus::ReauthRequired,
            ProviderHealth::Degraded,
            reason,
            now_secs,
        )
    }

    fn mark_error(
        &self,
        id: &str,
        reason: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        self.set_auth_state(
            id,
            SubscriptionAuthStatus::Error,
            ProviderHealth::Degraded,
            reason,
            now_secs,
        )
    }

    fn set_auth_state(
        &self,
        id: &str,
        status: SubscriptionAuthStatus,
        health: ProviderHealth,
        reason: &str,
        now_secs: f64,
    ) -> Result<SubscriptionAccount, String> {
        let (updated, doc) = {
            let mut guard = self
                .accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let acc_mut = guard
                .get_mut(id)
                .ok_or_else(|| format!("subscription '{id}' not found"))?;
            acc_mut.auth_status = status;
            acc_mut.health = health;
            acc_mut.last_error = Some(reason.to_string());
            acc_mut.updated_at = now_secs * 1000.0;
            (
                acc_mut.clone(),
                SubscriptionsFileDoc {
                    version: 1,
                    accounts: guard.clone(),
                },
            )
        };
        if let Some(path) = self.path.as_deref() {
            persist_doc(path, &doc)?;
        }
        Ok(self.materialize(&updated, now_secs))
    }

    /// 供账号专属 Adapter 按作用域读取其 Token（隔离其他账号与 Provider）。
    #[must_use]
    pub fn scoped_reader(&self, allowed_account_id: &str) -> ScopedSubscriptionCredentialReader {
        ScopedSubscriptionCredentialReader::new(allowed_account_id, Arc::clone(&self.keychain))
    }
}

fn form_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn persist_doc(path: &Path, doc: &SubscriptionsFileDoc) -> Result<(), String> {
    let raw = serde_json::to_vec_pretty(doc)
        .map_err(|err| format!("serialize subscriptions failed: {err}"))?;
    write_private_atomic(path, &raw)
        .map_err(|err| format!("persist subscriptions failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::keychain::FakeKeychain;

    #[tokio::test]
    async fn expiry_unknown_quota_and_cross_account_isolation() {
        let kc = Arc::new(FakeKeychain::new());
        let store = SubscriptionStore::in_memory(kc.clone());
        let acc = store
            .create(
                CreateSubscriptionInput {
                    id: Some("sub-a".into()),
                    provider_id: "openai".into(),
                    label: "Work".into(),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    oauth_authorize_url: Some("https://auth.example.com/authorize".into()),
                    oauth_token_url: Some("https://auth.example.com/token".into()),
                    device_auth_url: None,
                    client_id: Some("cli".into()),
                    scopes: None,
                    available_models: vec!["gpt-5".into()],
                },
                1_000_000.0,
            )
            .unwrap();
        assert_eq!(acc.auth_status, SubscriptionAuthStatus::Pending);
        assert!(!acc.quota.as_ref().unwrap().known);

        let started = store.start_auth("sub-a", 1_000.0).await.unwrap();
        assert!(started.authorize_url.as_ref().unwrap().contains("code_challenge_method=S256"));

        // 错误 state 拒绝完成授权
        let csrf_err = store
            .complete_auth(
                "sub-a",
                CompleteAuthInput {
                    state: Some("wrong-state".into()),
                    access_token: Some("tok-a".into()),
                    ..CompleteAuthInput::default()
                },
                1_005.0,
            )
            .await
            .unwrap_err();
        assert!(csrf_err.contains("state mismatch"));

        let active = store
            .complete_auth(
                "sub-a",
                CompleteAuthInput {
                    state: Some(started.state),
                    access_token: Some("tok-secret-a".into()),
                    refresh_token: Some("ref-secret-a".into()),
                    expires_in_secs: Some(600),
                    ..CompleteAuthInput::default()
                },
                1_005.0,
            )
            .await
            .unwrap();
        assert_eq!(active.auth_status, SubscriptionAuthStatus::Active);
        assert!(active.token_stored);

        // 时间推进至过期后 -> 真实返回 Expired
        assert_eq!(
            store.get("sub-a", 1_700.0).unwrap().auth_status,
            SubscriptionAuthStatus::Expired
        );

        // 账号间凭据隔离：sub-b 绝不能读取 sub-a 的 token
        let scoped_b = store.scoped_reader("sub-b");
        assert!(
            scoped_b
                .read_tokens("sub-a")
                .unwrap_err()
                .contains("cross_subscription_credential_denied")
        );
    }
}
