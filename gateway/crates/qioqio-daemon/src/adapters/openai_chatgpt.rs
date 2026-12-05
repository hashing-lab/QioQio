//! OpenAI ChatGPT / Codex 订阅适配器（参考 Magpie `signin.go` / `codex_device_signin.go` /
//! `account.go` / `codex_models.go` / `subscription_usage.go` 原生 Rust 重写，MIT License）。
//!
//! 特点：
//! - 同时支持官方 OAuth 2.0 PKCE S256 与 Codex Device Auth（无硬编码 Client Secret）；
//! - 支持 Refresh Token 轮转与永久性拒绝（`invalid_grant` / `refresh_token_reused` 等）分类；
//! - 支持 `/models?client_version=...` 模型发现与 `/wham/usage`（5h/7d 窗口与独立 credits）额度查询，
//!   绝不把百分比与 credits 混算。

use std::collections::BTreeMap;

use http::Method;
use qioqio_contract::{
    DeviceAuthStartResponse, SubscriptionAccount, SubscriptionAdapterDescriptor,
    SubscriptionAdapterFieldSchema, SubscriptionAuthMethod, SubscriptionModelRecord,
    SubscriptionQuota, SubscriptionQuotaWindow,
};
use serde_json::Value;

use super::{
    ADAPTER_HTTP_TIMEOUT, AdapterAuthStart, AdapterCompleteInput, AdapterError, AuthCompletion,
    BoxFuture, PendingChallengeExtra, RefreshOutcome, SubscriptionAdapter, SubscriptionTokenSet,
    adapter_http, decode_jwt_claims, dedupe_models, ensure_success_status, form_encode,
    parse_oauth_refresh_response, parse_oauth_token_exchange_response, pkce_s256_challenge,
    resolve_client_id, validate_pending_challenge,
};

pub const ADAPTER_ID: &str = "openai_chatgpt";
const DEFAULT_CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const DEFAULT_BACKEND_BASE: &str = "https://chatgpt.com/backend-api/codex";
const DEFAULT_CODEX_VERSION: &str = "0.169.1";
const DEFAULT_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
const DEFAULT_SCOPES: &str =
    "openid profile email offline_access api.connectors.read api.connectors.invoke";

pub struct OpenAiChatGptAdapter;

fn issuer_base(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("issuerUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ISSUER.to_string())
}

fn backend_base(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("backendBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BACKEND_BASE.to_string())
}

fn client_version(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("clientVersion")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_VERSION.to_string())
}

fn codex_headers(ver: &str, account_id: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("originator".to_string(), "codex_cli_rs".to_string()),
        ("user-agent".to_string(), format!("codex_cli_rs/{ver}")),
        ("version".to_string(), ver.to_string()),
    ];
    if let Some(aid) = account_id.filter(|s| !s.trim().is_empty()) {
        headers.push(("chatgpt-account-id".to_string(), aid.to_string()));
    }
    headers
}

fn extract_jwt_identity_plan(
    tokens: &SubscriptionTokenSet,
) -> (Option<String>, Option<String>, Option<String>) {
    for tok in [&tokens.id_token, &Some(tokens.access_token.clone())]
        .into_iter()
        .flatten()
    {
        if let Some(claims) = decode_jwt_claims(tok) {
            let email = claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let sub = claims
                .get("sub")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let auth_obj = claims.get("https://api.openai.com/auth");
            let plan = auth_obj
                .and_then(|a| a.get("chatgpt_plan_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let account_id = auth_obj
                .and_then(|a| a.get("chatgpt_account_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let ident = email.or(sub);
            if ident.is_some() || plan.is_some() || account_id.is_some() {
                return (ident, plan, account_id);
            }
        }
    }
    (None, None, None)
}

fn format_window_name(seconds: i64) -> (String, Option<String>) {
    if seconds > 0 && seconds % 86_400 == 0 {
        let days = seconds / 86_400;
        return (format!("{days} days"), Some(format!("{days}d")));
    }
    if seconds > 0 && seconds % 3_600 == 0 {
        let hours = seconds / 3_600;
        return (format!("{hours} hours"), Some(format!("{hours}h")));
    }
    ("Allowance".to_string(), None)
}

impl SubscriptionAdapter for OpenAiChatGptAdapter {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor {
        SubscriptionAdapterDescriptor {
            adapter_id: ADAPTER_ID.to_string(),
            provider_id: "openai".to_string(),
            display_name: "OpenAI ChatGPT / Codex".to_string(),
            auth_methods: vec![
                SubscriptionAuthMethod::OauthPkce,
                SubscriptionAuthMethod::DeviceAuth,
            ],
            supports_model_discovery: true,
            supports_quota_query: true,
            supports_token_refresh: true,
            config_schema: vec![
                SubscriptionAdapterFieldSchema {
                    key: "clientId".to_string(),
                    label: "OAuth Client ID".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_CODEX_CLIENT_ID.to_string()),
                    placeholder: Some(DEFAULT_CODEX_CLIENT_ID.to_string()),
                    description: Some("Codex CLI 公开 OAuth Client ID（非密钥）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "issuerUrl".to_string(),
                    label: "OAuth Issuer URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_ISSUER.to_string()),
                    placeholder: Some(DEFAULT_ISSUER.to_string()),
                    description: Some("OpenAI 认证服务器基址".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "backendBaseUrl".to_string(),
                    label: "Codex Backend Base URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_BACKEND_BASE.to_string()),
                    placeholder: Some(DEFAULT_BACKEND_BASE.to_string()),
                    description: Some("ChatGPT Codex 后端根路径（.../backend-api/codex）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "clientVersion".to_string(),
                    label: "Client Version".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_CODEX_VERSION.to_string()),
                    placeholder: Some(DEFAULT_CODEX_VERSION.to_string()),
                    description: Some("用于模型列表查询的 Codex 客户端版本号".to_string()),
                },
            ],
            notes: Some(
                "支持 OAuth 2.0 PKCE 与 ChatGPT Device Auth、Refresh Token 轮转、/models 列表发现与 /wham/usage 多窗口额度查询。"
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
            let issuer = issuer_base(account);
            let client_id = resolve_client_id(account, DEFAULT_CODEX_CLIENT_ID);
            let challenge = pkce_s256_challenge(code_verifier);
            match account.auth_method {
                SubscriptionAuthMethod::OauthPkce => {
                    let auth_base = account
                        .oauth_authorize_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{issuer}/oauth/authorize"));
                    let redirect_uri = account
                        .adapter_config
                        .get("redirectUri")
                        .map(String::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(DEFAULT_REDIRECT_URI)
                        .to_string();
                    let scope_str = account
                        .scopes
                        .as_ref()
                        .map(|v| v.join(" "))
                        .unwrap_or_else(|| DEFAULT_SCOPES.to_string());
                    let sep = if auth_base.contains('?') { '&' } else { '?' };
                    let full_url = format!(
                        "{auth_base}{sep}response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={challenge}&code_challenge_method=S256&id_token_add_organizations=true&codex_cli_simplified_flow=true&state={state}&originator=codex_cli_rs",
                        form_encode(&client_id),
                        form_encode(&redirect_uri),
                        form_encode(&scope_str),
                    );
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
                            redirect_uri: Some(redirect_uri),
                            expires_at_secs: now_secs + 600.0,
                            ..PendingChallengeExtra::default()
                        },
                    })
                }
                SubscriptionAuthMethod::DeviceAuth => {
                    let device_url = account
                        .device_auth_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{issuer}/api/accounts/deviceauth/usercode"));
                    let ver = client_version(account);
                    let use_codex_deviceauth = device_url.contains("/deviceauth/usercode");
                    let resp = if use_codex_deviceauth {
                        let mut headers = codex_headers(&ver, None);
                        headers.push(("content-type".to_string(), "application/json".to_string()));
                        let body = serde_json::json!({ "client_id": client_id })
                            .to_string()
                            .into_bytes();
                        adapter_http(
                            Method::POST,
                            &device_url,
                            &headers,
                            Some(body),
                            ADAPTER_HTTP_TIMEOUT,
                        )
                        .await?
                    } else {
                        let scope_str = account
                            .scopes
                            .as_ref()
                            .map(|v| v.join(" "))
                            .unwrap_or_else(|| DEFAULT_SCOPES.to_string());
                        let form = format!(
                            "client_id={}&scope={}",
                            form_encode(&client_id),
                            form_encode(&scope_str)
                        );
                        adapter_http(
                            Method::POST,
                            &device_url,
                            &[(
                                "content-type".to_string(),
                                "application/x-www-form-urlencoded".to_string(),
                            )],
                            Some(form.into_bytes()),
                            ADAPTER_HTTP_TIMEOUT,
                        )
                        .await?
                    };
                    ensure_success_status(resp.status, &resp.headers, &resp.body)?;
                    let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
                        AdapterError::InvalidResponse(format!("invalid device JSON: {e}"))
                    })?;

                    let is_codex_payload = val.get("device_auth_id").is_some();
                    let device_code = val
                        .get("device_auth_id")
                        .or_else(|| val.get("device_code"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AdapterError::InvalidResponse(
                                "Codex device auth missing device_auth_id/device_code".into(),
                            )
                        })?
                        .to_string();
                    let user_code = val
                        .get("user_code")
                        .or_else(|| val.get("usercode"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    let verification_uri = val
                        .get("verification_uri_complete")
                        .or_else(|| val.get("verification_uri"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{issuer}/codex/device"));
                    let interval = val
                        .get("interval")
                        .and_then(|v| {
                            v.as_u64()
                                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                        })
                        .unwrap_or(5)
                        .max(1);
                    let expires_in = val.get("expires_in").and_then(Value::as_u64).unwrap_or(900);

                    Ok(AdapterAuthStart {
                        response: DeviceAuthStartResponse {
                            account_id: account.id.clone(),
                            auth_method: SubscriptionAuthMethod::DeviceAuth,
                            verification_uri: Some(verification_uri),
                            user_code: user_code.clone(),
                            authorize_url: None,
                            state: state.to_string(),
                            expires_in_secs: expires_in,
                            poll_interval_secs: Some(interval),
                        },
                        challenge: PendingChallengeExtra {
                            state: state.to_string(),
                            code_verifier: code_verifier.to_string(),
                            device_code: Some(device_code),
                            user_code: if is_codex_payload { user_code } else { None },
                            redirect_uri: Some(format!("{issuer}/deviceauth/callback")),
                            poll_interval_secs: Some(interval),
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
            if let Some(direct) = input
                .direct_access_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let mut tokens = SubscriptionTokenSet {
                    access_token: direct.to_string(),
                    refresh_token: input.direct_refresh_token.clone(),
                    ..SubscriptionTokenSet::default()
                };
                let (ident, plan, account_id) = extract_jwt_identity_plan(&tokens);
                let mut updates = BTreeMap::new();
                if let Some(aid) = account_id {
                    updates.insert("chatgptAccountId".to_string(), aid);
                }
                tokens.id_token = None;
                return Ok(AuthCompletion::Completed {
                    tokens: Box::new(tokens),
                    expires_in_secs: input.direct_expires_in_secs,
                    account_identity: input.account_identity.clone().or(ident),
                    plan_type: input.plan_type.clone().or(plan),
                    adapter_config_updates: updates,
                });
            }

            let issuer = issuer_base(account);
            let token_url = account
                .oauth_token_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{issuer}/oauth/token"));
            let client_id = resolve_client_id(account, DEFAULT_CODEX_CLIENT_ID);
            let ver = client_version(account);

            let (code, verifier, redirect_uri, standard_device_code) = match account.auth_method {
                SubscriptionAuthMethod::OauthPkce => {
                    let code = input
                        .code
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            AdapterError::BadRequest("authorization code is required".into())
                        })?
                        .to_string();
                    let verifier = input
                        .code_verifier_override
                        .as_deref()
                        .or_else(|| challenge.map(|c| c.code_verifier.as_str()))
                        .unwrap_or("")
                        .to_string();
                    if verifier.is_empty() {
                        return Err(AdapterError::AuthRejected(
                            "missing PKCE code_verifier".into(),
                        ));
                    }
                    let redir = input
                        .redirect_uri
                        .clone()
                        .or_else(|| challenge.and_then(|c| c.redirect_uri.clone()))
                        .unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_string());
                    (Some(code), Some(verifier), Some(redir), None)
                }
                SubscriptionAuthMethod::DeviceAuth => {
                    let dev_id = input
                        .device_code
                        .as_deref()
                        .or_else(|| challenge.and_then(|c| c.device_code.as_deref()))
                        .ok_or_else(|| AdapterError::BadRequest("deviceCode is required".into()))?;
                    if let Some(ucode) = challenge.and_then(|c| c.user_code.as_deref()) {
                        // Codex 两段式 Device Auth: 先轮询 /api/accounts/deviceauth/token
                        let mut headers = codex_headers(&ver, None);
                        headers.push(("content-type".to_string(), "application/json".to_string()));
                        let poll_body = serde_json::json!({
                            "device_auth_id": dev_id,
                            "user_code": ucode,
                        })
                        .to_string()
                        .into_bytes();
                        let poll_resp = adapter_http(
                            Method::POST,
                            &format!("{issuer}/api/accounts/deviceauth/token"),
                            &headers,
                            Some(poll_body),
                            ADAPTER_HTTP_TIMEOUT,
                        )
                        .await?;
                        if poll_resp.status == 403 || poll_resp.status == 404 {
                            return Ok(AuthCompletion::Pending {
                                poll_interval_secs: challenge
                                    .and_then(|c| c.poll_interval_secs)
                                    .unwrap_or(5),
                            });
                        }
                        ensure_success_status(
                            poll_resp.status,
                            &poll_resp.headers,
                            &poll_resp.body,
                        )?;
                        let pval: Value = serde_json::from_slice(&poll_resp.body).map_err(|e| {
                            AdapterError::InvalidResponse(format!(
                                "invalid deviceauth poll JSON: {e}"
                            ))
                        })?;
                        let auth_code = pval
                            .get("authorization_code")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                AdapterError::InvalidResponse(
                                    "deviceauth poll missing authorization_code".into(),
                                )
                            })?
                            .to_string();
                        let cv = pval
                            .get("code_verifier")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                AdapterError::InvalidResponse(
                                    "deviceauth poll missing code_verifier".into(),
                                )
                            })?
                            .to_string();
                        (
                            Some(auth_code),
                            Some(cv),
                            Some(format!("{issuer}/deviceauth/callback")),
                            None,
                        )
                    } else {
                        (None, None, None, Some(dev_id.to_string()))
                    }
                }
            };

            let form = if let Some(dev_code) = standard_device_code {
                format!(
                    "grant_type=urn:ietf:params:oauth:grant-type:device_code&client_id={}&device_code={}",
                    form_encode(&client_id),
                    form_encode(&dev_code),
                )
            } else {
                format!(
                    "grant_type=authorization_code&client_id={}&code={}&code_verifier={}&redirect_uri={}",
                    form_encode(&client_id),
                    form_encode(code.as_deref().unwrap_or("")),
                    form_encode(verifier.as_deref().unwrap_or("")),
                    form_encode(redirect_uri.as_deref().unwrap_or(DEFAULT_REDIRECT_URI)),
                )
            };

            let mut headers = codex_headers(&ver, None);
            headers.push((
                "content-type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
            let resp = adapter_http(
                Method::POST,
                &token_url,
                &headers,
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            let completion = parse_oauth_token_exchange_response(&resp, input)?;
            match completion {
                AuthCompletion::Completed {
                    tokens,
                    expires_in_secs,
                    account_identity,
                    plan_type,
                    mut adapter_config_updates,
                } => {
                    let (jwt_ident, jwt_plan, account_id) = extract_jwt_identity_plan(&tokens);
                    if let Some(aid) = account_id {
                        adapter_config_updates.insert("chatgptAccountId".to_string(), aid);
                    }
                    Ok(AuthCompletion::Completed {
                        tokens,
                        expires_in_secs,
                        account_identity: account_identity.or(jwt_ident),
                        plan_type: plan_type.or(jwt_plan),
                        adapter_config_updates,
                    })
                }
                other => Ok(other),
            }
        })
    }

    fn refresh_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        _now_secs: f64,
    ) -> BoxFuture<'a, Result<RefreshOutcome, AdapterError>> {
        Box::pin(async move {
            let Some(ref refresh_tok) = tokens.refresh_token else {
                return Ok(RefreshOutcome::ReauthRequired {
                    reason: "no refresh token available; re-authentication required".into(),
                });
            };
            let issuer = issuer_base(account);
            let token_url = account
                .oauth_token_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{issuer}/oauth/token"));
            let client_id = resolve_client_id(account, DEFAULT_CODEX_CLIENT_ID);
            let ver = client_version(account);
            let mut headers = codex_headers(&ver, None);
            headers.push(("content-type".to_string(), "application/json".to_string()));
            let payload = serde_json::json!({
                "client_id": client_id,
                "grant_type": "refresh_token",
                "refresh_token": refresh_tok,
                "refresh_reason": "proactive_expiry",
            })
            .to_string()
            .into_bytes();

            let resp = adapter_http(
                Method::POST,
                &token_url,
                &headers,
                Some(payload),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            match parse_oauth_refresh_response(&resp, tokens)? {
                RefreshOutcome::Refreshed {
                    tokens: new_tokens,
                    expires_in_secs,
                    account_identity,
                    plan_type,
                } => {
                    let (jwt_ident, jwt_plan, _) = extract_jwt_identity_plan(&new_tokens);
                    Ok(RefreshOutcome::Refreshed {
                        tokens: new_tokens,
                        expires_in_secs,
                        account_identity: account_identity.or(jwt_ident),
                        plan_type: plan_type.or(jwt_plan),
                    })
                }
                other => Ok(other),
            }
        })
    }

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>> {
        Box::pin(async move {
            let base = backend_base(account);
            let ver = client_version(account);
            let account_id = account
                .adapter_config
                .get("chatgptAccountId")
                .map(String::as_str);
            let mut headers = codex_headers(&ver, account_id);
            headers.push((
                "authorization".to_string(),
                format!("Bearer {}", tokens.access_token),
            ));
            let url = format!("{base}/models?client_version={}", form_encode(&ver));
            let resp =
                adapter_http(Method::GET, &url, &headers, None, ADAPTER_HTTP_TIMEOUT).await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;

            let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
                AdapterError::InvalidResponse(format!("invalid Codex models JSON: {e}"))
            })?;
            let items = val.get("models").and_then(Value::as_array).ok_or_else(|| {
                AdapterError::InvalidResponse("Codex models response missing models array".into())
            })?;

            let mut indexed: Vec<(i64, SubscriptionModelRecord)> = Vec::new();
            for (idx, item) in items.iter().enumerate() {
                let Some(slug) = item
                    .get("slug")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if item.get("visibility").and_then(Value::as_str) == Some("hide") {
                    continue;
                }
                let priority = item
                    .get("priority")
                    .and_then(Value::as_i64)
                    .unwrap_or(idx as i64);
                let display_name = item
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let context_window = item
                    .get("max_context_window")
                    .or_else(|| item.get("context_window"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0);
                let supports_vision = item
                    .get("input_modalities")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().any(|v| v.as_str() == Some("image")));
                indexed.push((
                    priority,
                    SubscriptionModelRecord {
                        id: slug.to_string(),
                        display_name,
                        source: "provider_discovered".to_string(),
                        context_window,
                        supports_vision,
                        supports_tools: None,
                        supported_apis: vec!["responses".to_string()],
                        available: true,
                        aliases: Vec::new(),
                    },
                ));
            }
            indexed.sort_by_key(|(prio, _)| *prio);
            Ok(dedupe_models(indexed.into_iter().map(|(_, m)| m).collect()))
        })
    }

    fn query_quota<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<SubscriptionQuota, AdapterError>> {
        Box::pin(async move {
            let base = backend_base(account);
            let root = base.strip_suffix("/codex").unwrap_or(&base);
            let ver = client_version(account);
            let account_id = account
                .adapter_config
                .get("chatgptAccountId")
                .map(String::as_str);
            let mut headers = codex_headers(&ver, account_id);
            headers.push((
                "authorization".to_string(),
                format!("Bearer {}", tokens.access_token),
            ));
            let resp = adapter_http(
                Method::GET,
                &format!("{root}/wham/usage"),
                &headers,
                None,
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;

            let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
                AdapterError::InvalidResponse(format!("invalid Codex usage JSON: {e}"))
            })?;

            let plan_type = val
                .get("plan_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let mut windows = Vec::new();
            if let Some(rl) = val.get("rate_limit").and_then(Value::as_object) {
                for key in ["primary_window", "secondary_window"] {
                    let Some(w) = rl.get(key).and_then(Value::as_object) else {
                        continue;
                    };
                    let Some(used_pct) = w.get("used_percent").and_then(Value::as_f64) else {
                        continue;
                    };
                    let used_clamped = used_pct.clamp(0.0, 100.0);
                    let rem_pct = (100.0 - used_clamped).max(0.0);
                    let span_secs = w
                        .get("limit_window_seconds")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let (name, period) = format_window_name(span_secs);
                    let reset_at = w
                        .get("reset_at")
                        .and_then(Value::as_f64)
                        .filter(|n| *n > 0.0)
                        .or_else(|| {
                            w.get("reset_after_seconds")
                                .and_then(Value::as_f64)
                                .filter(|n| *n > 0.0)
                                .map(|after| now_secs + after)
                        });
                    windows.push(SubscriptionQuotaWindow {
                        name,
                        used_percent: Some(used_clamped),
                        remaining: Some(rem_pct),
                        used: Some(used_clamped),
                        limit: Some(100.0),
                        unit: "percent".to_string(),
                        period,
                        reset_at,
                        unlimited: false,
                        stale: reset_at.is_some_and(|r| r <= now_secs),
                        known: true,
                    });
                }
            }

            if let Some(credits) = val.get("credits").and_then(Value::as_object) {
                let unlimited = credits
                    .get("unlimited")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let has = credits
                    .get("has_credits")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let bal = credits.get("balance").and_then(|b| {
                    b.as_f64()
                        .or_else(|| b.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                });
                if unlimited || (has && bal.is_some()) {
                    windows.push(SubscriptionQuotaWindow {
                        name: "Credits".to_string(),
                        used_percent: None,
                        remaining: bal.map(|v| v.max(0.0)),
                        used: None,
                        limit: None,
                        unit: "credits".to_string(),
                        period: None,
                        reset_at: None,
                        unlimited,
                        stale: false,
                        known: true,
                    });
                }
            }

            // 选取百分比主窗口（如 7 天或首个可用窗口）填充顶层概览，绝不与 credits 单位混算
            let primary_pct = windows
                .iter()
                .filter(|w| w.unit == "percent")
                .max_by_key(|w| usize::from(w.period.as_deref() == Some("7d")))
                .or_else(|| windows.first());

            let (remaining, used, limit, unit, period, reset_at, known, stale) = match primary_pct {
                Some(w) => (
                    w.remaining,
                    w.used,
                    w.limit,
                    Some(w.unit.clone()),
                    w.period.clone(),
                    w.reset_at,
                    w.known,
                    w.stale,
                ),
                None => (None, None, None, None, None, None, false, false),
            };

            Ok(SubscriptionQuota {
                remaining,
                used,
                limit,
                unit,
                period,
                reset_at,
                plan_type,
                source: "chatgpt_wham_usage".to_string(),
                updated_at: Some(now_secs),
                stale,
                last_error: None,
                windows,
                known,
            })
        })
    }
}
