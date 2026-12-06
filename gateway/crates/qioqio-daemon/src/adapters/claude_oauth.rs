//! Claude Code / Anthropic OAuth 2.0 PKCE 订阅适配器。
//!
//! 特点：
//! - 标准 OAuth 2.0 Authorization Code + PKCE S256（无硬编码 Client Secret）；
//! - 兼容 Claude Code 官方 `code#state` 粘贴回调格式与本地 `~/.claude/.credentials.json` 直接导入；
//! - 支持 Refresh Token 轮转与 `/v1/models` 模型发现（携带 `anthropic-beta: oauth-2025-04-20`）。

use std::collections::BTreeMap;

use http::Method;
use qioqio_contract::{
    DeviceAuthStartResponse, SubscriptionAccount, SubscriptionAdapterDescriptor,
    SubscriptionAdapterFieldSchema, SubscriptionAuthMethod, SubscriptionModelRecord,
    SubscriptionQuota,
};
use serde_json::Value;

use super::{
    ADAPTER_HTTP_TIMEOUT, AdapterAuthStart, AdapterCompleteInput, AdapterError, AuthCompletion,
    BoxFuture, PendingChallengeExtra, RefreshOutcome, SubscriptionAdapter, SubscriptionTokenSet,
    adapter_http, dedupe_models, ensure_success_status, form_encode, parse_oauth_refresh_response,
    parse_oauth_token_exchange_response, pkce_s256_challenge, resolve_client_id,
    validate_pending_challenge,
};

pub const ADAPTER_ID: &str = "claude_oauth";
const DEFAULT_CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const DEFAULT_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const DEFAULT_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
const DEFAULT_REDIRECT_URI: &str = "https://console.anthropic.com/oauth/code/callback";
const DEFAULT_API_BASE: &str = "https://api.anthropic.com";
const DEFAULT_SCOPES: &str = "org:create_api_key user:profile user:inference";
pub const CLAUDE_OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";

pub struct ClaudeOAuthAdapter;

fn api_base(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("apiBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

fn token_url_for(account: &SubscriptionAccount) -> String {
    account
        .oauth_token_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_string())
}

fn redirect_uri_for(account: &SubscriptionAccount) -> String {
    account
        .adapter_config
        .get("redirectUri")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REDIRECT_URI)
        .to_string()
}

/// Splits Claude Code's `code#state` callback paste format (or bare code).
fn split_code_and_state(raw_code: &str, fallback_state: Option<&str>) -> (String, Option<String>) {
    let trimmed = raw_code.trim();
    if let Some((code_part, state_part)) = trimmed.split_once('#') {
        let code = code_part.trim().to_string();
        let state = (!state_part.trim().is_empty())
            .then(|| state_part.trim().to_string())
            .or_else(|| fallback_state.map(ToOwned::to_owned));
        (code, state)
    } else {
        (trimmed.to_string(), fallback_state.map(ToOwned::to_owned))
    }
}

impl SubscriptionAdapter for ClaudeOAuthAdapter {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor {
        SubscriptionAdapterDescriptor {
            adapter_id: ADAPTER_ID.to_string(),
            provider_id: "anthropic".to_string(),
            display_name: "Claude Code (OAuth PKCE)".to_string(),
            auth_methods: vec![SubscriptionAuthMethod::OauthPkce],
            supports_model_discovery: true,
            supports_quota_query: false,
            supports_token_refresh: true,
            config_schema: vec![
                SubscriptionAdapterFieldSchema {
                    key: "clientId".to_string(),
                    label: "OAuth Client ID".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_CLAUDE_CLIENT_ID.to_string()),
                    placeholder: Some(DEFAULT_CLAUDE_CLIENT_ID.to_string()),
                    description: Some("Claude Code 公开 PKCE Client ID（非密钥）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "apiBaseUrl".to_string(),
                    label: "Anthropic API Base URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_API_BASE.to_string()),
                    placeholder: Some(DEFAULT_API_BASE.to_string()),
                    description: Some("Anthropic Messages API 根地址".to_string()),
                },
            ],
            notes: Some(
                "支持 Claude Code OAuth 2.0 PKCE 登录、本地 ~/.claude/.credentials.json 导入、Refresh Token 刷新与标准 /v1/messages + /v1/chat/completions 网关转发。"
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
            let client_id = resolve_client_id(account, DEFAULT_CLAUDE_CLIENT_ID);
            let challenge = pkce_s256_challenge(code_verifier);
            let auth_base = account
                .oauth_authorize_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| DEFAULT_AUTHORIZE_URL.to_string());
            let redirect_uri = redirect_uri_for(account);
            let scope_str = account
                .scopes
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_else(|| DEFAULT_SCOPES.to_string());
            let sep = if auth_base.contains('?') { '&' } else { '?' };
            let full_url = format!(
                "{auth_base}{sep}code=true&response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}",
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
            if let Some(direct) = input
                .direct_access_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let tokens = SubscriptionTokenSet {
                    access_token: direct.trim().to_string(),
                    refresh_token: input.direct_refresh_token.clone(),
                    ..SubscriptionTokenSet::default()
                };
                return Ok(AuthCompletion::Completed {
                    tokens: Box::new(tokens),
                    expires_in_secs: input.direct_expires_in_secs,
                    account_identity: input.account_identity.clone(),
                    plan_type: input
                        .plan_type
                        .clone()
                        .or_else(|| Some("claude_oauth".to_string())),
                    adapter_config_updates: BTreeMap::new(),
                });
            }

            let raw_code = input
                .code
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| AdapterError::BadRequest("authorization code is required".into()))?;
            let (code, effective_state) = split_code_and_state(raw_code, input.state.as_deref());
            let mut normalized_input = input.clone();
            normalized_input.code = Some(code.clone());
            if normalized_input.state.is_none() {
                normalized_input.state = effective_state.clone();
            }
            validate_pending_challenge(challenge, &normalized_input, now_secs)?;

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
            let client_id = resolve_client_id(account, DEFAULT_CLAUDE_CLIENT_ID);
            let redirect_uri = input
                .redirect_uri
                .clone()
                .or_else(|| challenge.and_then(|c| c.redirect_uri.clone()))
                .unwrap_or_else(|| redirect_uri_for(account));
            let state_val = effective_state
                .or_else(|| challenge.map(|c| c.state.clone()))
                .unwrap_or_default();

            let payload = serde_json::json!({
                "grant_type": "authorization_code",
                "client_id": client_id,
                "code": code,
                "state": state_val,
                "redirect_uri": redirect_uri,
                "code_verifier": verifier,
            })
            .to_string()
            .into_bytes();

            let resp = adapter_http(
                Method::POST,
                &token_url_for(account),
                &[
                    ("content-type".to_string(), "application/json".to_string()),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                Some(payload),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            parse_oauth_token_exchange_response(&resp, &normalized_input)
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
            let client_id = resolve_client_id(account, DEFAULT_CLAUDE_CLIENT_ID);
            let payload = serde_json::json!({
                "grant_type": "refresh_token",
                "client_id": client_id,
                "refresh_token": refresh_tok,
            })
            .to_string()
            .into_bytes();

            let resp = adapter_http(
                Method::POST,
                &token_url_for(account),
                &[
                    ("content-type".to_string(), "application/json".to_string()),
                    ("accept".to_string(), "application/json".to_string()),
                ],
                Some(payload),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            parse_oauth_refresh_response(&resp, tokens)
        })
    }

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>> {
        Box::pin(async move {
            let base = api_base(account);
            let url = format!("{base}/v1/models");
            let resp = adapter_http(
                Method::GET,
                &url,
                &[
                    (
                        "authorization".to_string(),
                        format!("Bearer {}", tokens.access_token),
                    ),
                    ("anthropic-version".to_string(), "2023-06-01".to_string()),
                    (
                        "anthropic-beta".to_string(),
                        CLAUDE_OAUTH_BETA_HEADER.to_string(),
                    ),
                ],
                None,
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;
            let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
                AdapterError::InvalidResponse(format!("invalid Anthropic /v1/models JSON: {e}"))
            })?;
            let items = val
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut models = Vec::new();
            for item in items {
                let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let display_name = item
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                models.push(SubscriptionModelRecord {
                    id: id.to_string(),
                    display_name,
                    source: "provider_discovered".to_string(),
                    context_window: None,
                    supports_vision: Some(true),
                    supports_tools: Some(true),
                    supported_apis: vec!["messages".to_string(), "chat".to_string()],
                    available: true,
                    aliases: Vec::new(),
                });
            }
            Ok(dedupe_models(models))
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
                remaining: None,
                used: None,
                limit: None,
                unit: None,
                period: None,
                reset_at: None,
                plan_type: None,
                source: "unavailable".to_string(),
                updated_at: Some(now_secs),
                stale: false,
                last_error: None,
                windows: Vec::new(),
                known: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_claude_code_hash_state_callback() {
        let (code, state) = split_code_and_state("authcode_123#state_abc", None);
        assert_eq!(code, "authcode_123");
        assert_eq!(state.as_deref(), Some("state_abc"));

        let (code2, state2) = split_code_and_state("plain_code", Some("fallback"));
        assert_eq!(code2, "plain_code");
        assert_eq!(state2.as_deref(), Some("fallback"));
    }

    #[tokio::test]
    async fn start_auth_builds_claude_pkce_url() {
        let adapter = ClaudeOAuthAdapter;
        let account = SubscriptionAccount {
            id: "sub-claude".to_string(),
            provider_id: "anthropic".to_string(),
            adapter_id: ADAPTER_ID.to_string(),
            label: "Claude Code".to_string(),
            enabled: true,
            auth_method: SubscriptionAuthMethod::OauthPkce,
            auth_status: qioqio_contract::SubscriptionAuthStatus::Pending,
            availability: "pending".to_string(),
            token_stored: false,
            expires_at: None,
            last_refresh_at: None,
            last_error: None,
            health: qioqio_contract::ProviderHealth::Unknown,
            account_identity: None,
            plan_type: None,
            oauth_authorize_url: None,
            oauth_token_url: None,
            device_auth_url: None,
            client_id: None,
            scopes: None,
            adapter_config: BTreeMap::new(),
            available_models: Vec::new(),
            discovered_models: Vec::new(),
            last_model_discovery_at: None,
            quota: None,
            created_at: 0.0,
            updated_at: 0.0,
        };
        let started = adapter
            .start_auth(&account, "st-42", "verifier-xyz-0123456789", 1000.0)
            .await
            .unwrap();
        let url = started.response.authorize_url.unwrap();
        assert!(url.starts_with("https://claude.ai/oauth/authorize?code=true&"));
        assert!(url.contains("client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=st-42"));
    }
}
