//! QioQio 原生订阅账号适配器架构（Stage 11.1）。
//!
//! 架构边界：
//! - **职责分离**：本模块仅负责官方订阅账号的认证（OAuth 2.0 PKCE / RFC 8628 Device Auth）、
//!   Token 刷新、可用模型发现与额度查询，绝不耦合 LLM 请求协议转换；
//! - **安全与合规**：不使用任何第三方 Go 运行时、不包装外部客户端、不硬编码第三方 Client Secret、
//!   所有 Token 字段的 `Debug` 实现与错误文本强制脱敏；
//! - **参考溯源**：部分协议流程与测试场景参考自 Magpie（MIT License, Copyright (c) 2026 yetone），
//!   并按 QioQio 原生 Rust 异步架构与安全隔离模型独立重写。

pub mod claude_oauth;
pub mod copilot;
pub mod openai_chatgpt;
pub mod openai_siwc;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http::Method;
use qioqio_contract::{
    DeviceAuthStartResponse, SubscriptionAccount, SubscriptionAdapterDescriptor,
    SubscriptionAdapterFieldSchema, SubscriptionAuthMethod, SubscriptionModelRecord,
    SubscriptionQuota,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::providers::{http_request_with_headers, scrub_secrets};

pub const DEFAULT_ADAPTER_ID: &str = "generic_oauth";
pub const ADAPTER_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 订阅账号隔离密钥载荷（仅存于 `QioQio.SubscriptionTokens` Keychain，自定义 `Debug` 强制脱敏）。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionTokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_expires_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
}

impl std::fmt::Debug for SubscriptionTokenSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriptionTokenSet")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("session_expires_at", &self.session_expires_at)
            .field("session_api_base", &self.session_api_base)
            .field("issued_client_id", &self.issued_client_id)
            .field("host_id", &self.host_id)
            .finish()
    }
}

impl SubscriptionTokenSet {
    #[must_use]
    pub fn secret_slices(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if !self.access_token.is_empty() {
            out.push(self.access_token.as_str());
        }
        if let Some(ref s) = self.refresh_token
            && !s.is_empty()
        {
            out.push(s.as_str());
        }
        if let Some(ref s) = self.id_token
            && !s.is_empty()
        {
            out.push(s.as_str());
        }
        if let Some(ref s) = self.session_token
            && !s.is_empty()
        {
            out.push(s.as_str());
        }
        out
    }
}

/// 认证启动时附带的 Adapter 专属待验证挑战字段。
#[derive(Debug, Clone, Default)]
pub struct PendingChallengeExtra {
    pub state: String,
    pub code_verifier: String,
    pub device_code: Option<String>,
    pub user_code: Option<String>,
    pub redirect_uri: Option<String>,
    pub nonce: Option<String>,
    pub host_id: Option<String>,
    pub poll_interval_secs: Option<u64>,
    pub expires_at_secs: f64,
}

/// `start_auth` 返回结构。
#[derive(Debug, Clone)]
pub struct AdapterAuthStart {
    pub response: DeviceAuthStartResponse,
    pub challenge: PendingChallengeExtra,
}

/// `complete_auth` 传入上下文。
#[derive(Debug, Clone, Default)]
pub struct AdapterCompleteInput {
    pub state: Option<String>,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub device_code: Option<String>,
    pub code_verifier_override: Option<String>,
    pub issued_client_id: Option<String>,
    pub direct_access_token: Option<String>,
    pub direct_refresh_token: Option<String>,
    pub direct_expires_in_secs: Option<u64>,
    pub account_identity: Option<String>,
    pub plan_type: Option<String>,
}

/// `complete_auth` 统一状态机输出。
#[derive(Debug)]
pub enum AuthCompletion {
    Completed {
        tokens: Box<SubscriptionTokenSet>,
        expires_in_secs: Option<u64>,
        account_identity: Option<String>,
        plan_type: Option<String>,
        adapter_config_updates: BTreeMap<String, String>,
    },
    Pending {
        poll_interval_secs: u64,
    },
    SlowDown {
        poll_interval_secs: u64,
    },
    Expired {
        reason: String,
    },
    Denied {
        reason: String,
    },
}

/// `refresh_token` 统一输出。
#[derive(Debug)]
pub enum RefreshOutcome {
    Refreshed {
        tokens: Box<SubscriptionTokenSet>,
        expires_in_secs: Option<u64>,
        account_identity: Option<String>,
        plan_type: Option<String>,
    },
    ReauthRequired {
        reason: String,
    },
    Revoked {
        reason: String,
    },
}

/// 适配器统一错误分类。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    #[error("account is disabled")]
    Disabled,
    #[error("configuration error: {0}")]
    Config(String),
    #[error("authorization rejected: {0}")]
    AuthRejected(String),
    #[error("invalid_grant: {0}")]
    InvalidGrant(String),
    #[error("authorization revoked: {0}")]
    Revoked(String),
    #[error("bad request (HTTP 400): {0}")]
    BadRequest(String),
    #[error("unauthorized (HTTP 401): {0}")]
    Unauthorized(String),
    #[error("forbidden (HTTP 403): {0}")]
    Forbidden(String),
    #[error("rate limited (HTTP 429): {detail}")]
    RateLimited {
        retry_after_secs: Option<u64>,
        detail: String,
    },
    #[error("upstream server error (HTTP {status}): {detail}")]
    ServerError { status: u16, detail: String },
    #[error("request timeout: {0}")]
    Timeout(String),
    #[error("DNS resolution failed: {0}")]
    DnsFailed(String),
    #[error("TLS error: {0}")]
    TlsError(String),
    #[error("invalid upstream response: {0}")]
    InvalidResponse(String),
    #[error("capability unavailable: {0}")]
    Unavailable(String),
}

impl AdapterError {
    #[must_use]
    pub fn scrubbed(&self, secrets: &[&str]) -> Self {
        let s = |msg: &str| scrub_secrets(msg, secrets);
        match self {
            Self::Disabled => Self::Disabled,
            Self::Config(m) => Self::Config(s(m)),
            Self::AuthRejected(m) => Self::AuthRejected(s(m)),
            Self::InvalidGrant(m) => Self::InvalidGrant(s(m)),
            Self::Revoked(m) => Self::Revoked(s(m)),
            Self::BadRequest(m) => Self::BadRequest(s(m)),
            Self::Unauthorized(m) => Self::Unauthorized(s(m)),
            Self::Forbidden(m) => Self::Forbidden(s(m)),
            Self::RateLimited {
                retry_after_secs,
                detail,
            } => Self::RateLimited {
                retry_after_secs: *retry_after_secs,
                detail: s(detail),
            },
            Self::ServerError { status, detail } => Self::ServerError {
                status: *status,
                detail: s(detail),
            },
            Self::Timeout(m) => Self::Timeout(s(m)),
            Self::DnsFailed(m) => Self::DnsFailed(s(m)),
            Self::TlsError(m) => Self::TlsError(s(m)),
            Self::InvalidResponse(m) => Self::InvalidResponse(s(m)),
            Self::Unavailable(m) => Self::Unavailable(s(m)),
        }
    }
}

/// 订阅适配器统一 Trait（与上游 LLM 协议转换器严格分离）。
pub trait SubscriptionAdapter: Send + Sync {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor;

    fn validate_config(&self, account: &SubscriptionAccount) -> Result<(), AdapterError> {
        let _ = account;
        Ok(())
    }

    fn start_auth<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        state: &'a str,
        code_verifier: &'a str,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<AdapterAuthStart, AdapterError>>;

    fn complete_auth<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        challenge: Option<&'a PendingChallengeExtra>,
        input: &'a AdapterCompleteInput,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<AuthCompletion, AdapterError>>;

    fn refresh_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<RefreshOutcome, AdapterError>>;

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>>;

    fn query_quota<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<SubscriptionQuota, AdapterError>>;

    fn revoke_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        let _ = (account, tokens);
        Box::pin(async move { Ok(()) })
    }
}

/// 订阅适配器注册表（扩展于现有订阅系统，不建立重复的 ProviderRegistry）。
pub struct AdapterRegistry {
    adapters: BTreeMap<String, Arc<dyn SubscriptionAdapter>>,
}

impl std::fmt::Debug for AdapterRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterRegistry")
            .field("adapters", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Default for AdapterRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl AdapterRegistry {
    #[must_use]
    pub fn builtin() -> Self {
        let mut reg = Self {
            adapters: BTreeMap::new(),
        };
        reg.register(Arc::new(GenericOAuthAdapter));
        reg.register(Arc::new(claude_oauth::ClaudeOAuthAdapter));
        reg.register(Arc::new(copilot::GitHubCopilotAdapter));
        reg.register(Arc::new(openai_chatgpt::OpenAiChatGptAdapter));
        reg.register(Arc::new(openai_siwc::OpenAiSiwcAdapter));
        reg
    }

    pub fn register(&mut self, adapter: Arc<dyn SubscriptionAdapter>) {
        let id = adapter.descriptor().adapter_id;
        self.adapters.insert(id, adapter);
    }

    #[must_use]
    pub fn get(&self, adapter_id: &str) -> Option<Arc<dyn SubscriptionAdapter>> {
        self.adapters.get(adapter_id).cloned()
    }

    #[must_use]
    pub fn list_descriptors(&self) -> Vec<SubscriptionAdapterDescriptor> {
        self.adapters.values().map(|a| a.descriptor()).collect()
    }
}

/// Stage 03 通用 OAuth 2.0 PKCE + RFC 8628 Device Auth 适配器（向后兼容既有账号）。
pub struct GenericOAuthAdapter;

impl SubscriptionAdapter for GenericOAuthAdapter {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor {
        SubscriptionAdapterDescriptor {
            adapter_id: DEFAULT_ADAPTER_ID.to_string(),
            provider_id: "custom".to_string(),
            display_name: "Generic OAuth 2.0 / Device Auth".to_string(),
            auth_methods: vec![
                SubscriptionAuthMethod::OauthPkce,
                SubscriptionAuthMethod::DeviceAuth,
            ],
            supports_model_discovery: false,
            supports_quota_query: false,
            supports_token_refresh: true,
            config_schema: vec![SubscriptionAdapterFieldSchema {
                key: "clientId".to_string(),
                label: "Client ID".to_string(),
                field_type: "string".to_string(),
                required: false,
                default_value: None,
                placeholder: Some("qioqio-cli".to_string()),
                description: Some("官方公开 OAuth 客户端 ID".to_string()),
            }],
            notes: Some(
                "通用标准 OAuth 2.0 PKCE / RFC 8628 设备码适配器；不包含厂商专有额度与模型发现接口。"
                    .to_string(),
            ),
        }
    }

    fn start_auth<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        state: &'a str,
        code_verifier: &'a str,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<AdapterAuthStart, AdapterError>> {
        Box::pin(async move {
            let challenge = pkce_s256_challenge(code_verifier);
            let client_id = resolve_client_id(account, "qioqio-cli");
            match account.auth_method {
                SubscriptionAuthMethod::OauthPkce => {
                    let auth_url = account
                        .oauth_authorize_url
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            AdapterError::Config(
                                "oauthAuthorizeUrl is required for oauth_pkce".into(),
                            )
                        })?;
                    let scope_str = account
                        .scopes
                        .as_ref()
                        .map(|v| v.join(" "))
                        .unwrap_or_else(|| "openid profile".to_string());
                    let sep = if auth_url.contains('?') { '&' } else { '?' };
                    let mut full_url = format!(
                        "{auth_url}{sep}response_type=code&client_id={}&scope={}&state={state}&code_challenge={challenge}&code_challenge_method=S256",
                        form_encode(&client_id),
                        form_encode(&scope_str),
                    );
                    if let Some(redir) = account
                        .adapter_config
                        .get("redirectUri")
                        .filter(|s| !s.trim().is_empty())
                    {
                        full_url.push_str(&format!("&redirect_uri={}", form_encode(redir)));
                    }
                    Ok(AdapterAuthStart {
                        response: DeviceAuthStartResponse {
                            account_id: account.id.clone(),
                            auth_method: SubscriptionAuthMethod::OauthPkce,
                            verification_uri: None,
                            user_code: None,
                            authorize_url: Some(full_url),
                            state: state.to_string(),
                            expires_in_secs: 600,
                            poll_interval_secs: None,
                        },
                        challenge: PendingChallengeExtra {
                            state: state.to_string(),
                            code_verifier: code_verifier.to_string(),
                            redirect_uri: account.adapter_config.get("redirectUri").cloned(),
                            expires_at_secs: now_secs + 600.0,
                            ..PendingChallengeExtra::default()
                        },
                    })
                }
                SubscriptionAuthMethod::DeviceAuth => {
                    let device_url = account
                        .device_auth_url
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            AdapterError::Config("deviceAuthUrl is required for device_auth".into())
                        })?;
                    let scope_str = account
                        .scopes
                        .as_ref()
                        .map(|v| v.join(" "))
                        .unwrap_or_else(|| "openid profile offline_access".to_string());
                    let form = format!(
                        "client_id={}&scope={}",
                        form_encode(&client_id),
                        form_encode(&scope_str)
                    );
                    let resp = adapter_http(
                        Method::POST,
                        device_url,
                        &[(
                            "content-type".to_string(),
                            "application/x-www-form-urlencoded".to_string(),
                        )],
                        Some(form.into_bytes()),
                        ADAPTER_HTTP_TIMEOUT,
                    )
                    .await?;
                    ensure_success_status(resp.status, &resp.headers, &resp.body)?;
                    let val: serde_json::Value = serde_json::from_slice(&resp.body)
                        .map_err(|e| AdapterError::InvalidResponse(format!("invalid JSON: {e}")))?;
                    let device_code = val
                        .get("device_code")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AdapterError::InvalidResponse(
                                "device_auth response missing device_code".into(),
                            )
                        })?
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
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(600);
                    let interval = val.get("interval").and_then(serde_json::Value::as_u64);
                    Ok(AdapterAuthStart {
                        response: DeviceAuthStartResponse {
                            account_id: account.id.clone(),
                            auth_method: SubscriptionAuthMethod::DeviceAuth,
                            verification_uri,
                            user_code: user_code.clone(),
                            authorize_url: None,
                            state: state.to_string(),
                            expires_in_secs: expires_in,
                            poll_interval_secs: interval,
                        },
                        challenge: PendingChallengeExtra {
                            state: state.to_string(),
                            code_verifier: code_verifier.to_string(),
                            device_code: Some(device_code),
                            user_code,
                            poll_interval_secs: interval,
                            expires_at_secs: now_secs + expires_in as f64,
                            ..PendingChallengeExtra::default()
                        },
                    })
                }
            }
        })
    }

    fn complete_auth<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        challenge: Option<&'a PendingChallengeExtra>,
        input: &'a AdapterCompleteInput,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<AuthCompletion, AdapterError>> {
        Box::pin(async move {
            validate_pending_challenge(challenge, input, now_secs)?;
            if let Some(direct_token) = input
                .direct_access_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                return Ok(AuthCompletion::Completed {
                    tokens: Box::new(SubscriptionTokenSet {
                        access_token: direct_token.to_string(),
                        refresh_token: input.direct_refresh_token.clone(),
                        ..SubscriptionTokenSet::default()
                    }),
                    expires_in_secs: input.direct_expires_in_secs,
                    account_identity: input.account_identity.clone(),
                    plan_type: input.plan_type.clone(),
                    adapter_config_updates: BTreeMap::new(),
                });
            }
            let token_url = account
                .oauth_token_url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    AdapterError::Config("oauthTokenUrl is required to exchange code".into())
                })?;
            let client_id = resolve_client_id(account, "qioqio-cli");
            let form = match account.auth_method {
                SubscriptionAuthMethod::OauthPkce => {
                    let code = input
                        .code
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            AdapterError::BadRequest("authorization code is required".into())
                        })?;
                    let verifier = input
                        .code_verifier_override
                        .as_deref()
                        .or_else(|| challenge.map(|c| c.code_verifier.as_str()))
                        .unwrap_or("");
                    if verifier.is_empty() {
                        return Err(AdapterError::AuthRejected(
                            "missing PKCE code_verifier".into(),
                        ));
                    }
                    let mut body = format!(
                        "grant_type=authorization_code&client_id={}&code={}&code_verifier={}",
                        form_encode(&client_id),
                        form_encode(code),
                        form_encode(verifier),
                    );
                    if let Some(redir) = input
                        .redirect_uri
                        .as_deref()
                        .or_else(|| challenge.and_then(|c| c.redirect_uri.as_deref()))
                    {
                        body.push_str(&format!("&redirect_uri={}", form_encode(redir)));
                    }
                    body
                }
                SubscriptionAuthMethod::DeviceAuth => {
                    let dev_code = input
                        .device_code
                        .as_deref()
                        .or_else(|| challenge.and_then(|c| c.device_code.as_deref()))
                        .ok_or_else(|| AdapterError::BadRequest("deviceCode is required".into()))?;
                    format!(
                        "grant_type=urn:ietf:params:oauth:grant-type:device_code&client_id={}&device_code={}",
                        form_encode(&client_id),
                        form_encode(dev_code),
                    )
                }
            };
            let resp = adapter_http(
                Method::POST,
                token_url,
                &[(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            parse_oauth_token_exchange_response(&resp, input)
        })
    }

    fn refresh_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        _now_secs: f64,
    ) -> BoxFuture<'a, Result<RefreshOutcome, AdapterError>> {
        Box::pin(async move {
            let token_url = account
                .oauth_token_url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    AdapterError::Config("oauthTokenUrl is required for refresh".into())
                })?;
            let Some(ref refresh_tok) = tokens.refresh_token else {
                return Ok(RefreshOutcome::ReauthRequired {
                    reason: "no refresh token available; re-authentication required".into(),
                });
            };
            let client_id = resolve_client_id(account, "qioqio-cli");
            let form = format!(
                "grant_type=refresh_token&client_id={}&refresh_token={}",
                form_encode(&client_id),
                form_encode(refresh_tok),
            );
            let resp = adapter_http(
                Method::POST,
                token_url,
                &[(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            parse_oauth_refresh_response(&resp, tokens)
        })
    }

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        _tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>> {
        Box::pin(async move {
            let _ = account;
            Err(AdapterError::Unavailable(
                "generic_oauth adapter does not implement vendor model discovery".into(),
            ))
        })
    }

    fn query_quota<'a>(
        &'a self,
        _account: &'a SubscriptionAccount,
        _tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<SubscriptionQuota, AdapterError>> {
        Box::pin(async move {
            Ok(SubscriptionQuota {
                source: "unavailable".to_string(),
                updated_at: Some(now_secs * 1000.0),
                known: false,
                ..SubscriptionQuota::default()
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct AdapterHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Bytes,
}

pub async fn adapter_http(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<AdapterHttpResponse, AdapterError> {
    match http_request_with_headers(method, url, headers, body, timeout).await {
        Ok((status, headers, body)) => Ok(AdapterHttpResponse {
            status,
            headers,
            body,
        }),
        Err(raw) => Err(classify_transport_error(&raw)),
    }
}

#[must_use]
pub fn classify_transport_error(raw: &str) -> AdapterError {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("tls")
        || lower.contains("certificate")
        || lower.contains("handshake")
        || lower.contains("invalid peer")
        || lower.contains("unknown issuer")
        || lower.contains("wrong version")
    {
        return AdapterError::TlsError(raw.to_string());
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return AdapterError::Timeout(raw.to_string());
    }
    if lower.contains("dns")
        || lower.contains("failed to lookup address")
        || lower.contains("nodename nor servname")
        || lower.contains("name or service not known")
        || lower.contains("no such host")
    {
        return AdapterError::DnsFailed(raw.to_string());
    }
    if lower.contains("invalid url")
        || lower.contains("unsupported")
        || lower.contains("missing host")
    {
        return AdapterError::Config(raw.to_string());
    }
    AdapterError::Unavailable(raw.to_string())
}

pub fn ensure_success_status(
    status: u16,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> Result<(), AdapterError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let retry_after = headers
        .get("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let detail = extract_error_summary(body, status);
    match status {
        400 => Err(AdapterError::BadRequest(detail)),
        401 => Err(AdapterError::Unauthorized(detail)),
        403 => Err(AdapterError::Forbidden(detail)),
        429 => Err(AdapterError::RateLimited {
            retry_after_secs: retry_after,
            detail,
        }),
        500..=599 => Err(AdapterError::ServerError { status, detail }),
        _ => Err(AdapterError::InvalidResponse(format!(
            "unexpected HTTP {status}: {detail}"
        ))),
    }
}

#[must_use]
pub fn extract_error_summary(body: &[u8], status: u16) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) {
        let err_code = val
            .get("error")
            .and_then(|e| {
                e.as_str().or_else(|| {
                    e.get("code")
                        .and_then(|c| c.as_str())
                        .or_else(|| e.get("type").and_then(|t| t.as_str()))
                })
            })
            .unwrap_or("");
        let msg = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| val.get("message").and_then(|v| v.as_str()))
            .or_else(|| {
                val.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
            })
            .or_else(|| val.get("detail").and_then(|d| d.as_str()))
            .unwrap_or("");
        let combined = format!("{err_code} {msg}").trim().to_string();
        if !combined.is_empty() {
            return combined.chars().take(240).collect();
        }
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        trimmed.chars().take(180).collect()
    }
}

#[must_use]
pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize())
}

pub fn validate_pending_challenge(
    challenge: Option<&PendingChallengeExtra>,
    input: &AdapterCompleteInput,
    now_secs: f64,
) -> Result<(), AdapterError> {
    if let Some(chal) = challenge {
        if chal.expires_at_secs <= now_secs {
            return Err(AdapterError::AuthRejected(
                "pending auth challenge expired; restart auth flow".into(),
            ));
        }
        if let Some(ref provided_state) = input.state
            && provided_state != &chal.state
        {
            return Err(AdapterError::AuthRejected(
                "oauth state mismatch (CSRF guard)".into(),
            ));
        }
        if let Some(ref override_verifier) = input.code_verifier_override
            && !override_verifier.is_empty()
            && override_verifier != &chal.code_verifier
        {
            return Err(AdapterError::AuthRejected(
                "PKCE code_verifier mismatch".into(),
            ));
        }
    }
    Ok(())
}

#[must_use]
pub fn resolve_client_id(account: &SubscriptionAccount, fallback: &str) -> String {
    account
        .adapter_config
        .get("clientId")
        .or(account.client_id.as_ref())
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

#[must_use]
pub fn extract_oauth_error_code(body: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    val.get("error")
        .and_then(|e| {
            e.as_str().map(ToOwned::to_owned).or_else(|| {
                e.get("code")
                    .and_then(|c| c.as_str())
                    .map(ToOwned::to_owned)
            })
        })
        .or_else(|| {
            val.get("code")
                .and_then(|c| c.as_str())
                .map(ToOwned::to_owned)
        })
        .map(|s| s.to_ascii_lowercase())
}

#[must_use]
pub fn is_permanent_grant_failure(status: u16, oauth_code: Option<&str>) -> bool {
    if let Some(code) = oauth_code
        && matches!(
            code,
            "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused"
                | "token_revoked"
                | "access_denied"
                | "invalid_client"
        )
    {
        return true;
    }
    status == 400 || status == 401 || status == 403
}

pub fn parse_oauth_token_exchange_response(
    resp: &AdapterHttpResponse,
    input: &AdapterCompleteInput,
) -> Result<AuthCompletion, AdapterError> {
    let oauth_code = extract_oauth_error_code(&resp.body);
    if !(200..300).contains(&resp.status) {
        if let Some(ref code) = oauth_code {
            match code.as_str() {
                "authorization_pending" => {
                    return Ok(AuthCompletion::Pending {
                        poll_interval_secs: 5,
                    });
                }
                "slow_down" => {
                    return Ok(AuthCompletion::SlowDown {
                        poll_interval_secs: 10,
                    });
                }
                "expired_token" => {
                    return Ok(AuthCompletion::Expired {
                        reason: "device authorization code expired".into(),
                    });
                }
                "access_denied" => {
                    return Ok(AuthCompletion::Denied {
                        reason: "authorization denied by user or provider".into(),
                    });
                }
                "invalid_grant" => {
                    return Err(AdapterError::InvalidGrant(extract_error_summary(
                        &resp.body,
                        resp.status,
                    )));
                }
                _ => {}
            }
        }
        ensure_success_status(resp.status, &resp.headers, &resp.body)?;
    }

    let val: serde_json::Value = serde_json::from_slice(&resp.body)
        .map_err(|e| AdapterError::InvalidResponse(format!("invalid token JSON: {e}")))?;

    if let Some(code) = val.get("error").and_then(|v| v.as_str()) {
        return match code {
            "authorization_pending" => Ok(AuthCompletion::Pending {
                poll_interval_secs: 5,
            }),
            "slow_down" => Ok(AuthCompletion::SlowDown {
                poll_interval_secs: 10,
            }),
            "expired_token" => Ok(AuthCompletion::Expired {
                reason: "device authorization code expired".into(),
            }),
            "access_denied" => Ok(AuthCompletion::Denied {
                reason: "authorization denied by user or provider".into(),
            }),
            "invalid_grant" => Err(AdapterError::InvalidGrant(extract_error_summary(
                &resp.body,
                resp.status,
            ))),
            other => Err(AdapterError::AuthRejected(format!(
                "token endpoint error '{other}'"
            ))),
        };
    }

    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AdapterError::InvalidResponse("token response missing access_token".into()))?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let id_token = val
        .get("id_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let expires_in_secs = val.get("expires_in").and_then(serde_json::Value::as_u64);

    Ok(AuthCompletion::Completed {
        tokens: Box::new(SubscriptionTokenSet {
            access_token,
            refresh_token,
            id_token,
            ..SubscriptionTokenSet::default()
        }),
        expires_in_secs,
        account_identity: input.account_identity.clone(),
        plan_type: input.plan_type.clone(),
        adapter_config_updates: BTreeMap::new(),
    })
}

pub fn parse_oauth_refresh_response(
    resp: &AdapterHttpResponse,
    previous: &SubscriptionTokenSet,
) -> Result<RefreshOutcome, AdapterError> {
    let oauth_code = extract_oauth_error_code(&resp.body);
    if !(200..300).contains(&resp.status) {
        if let Some(ref code) = oauth_code {
            if matches!(code.as_str(), "token_revoked" | "access_denied") {
                return Ok(RefreshOutcome::Revoked {
                    reason: format!("authorization revoked ({code})"),
                });
            }
            if is_permanent_grant_failure(resp.status, Some(code.as_str())) {
                return Ok(RefreshOutcome::ReauthRequired {
                    reason: format!("token refresh rejected ({code}); re-authentication required"),
                });
            }
        }
        if matches!(resp.status, 400 | 401 | 403) {
            return Ok(RefreshOutcome::ReauthRequired {
                reason: format!(
                    "token refresh rejected (HTTP {}); re-authentication required",
                    resp.status
                ),
            });
        }
        ensure_success_status(resp.status, &resp.headers, &resp.body)?;
    }

    let val: serde_json::Value = serde_json::from_slice(&resp.body)
        .map_err(|e| AdapterError::InvalidResponse(format!("invalid refresh JSON: {e}")))?;
    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AdapterError::InvalidResponse("refresh response missing access_token".into())
        })?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| previous.refresh_token.clone());
    let id_token = val
        .get("id_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| previous.id_token.clone());
    let expires_in_secs = val.get("expires_in").and_then(serde_json::Value::as_u64);

    Ok(RefreshOutcome::Refreshed {
        tokens: Box::new(SubscriptionTokenSet {
            access_token,
            refresh_token,
            id_token,
            issued_client_id: previous.issued_client_id.clone(),
            host_id: previous.host_id.clone(),
            ..SubscriptionTokenSet::default()
        }),
        expires_in_secs,
        account_identity: None,
        plan_type: None,
    })
}

/// 解码 JWT Payload 为 JSON Value（不校验签名；绝不暴露原始 Token）。
#[must_use]
pub fn decode_jwt_claims(token: &str) -> Option<serde_json::Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// 解析常见 ISO-8601 / RFC 3339 时间戳或纯日期 `YYYY-MM-DD` 为 Unix 秒（UTC）。
#[must_use]
pub fn parse_rfc3339_unix_secs(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (date_part, time_and_tz) = match trimmed.split_once(['T', 't']) {
        Some((d, t)) => (d, Some(t)),
        None => (trimmed, None),
    };
    let mut dparts = date_part.split('-');
    let year: i64 = dparts.next()?.parse().ok()?;
    let month: u32 = dparts.next()?.parse().ok()?;
    let day: u32 = dparts.next()?.parse().ok()?;
    if dparts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = qioqio_platform::process::days_from_civil(year, month, day)
        - qioqio_platform::process::days_from_civil(1970, 1, 1);

    let Some(rest) = time_and_tz else {
        return Some((days * 86_400) as f64);
    };
    let (clock_part, tz_offset_secs) = if let Some(stripped) = rest.strip_suffix('Z') {
        (stripped, 0i64)
    } else if let Some(stripped) = rest.strip_suffix('z') {
        (stripped, 0i64)
    } else if let Some(pos) = rest.rfind(['+', '-']) {
        let sign = if &rest[pos..=pos] == "+" { 1i64 } else { -1i64 };
        let offset_str = &rest[pos + 1..];
        let (oh, om) = match offset_str.split_once(':') {
            Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
            None if offset_str.len() == 4 => (
                offset_str[..2].parse::<i64>().ok()?,
                offset_str[2..].parse::<i64>().ok()?,
            ),
            _ => return None,
        };
        (&rest[..pos], sign * (oh * 3600 + om * 60))
    } else {
        (rest, 0i64)
    };
    let clock_main = clock_part.split('.').next().unwrap_or(clock_part);
    let mut cparts = clock_main.split(':');
    let hour: i64 = cparts.next()?.parse().ok()?;
    let minute: i64 = cparts.next()?.parse().ok()?;
    let second: i64 = cparts.next()?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let epoch = days * 86_400 + hour * 3_600 + minute * 60 + second - tz_offset_secs;
    Some(epoch as f64)
}

#[must_use]
pub fn dedupe_models(models: Vec<SubscriptionModelRecord>) -> Vec<SubscriptionModelRecord> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for m in models {
        let trimmed = m.id.trim().to_string();
        if trimmed.is_empty() || !seen.insert(trimmed.clone()) {
            continue;
        }
        let mut rec = m;
        rec.id = trimmed;
        out.push(rec);
    }
    out
}

#[must_use]
pub fn form_encode(raw: &str) -> String {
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
