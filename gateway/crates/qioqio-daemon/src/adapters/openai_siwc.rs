//! OpenAI Sign in with ChatGPT Direct API 订阅适配器（参考 Magpie `chatgpt_api.go` 原生 Rust 重写，MIT License）。
//!
//! 特点：
//! - 支持 OAuth 2.0 Authorization Code + PKCE S256 与动态公共客户端注册（`dynamic_agent_client`，无 Client Secret）；
//! - 严格校验 `state`、`PKCE code_verifier`、ID Token `iss` / `aud` / `nonce` / `exp` 与重新授权身份一致性；
//! - 支持 Refresh Token 轮转与注销时 OIDC Discovery `revocation_endpoint` 吊销；
//! - 支持 `/v1/models` 模型发现；对于额度查询，按官方能力边界诚实返回 `known = false`（`source = "unavailable"`），
//!   绝不估算额度，也不因无额度接口而影响账号认证状态。

use std::collections::BTreeMap;

use http::Method;
use qioqio_contract::{
    DeviceAuthStartResponse, SubscriptionAccount, SubscriptionAdapterDescriptor,
    SubscriptionAdapterFieldSchema, SubscriptionAuthMethod, SubscriptionModelRecord,
    SubscriptionQuota,
};
use serde_json::Value;
use uuid::Uuid;

use super::{
    ADAPTER_HTTP_TIMEOUT, AdapterAuthStart, AdapterCompleteInput, AdapterError, AuthCompletion,
    BoxFuture, PendingChallengeExtra, RefreshOutcome, SubscriptionAdapter, SubscriptionTokenSet,
    adapter_http, decode_jwt_claims, dedupe_models, ensure_success_status, form_encode,
    parse_oauth_refresh_response, pkce_s256_challenge, validate_pending_challenge,
};

pub const ADAPTER_ID: &str = "openai_siwc";
const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const DEFAULT_API_BASE: &str = "https://api.openai.com/v1";
const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:1455/auth/callback";
const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
const AGENT_NAME_HINT: &str = "qioqio";
const SIWC_DIRECT_SCOPE: &str = "chatgpt.tokens.use.direct";
const SIWC_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

pub struct OpenAiSiwcAdapter;

fn issuer_base(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("issuerUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ISSUER.to_string())
}

fn api_base(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("apiBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

fn resolve_siwc_host_id(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("extAgentHostId")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("urn:uuid:{}", Uuid::new_v4()))
}

fn existing_issued_client_id(account: &SubscriptionAccount) -> Option<String> {
    account
        .adapter_config
        .get("clientId")
        .or(account.client_id.as_ref())
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != DYNAMIC_CLIENT_ID)
        .map(ToOwned::to_owned)
}

fn check_http_url(raw: &str, field: &str) -> Result<(), AdapterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(AdapterError::Config(format!(
            "{field} must be an http:// or https:// URL"
        )));
    }
    Ok(())
}

fn extract_plan_from_tokens(id_token: Option<&str>, access_token: &str) -> Option<String> {
    for tok in [id_token, Some(access_token)].into_iter().flatten() {
        if let Some(claims) = decode_jwt_claims(tok)
            && let Some(plan) = claims
                .get("https://api.openai.com/auth")
                .and_then(|a| a.get("chatgpt_plan_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return Some(plan.to_string());
        }
    }
    None
}

fn validate_id_token_claims(
    id_token: &str,
    expected_issuer: &str,
    expected_client_id: &str,
    expected_nonce: Option<&str>,
    expected_subject: Option<&str>,
    now_secs: f64,
) -> Result<(Option<String>, Option<String>), AdapterError> {
    let claims = decode_jwt_claims(id_token).ok_or_else(|| {
        AdapterError::AuthRejected("unreadable ID token payload from OpenAI".into())
    })?;
    let iss = claims
        .get("iss")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('/'))
        .unwrap_or("");
    if iss != expected_issuer.trim_end_matches('/') {
        return Err(AdapterError::AuthRejected(format!(
            "ID token issuer mismatch (expected {}, got {iss})",
            expected_issuer.trim_end_matches('/')
        )));
    }
    let aud_ok = match claims.get("aud") {
        Some(Value::String(s)) => s == expected_client_id,
        Some(Value::Array(arr)) => arr
            .iter()
            .any(|item| item.as_str() == Some(expected_client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err(AdapterError::AuthRejected(
            "ID token audience does not match client_id".into(),
        ));
    }
    if let Some(nonce) = expected_nonce {
        let got_nonce = claims.get("nonce").and_then(Value::as_str).unwrap_or("");
        if got_nonce != nonce {
            return Err(AdapterError::AuthRejected("ID token nonce mismatch".into()));
        }
    }
    if let Some(exp) = claims.get("exp").and_then(Value::as_f64)
        && exp + 60.0 < now_secs
    {
        return Err(AdapterError::AuthRejected(
            "ID token has already expired".into(),
        ));
    }
    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let email = claims
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if email.is_none() && sub.is_none() {
        return Err(AdapterError::AuthRejected(
            "ID token missing both email and sub claims".into(),
        ));
    }
    if let Some(prev_sub) = expected_subject.filter(|s| !s.trim().is_empty())
        && sub.as_deref() != Some(prev_sub)
    {
        return Err(AdapterError::AuthRejected(
            "signed in with a different ChatGPT account than the existing subscription".into(),
        ));
    }
    Ok((sub, email))
}

impl SubscriptionAdapter for OpenAiSiwcAdapter {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor {
        SubscriptionAdapterDescriptor {
            adapter_id: ADAPTER_ID.to_string(),
            provider_id: "openai".to_string(),
            display_name: "OpenAI Sign in with ChatGPT (Direct API)".to_string(),
            auth_methods: vec![SubscriptionAuthMethod::OauthPkce],
            supports_model_discovery: true,
            supports_quota_query: false,
            supports_token_refresh: true,
            config_schema: vec![
                SubscriptionAdapterFieldSchema {
                    key: "clientId".to_string(),
                    label: "Client ID（动态注册后自动保存）".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: None,
                    placeholder: Some("留空时使用 dynamic_agent_client 动态注册".to_string()),
                    description: Some(
                        "首次授权由 OpenAI 动态签发公共 Client ID 并保存在本地；重新授权时复用"
                            .to_string(),
                    ),
                },
                SubscriptionAdapterFieldSchema {
                    key: "issuerUrl".to_string(),
                    label: "OIDC Issuer URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_ISSUER.to_string()),
                    placeholder: Some(DEFAULT_ISSUER.to_string()),
                    description: Some("官方认证颁发者地址".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "apiBaseUrl".to_string(),
                    label: "Direct API Base URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_API_BASE.to_string()),
                    placeholder: Some(DEFAULT_API_BASE.to_string()),
                    description: Some("用于模型发现与 Resource 标识（默认 OpenAI v1）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "extAgentHostId".to_string(),
                    label: "Agent Host UUID".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: None,
                    placeholder: Some("自动生成 urn:uuid:<v4>".to_string()),
                    description: Some(
                        "标识本机客户端实例，跨重新授权稳定复用；留空时自动生成 UUID v4".to_string(),
                    ),
                },
            ],
            notes: Some(
                "Sign in with ChatGPT 直连 API：官方 API 不暴露套餐剩余额度，请前往 chatgpt.com/settings/usage 查看；如需额度监控可另添 Codex (openai_chatgpt) 账号。"
                    .to_string(),
            ),
        }
    }

    fn validate_config(&self, account: &SubscriptionAccount) -> Result<(), AdapterError> {
        if account.auth_method != SubscriptionAuthMethod::OauthPkce {
            return Err(AdapterError::Config(
                "openai_siwc only supports oauth_pkce authentication".into(),
            ));
        }
        if let Some(v) = account.adapter_config.get("issuerUrl") {
            check_http_url(v, "issuerUrl")?;
        }
        if let Some(v) = account.adapter_config.get("apiBaseUrl") {
            check_http_url(v, "apiBaseUrl")?;
        }
        Ok(())
    }

    fn start_auth<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        state: &'a str,
        code_verifier: &'a str,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<AdapterAuthStart, AdapterError>> {
        Box::pin(async move {
            self.validate_config(account)?;
            let issuer = issuer_base(account);
            let resource = api_base(account);
            let authorize_endpoint = account
                .oauth_authorize_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{issuer}/api/accounts/authorize"));
            let redirect_uri = DEFAULT_REDIRECT_URI.to_string();
            let host_id = resolve_siwc_host_id(account);
            let nonce = format!("siwc-{}", Uuid::new_v4().simple());
            let code_challenge = pkce_s256_challenge(code_verifier);

            let mut params = vec![
                ("response_type", "code".to_string()),
                ("redirect_uri", redirect_uri.clone()),
                ("resource", resource),
                ("scope", SIWC_SCOPES.to_string()),
                ("state", state.to_string()),
                ("nonce", nonce.clone()),
                ("code_challenge", code_challenge),
                ("code_challenge_method", "S256".to_string()),
                ("ext_agent_host_id", host_id.clone()),
            ];
            if let Some(existing_client_id) = existing_issued_client_id(account) {
                params.push(("client_id", existing_client_id));
                if let Some(email) = account
                    .account_identity
                    .as_deref()
                    .filter(|s| s.contains('@'))
                {
                    params.push(("login_hint", email.to_string()));
                }
            } else {
                params.push(("client_id", DYNAMIC_CLIENT_ID.to_string()));
                params.push(("agent_name_hint", AGENT_NAME_HINT.to_string()));
            }
            let encoded = params
                .into_iter()
                .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(&v)))
                .collect::<Vec<_>>()
                .join("&");
            let sep = if authorize_endpoint.contains('?') {
                "&"
            } else {
                "?"
            };
            let authorize_url = format!("{authorize_endpoint}{sep}{encoded}");

            let expires_in_secs = 600u64;
            Ok(AdapterAuthStart {
                response: DeviceAuthStartResponse {
                    account_id: account.id.clone(),
                    auth_method: SubscriptionAuthMethod::OauthPkce,
                    verification_uri: None,
                    user_code: None,
                    authorize_url: Some(authorize_url),
                    state: state.to_string(),
                    expires_in_secs,
                    poll_interval_secs: None,
                },
                challenge: PendingChallengeExtra {
                    state: state.to_string(),
                    code_verifier: code_verifier.to_string(),
                    device_code: None,
                    user_code: None,
                    redirect_uri: Some(redirect_uri),
                    nonce: Some(nonce),
                    host_id: Some(host_id),
                    poll_interval_secs: None,
                    expires_at_secs: now_secs + expires_in_secs as f64,
                },
            })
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
            self.validate_config(account)?;
            validate_pending_challenge(challenge, input, now_secs)?;

            let code = input
                .code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::AuthRejected(
                        "authorization code is required for openai_siwc".into(),
                    )
                })?;

            let code_verifier = match (
                challenge.map(|c| c.code_verifier.as_str()),
                input.code_verifier_override.as_deref(),
            ) {
                (Some(expected), Some(provided)) if provided != expected => {
                    return Err(AdapterError::AuthRejected(
                        "PKCE code_verifier mismatch".into(),
                    ));
                }
                (Some(expected), _) => expected,
                (None, Some(provided)) if !provided.trim().is_empty() => provided.trim(),
                _ => {
                    return Err(AdapterError::AuthRejected(
                        "missing PKCE code_verifier for openai_siwc".into(),
                    ));
                }
            };

            let existing_cid = existing_issued_client_id(account);
            let incoming_cid = input
                .issued_client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != DYNAMIC_CLIENT_ID)
                .map(ToOwned::to_owned);
            let final_client_id = match (existing_cid, incoming_cid) {
                (Some(prev), Some(inc)) if prev != inc => {
                    return Err(AdapterError::AuthRejected(
                        "callback returned a different client_id than existing account; restart auth"
                            .into(),
                    ));
                }
                (Some(prev), _) => prev,
                (None, Some(inc)) => inc,
                (None, None) => {
                    return Err(AdapterError::AuthRejected(
                        "dynamic registration did not return an issued client_id".into(),
                    ));
                }
            };

            let issuer = issuer_base(account);
            let resource = api_base(account);
            let token_url = account
                .oauth_token_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{issuer}/api/accounts/oauth/token"));
            let redirect_uri = input
                .redirect_uri
                .as_deref()
                .or_else(|| challenge.and_then(|c| c.redirect_uri.as_deref()))
                .unwrap_or(DEFAULT_REDIRECT_URI);

            let form = format!(
                "grant_type=authorization_code&client_id={}&code={}&code_verifier={}&redirect_uri={}&resource={}",
                form_encode(&final_client_id),
                form_encode(code),
                form_encode(code_verifier),
                form_encode(redirect_uri),
                form_encode(&resource),
            );
            let resp = adapter_http(
                Method::POST,
                &token_url,
                &[
                    (
                        "content-type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    ),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            if !(200..300).contains(&resp.status) {
                if let Some(code) = super::extract_oauth_error_code(&resp.body) {
                    match code.as_str() {
                        "access_denied" => {
                            return Ok(AuthCompletion::Denied {
                                reason: "ChatGPT sign-in denied".into(),
                            });
                        }
                        "expired_token" => {
                            return Ok(AuthCompletion::Expired {
                                reason: "authorization code expired".into(),
                            });
                        }
                        "invalid_grant" => {
                            return Err(AdapterError::InvalidGrant(super::extract_error_summary(
                                &resp.body,
                                resp.status,
                            )));
                        }
                        _ => {}
                    }
                }
                ensure_success_status(resp.status, &resp.headers, &resp.body)?;
            }

            let val: Value = serde_json::from_slice(&resp.body)
                .map_err(|e| AdapterError::InvalidResponse(format!("invalid token JSON: {e}")))?;

            let access_token = val
                .get("access_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::InvalidResponse("token response missing access_token".into())
                })?
                .to_string();
            let refresh_token = val
                .get("refresh_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::InvalidResponse("token response missing refresh_token".into())
                })?
                .to_string();
            let id_token = val
                .get("id_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::InvalidResponse("token response missing id_token".into())
                })?
                .to_string();
            let expires_in_secs = val
                .get("expires_in")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_f64().filter(|f| *f > 0.0).map(|f| f.ceil() as u64))
                })
                .filter(|s| *s > 0)
                .ok_or_else(|| {
                    AdapterError::InvalidResponse(
                        "token response missing positive expires_in".into(),
                    )
                })?;

            let scopes: Vec<&str> = val
                .get("scope")
                .and_then(Value::as_str)
                .map(|s| s.split_whitespace().collect())
                .unwrap_or_default();
            if !scopes.contains(&SIWC_DIRECT_SCOPE) {
                return Err(AdapterError::AuthRejected(format!(
                    "OpenAI did not grant required scope '{SIWC_DIRECT_SCOPE}'; account may not be eligible"
                )));
            }

            let expected_nonce = challenge.and_then(|c| c.nonce.as_deref());
            let expected_subject = account.adapter_config.get("subject").map(String::as_str);
            let (sub, email) = validate_id_token_claims(
                &id_token,
                &issuer,
                &final_client_id,
                expected_nonce,
                expected_subject,
                now_secs,
            )?;

            let host_id = challenge
                .and_then(|c| c.host_id.clone())
                .unwrap_or_else(|| resolve_siwc_host_id(account));
            let plan_type = extract_plan_from_tokens(Some(&id_token), &access_token)
                .or(input.plan_type.clone());
            let account_identity = email
                .or_else(|| sub.clone())
                .or_else(|| input.account_identity.clone());

            let mut adapter_config_updates = BTreeMap::new();
            adapter_config_updates.insert("clientId".to_string(), final_client_id.clone());
            adapter_config_updates.insert("extAgentHostId".to_string(), host_id.clone());
            if let Some(ref s) = sub {
                adapter_config_updates.insert("subject".to_string(), s.clone());
            }

            Ok(AuthCompletion::Completed {
                tokens: Box::new(SubscriptionTokenSet {
                    access_token,
                    refresh_token: Some(refresh_token),
                    id_token: Some(id_token),
                    issued_client_id: Some(final_client_id),
                    host_id: Some(host_id),
                    ..SubscriptionTokenSet::default()
                }),
                expires_in_secs: Some(expires_in_secs),
                account_identity,
                plan_type,
                adapter_config_updates,
            })
        })
    }

    fn refresh_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        _now_secs: f64,
    ) -> BoxFuture<'a, Result<RefreshOutcome, AdapterError>> {
        Box::pin(async move {
            self.validate_config(account)?;
            let refresh_tok = tokens
                .refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::Config("missing refresh_token for openai_siwc".into())
                })?;
            let client_id = tokens
                .issued_client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != DYNAMIC_CLIENT_ID)
                .map(ToOwned::to_owned)
                .or_else(|| existing_issued_client_id(account))
                .ok_or_else(|| {
                    AdapterError::Config("missing issued clientId for openai_siwc refresh".into())
                })?;

            let issuer = issuer_base(account);
            let resource = api_base(account);
            let token_url = account
                .oauth_token_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{issuer}/api/accounts/oauth/token"));
            let form = format!(
                "grant_type=refresh_token&client_id={}&refresh_token={}&resource={}",
                form_encode(&client_id),
                form_encode(refresh_tok),
                form_encode(&resource),
            );
            let resp = adapter_http(
                Method::POST,
                &token_url,
                &[
                    (
                        "content-type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    ),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            let mut outcome = parse_oauth_refresh_response(&resp, tokens)?;
            if let RefreshOutcome::Refreshed {
                tokens: ref mut refreshed,
                ref mut account_identity,
                ref mut plan_type,
                ..
            } = outcome
            {
                // 如果响应携带 scope，确保仍具备直接 API 使用权限。
                if let Ok(val) = serde_json::from_slice::<Value>(&resp.body)
                    && let Some(scope_str) = val.get("scope").and_then(Value::as_str)
                {
                    let has_scope = scope_str.split_whitespace().any(|s| s == SIWC_DIRECT_SCOPE);
                    if !has_scope {
                        return Ok(RefreshOutcome::ReauthRequired {
                            reason: format!(
                                "refreshed token lacks required scope '{SIWC_DIRECT_SCOPE}'"
                            ),
                        });
                    }
                }
                if refreshed.issued_client_id.is_none() {
                    refreshed.issued_client_id = Some(client_id);
                }
                *plan_type = extract_plan_from_tokens(
                    refreshed.id_token.as_deref(),
                    &refreshed.access_token,
                );
                if let Some(ref id_tok) = refreshed.id_token
                    && let Some(claims) = decode_jwt_claims(id_tok)
                {
                    *account_identity = claims
                        .get("email")
                        .and_then(Value::as_str)
                        .or_else(|| claims.get("sub").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
            }
            Ok(outcome)
        })
    }

    fn revoke_token<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            let Some(refresh_tok) = tokens
                .refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(());
            };
            let Some(client_id) = tokens
                .issued_client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != DYNAMIC_CLIENT_ID)
                .map(ToOwned::to_owned)
                .or_else(|| existing_issued_client_id(account))
            else {
                return Ok(());
            };
            let issuer = issuer_base(account);
            let disc_url = format!("{issuer}/.well-known/openid-configuration");
            let disc_resp = adapter_http(
                Method::GET,
                &disc_url,
                &[("accept".to_string(), "application/json".to_string())],
                None,
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(disc_resp.status, &disc_resp.headers, &disc_resp.body)?;
            let disc_json: Value = serde_json::from_slice(&disc_resp.body).map_err(|e| {
                AdapterError::InvalidResponse(format!("invalid OIDC discovery JSON: {e}"))
            })?;
            let revoke_url = disc_json
                .get("revocation_endpoint")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::Unavailable("OIDC discovery has no revocation_endpoint".into())
                })?;

            let form = format!(
                "token={}&token_type_hint=refresh_token&client_id={}",
                form_encode(refresh_tok),
                form_encode(&client_id),
            );
            let revoke_resp = adapter_http(
                Method::POST,
                revoke_url,
                &[
                    (
                        "content-type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    ),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(revoke_resp.status, &revoke_resp.headers, &revoke_resp.body)?;
            Ok(())
        })
    }

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>> {
        Box::pin(async move {
            self.validate_config(account)?;
            let base = api_base(account);
            let url = format!("{base}/models");
            let resp = adapter_http(
                Method::GET,
                &url,
                &[
                    (
                        "authorization".to_string(),
                        format!("Bearer {}", tokens.access_token),
                    ),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                None,
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;

            let val: Value = serde_json::from_slice(&resp.body)
                .map_err(|e| AdapterError::InvalidResponse(format!("invalid models JSON: {e}")))?;

            let mut out = Vec::new();
            if let Some(models) = val.get("models").and_then(Value::as_array) {
                for item in models {
                    let Some(id) = item
                        .get("slug")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if let Some(vis) = item.get("visibility").and_then(Value::as_str)
                        && !vis.is_empty()
                        && vis != "list"
                    {
                        continue;
                    }
                    let display_name = item
                        .get("display_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    let context_window = item
                        .get("context_window")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|v| *v > 0);
                    let supports_vision = item
                        .get("input_modalities")
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().any(|v| v.as_str() == Some("image")));
                    out.push(SubscriptionModelRecord {
                        id: id.to_string(),
                        display_name,
                        source: "provider_discovered".to_string(),
                        context_window,
                        supports_vision,
                        supports_tools: None,
                        supported_apis: vec!["responses".to_string()],
                        available: true,
                        aliases: Vec::new(),
                    });
                }
            } else if let Some(data) = val.get("data").and_then(Value::as_array) {
                for item in data {
                    let Some(id) = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    out.push(SubscriptionModelRecord {
                        id: id.to_string(),
                        display_name: None,
                        source: "provider_discovered".to_string(),
                        context_window: None,
                        supports_vision: None,
                        supports_tools: None,
                        supported_apis: Vec::new(),
                        available: true,
                        aliases: Vec::new(),
                    });
                }
            } else {
                return Err(AdapterError::InvalidResponse(
                    "models response missing 'models' or 'data' array".into(),
                ));
            }
            Ok(dedupe_models(out))
        })
    }

    fn query_quota<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        _tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<SubscriptionQuota, AdapterError>> {
        Box::pin(async move {
            Ok(SubscriptionQuota {
                remaining: None,
                used: None,
                limit: None,
                unit: None,
                period: None,
                reset_at: None,
                plan_type: account.plan_type.clone(),
                source: "unavailable".to_string(),
                updated_at: Some(now_secs),
                stale: false,
                last_error: Some(
                    "OpenAI Direct API does not expose ChatGPT plan usage; check https://chatgpt.com/settings/usage"
                        .to_string(),
                ),
                windows: Vec::new(),
                known: false,
            })
        })
    }
}
