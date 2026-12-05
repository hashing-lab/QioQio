//! GitHub Copilot 订阅适配器（参考 Magpie `copilot_signin.go` / `copilot_accounts.go` /
//! `copilot_ghe.go` / `subscription_usage.go` 原生 Rust 重写，MIT License）。
//!
//! 特点：
//! - 仅使用官方 RFC 8628 Device Flow（无第三方 Client Secret 硬编码）；
//! - 严格校验 `enterpriseHost`（仅允许 `github.com` 或 `<label>.ghe.com`）；
//! - 支持 `/copilot_internal/v2/token` 会话交换、`/models` 模型发现与 `/copilot_internal/user` 额度解析。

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
    adapter_http, dedupe_models, ensure_success_status, extract_error_summary, form_encode,
    parse_oauth_token_exchange_response, parse_rfc3339_unix_secs, resolve_client_id,
    validate_pending_challenge,
};

pub const ADAPTER_ID: &str = "github_copilot";
const DEFAULT_COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const DEFAULT_AUTH_BASE: &str = "https://github.com";
const DEFAULT_API_BASE: &str = "https://api.github.com";
const DEFAULT_COPILOT_API_BASE: &str = "https://api.githubcopilot.com";
const COPILOT_MODELS_API_VERSION: &str = "2026-08-01";

pub struct GitHubCopilotAdapter;

#[derive(Debug, Clone)]
struct CopilotEndpoints {
    auth_base: String,
    api_base: String,
    copilot_api_base: String,
}

fn copilot_headers() -> Vec<(String, String)> {
    vec![
        ("editor-version".to_string(), "vscode/1.140.0".to_string()),
        (
            "editor-plugin-version".to_string(),
            "copilot-chat/0.68.0".to_string(),
        ),
        (
            "copilot-integration-id".to_string(),
            "vscode-chat".to_string(),
        ),
        (
            "user-agent".to_string(),
            "GitHubCopilotChat/0.68.0".to_string(),
        ),
    ]
}

/// 严格校验 GitHub / GitHub Enterprise Cloud Host（防令牌泄露到任意第三方域名）。
pub fn validate_enterprise_host(raw: &str) -> Result<Option<String>, AdapterError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "github.com" || trimmed == "www.github.com" {
        return Ok(None);
    }
    let host = if trimmed.contains("://") {
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .ok_or_else(|| AdapterError::Config(format!("invalid enterpriseHost '{raw}'")))?;
        let host_part = rest.trim_end_matches('/');
        if host_part.contains(['/', '?', '#', '@', ':']) {
            return Err(AdapterError::Config(format!(
                "invalid enterpriseHost '{raw}': must be <name>.ghe.com"
            )));
        }
        host_part
    } else {
        trimmed.trim_end_matches('/')
    };
    if host == "github.com" || host == "www.github.com" {
        return Ok(None);
    }
    let Some(label) = host.strip_suffix(".ghe.com") else {
        return Err(AdapterError::Config(format!(
            "Copilot only allows github.com or <name>.ghe.com, got '{raw}'"
        )));
    };
    let valid_label = !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_label {
        return Err(AdapterError::Config(format!(
            "invalid enterpriseHost label '{raw}'"
        )));
    }
    Ok(Some(host.to_string()))
}

fn resolve_endpoints(account: &SubscriptionAccount) -> Result<CopilotEndpoints, AdapterError> {
    let enterprise = account
        .adapter_config
        .get("enterpriseHost")
        .map(String::as_str)
        .map(validate_enterprise_host)
        .transpose()?
        .flatten();

    let default_auth = enterprise
        .as_ref()
        .map_or_else(|| DEFAULT_AUTH_BASE.to_string(), |h| format!("https://{h}"));
    let default_api = enterprise.as_ref().map_or_else(
        || DEFAULT_API_BASE.to_string(),
        |h| format!("https://api.{h}"),
    );
    let default_copilot_api = enterprise.as_ref().map_or_else(
        || DEFAULT_COPILOT_API_BASE.to_string(),
        |h| format!("https://copilot-api.{h}"),
    );

    let auth_base = account
        .adapter_config
        .get("authBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_auth);
    let api_base = account
        .adapter_config
        .get("apiBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_api);
    let copilot_api_base = account
        .adapter_config
        .get("copilotApiBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_copilot_api);

    Ok(CopilotEndpoints {
        auth_base,
        api_base,
        copilot_api_base,
    })
}

fn map_copilot_plan_label(plan: &str, sku: &str) -> Option<String> {
    match sku {
        "free_educational_quota" => return Some("Education".to_string()),
        "free_limited_copilot" => return Some("Free".to_string()),
        _ => {}
    }
    match plan.to_ascii_lowercase().as_str() {
        "free" => Some("Free".to_string()),
        "individual" => Some("Pro".to_string()),
        "individual_pro" => Some("Pro+".to_string()),
        "individual_max" => Some("Max".to_string()),
        "individual_edu" => Some("Education".to_string()),
        "business" => Some("Business".to_string()),
        "enterprise" => Some("Enterprise".to_string()),
        "" => None,
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
        }
    }
}

fn parse_copilot_num(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if let Some(n) = v.as_f64() {
        return n.is_finite().then_some(n);
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim().trim_matches('"');
        if let Ok(n) = trimmed.parse::<f64>()
            && n.is_finite()
        {
            return Some(n);
        }
    }
    None
}

fn is_internal_copilot_model(id: &str) -> bool {
    id.starts_with("copilot-search")
        || id.starts_with("exec-agent")
        || id.starts_with("trajectory")
        || id.ends_with("-secondary")
        || id.ends_with("-tertiary")
        || id.ends_with("-4th")
        || id.ends_with("-free-auto")
}

fn map_supported_endpoints(endpoints: &[String]) -> Vec<String> {
    if endpoints.is_empty() {
        return vec!["chat".to_string()];
    }
    let mut apis = Vec::new();
    for ep in endpoints {
        let mapped = match ep.as_str() {
            "/chat/completions" => Some("chat"),
            "/responses" => Some("responses"),
            "/v1/messages" | "/messages" => Some("anthropic"),
            _ => None,
        };
        if let Some(api) = mapped
            && !apis.iter().any(|existing| existing == api)
        {
            apis.push(api.to_string());
        }
    }
    apis
}

impl SubscriptionAdapter for GitHubCopilotAdapter {
    fn descriptor(&self) -> SubscriptionAdapterDescriptor {
        SubscriptionAdapterDescriptor {
            adapter_id: ADAPTER_ID.to_string(),
            provider_id: "copilot".to_string(),
            display_name: "GitHub Copilot".to_string(),
            auth_methods: vec![SubscriptionAuthMethod::DeviceAuth],
            supports_model_discovery: true,
            supports_quota_query: true,
            supports_token_refresh: true,
            config_schema: vec![
                SubscriptionAdapterFieldSchema {
                    key: "clientId".to_string(),
                    label: "OAuth Client ID".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: Some(DEFAULT_COPILOT_CLIENT_ID.to_string()),
                    placeholder: Some(DEFAULT_COPILOT_CLIENT_ID.to_string()),
                    description: Some("GitHub Copilot OAuth App Client ID（公开标识，非密钥）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "enterpriseHost".to_string(),
                    label: "Enterprise Host".to_string(),
                    field_type: "string".to_string(),
                    required: false,
                    default_value: None,
                    placeholder: Some("acme.ghe.com".to_string()),
                    description: Some("可选 GitHub Enterprise Cloud 域名（如 acme.ghe.com）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "apiBaseUrl".to_string(),
                    label: "GitHub API Base URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: None,
                    placeholder: Some(DEFAULT_API_BASE.to_string()),
                    description: Some("可选 GitHub API 覆盖地址（默认随 enterpriseHost 推导）".to_string()),
                },
                SubscriptionAdapterFieldSchema {
                    key: "copilotApiBaseUrl".to_string(),
                    label: "Copilot API Base URL".to_string(),
                    field_type: "url".to_string(),
                    required: false,
                    default_value: None,
                    placeholder: Some(DEFAULT_COPILOT_API_BASE.to_string()),
                    description: Some("可选 Copilot 推理/模型目录覆盖地址".to_string()),
                },
            ],
            notes: Some(
                "基于 GitHub RFC 8628 Device Auth，支持 /copilot_internal/v2/token 会话交换、模型列表与 quota_snapshots 额度查询。"
                    .to_string(),
            ),
        }
    }

    fn validate_config(&self, account: &SubscriptionAccount) -> Result<(), AdapterError> {
        let _ = resolve_endpoints(account)?;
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
            if account.auth_method != SubscriptionAuthMethod::DeviceAuth {
                return Err(AdapterError::Config(
                    "github_copilot adapter requires authMethod = device_auth".into(),
                ));
            }
            let eps = resolve_endpoints(account)?;
            let device_url = account
                .device_auth_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{}/login/device/code", eps.auth_base));
            let client_id = resolve_client_id(account, DEFAULT_COPILOT_CLIENT_ID);
            let scope_str = account
                .scopes
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_else(|| "read:user".to_string());
            let form = format!(
                "client_id={}&scope={}",
                form_encode(&client_id),
                form_encode(&scope_str)
            );
            let resp = adapter_http(
                Method::POST,
                &device_url,
                &[(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;
            let val: Value = serde_json::from_slice(&resp.body)
                .map_err(|e| AdapterError::InvalidResponse(format!("invalid device JSON: {e}")))?;
            let device_code = val
                .get("device_code")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::InvalidResponse(
                        "GitHub device response missing device_code".into(),
                    )
                })?
                .to_string();
            let user_code = val
                .get("user_code")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::InvalidResponse("GitHub device response missing user_code".into())
                })?
                .to_string();
            let verification_uri = val
                .get("verification_uri_complete")
                .or_else(|| val.get("verification_uri"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{}/login/device", eps.auth_base));
            let expires_in = val.get("expires_in").and_then(Value::as_u64).unwrap_or(900);
            let interval = val
                .get("interval")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .max(1);

            Ok(AdapterAuthStart {
                response: DeviceAuthStartResponse {
                    account_id: account.id.clone(),
                    auth_method: SubscriptionAuthMethod::DeviceAuth,
                    verification_uri: Some(verification_uri),
                    user_code: Some(user_code.clone()),
                    authorize_url: None,
                    state: state.to_string(),
                    expires_in_secs: expires_in,
                    poll_interval_secs: Some(interval),
                },
                challenge: PendingChallengeExtra {
                    state: state.to_string(),
                    code_verifier: code_verifier.to_string(),
                    device_code: Some(device_code),
                    user_code: Some(user_code),
                    poll_interval_secs: Some(interval),
                    expires_at_secs: now_secs + expires_in as f64,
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
            validate_pending_challenge(challenge, input, now_secs)?;
            let eps = resolve_endpoints(account)?;
            if let Some(direct) = input
                .direct_access_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                return Ok(AuthCompletion::Completed {
                    tokens: Box::new(SubscriptionTokenSet {
                        access_token: direct.to_string(),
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
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{}/login/oauth/access_token", eps.auth_base));
            let client_id = resolve_client_id(account, DEFAULT_COPILOT_CLIENT_ID);
            let dev_code = input
                .device_code
                .as_deref()
                .or_else(|| challenge.and_then(|c| c.device_code.as_deref()))
                .ok_or_else(|| AdapterError::BadRequest("deviceCode is required".into()))?;
            let form = format!(
                "client_id={}&device_code={}&grant_type=urn:ietf:params:oauth:grant-type:device_code",
                form_encode(&client_id),
                form_encode(dev_code),
            );
            let resp = adapter_http(
                Method::POST,
                &token_url,
                &[(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )],
                Some(form.into_bytes()),
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;

            let completion = parse_oauth_token_exchange_response(&resp, input)?;
            let AuthCompletion::Completed {
                mut tokens,
                expires_in_secs,
                mut account_identity,
                mut plan_type,
                adapter_config_updates,
            } = completion
            else {
                return Ok(completion);
            };

            // 最佳努力探测 GitHub 用户与 Copilot 会话（若为最小 Mock 端点返回 404 则跳过，401/403 报错）
            if account_identity.is_none()
                && let Ok(user_resp) = adapter_http(
                    Method::GET,
                    &format!("{}/user", eps.api_base),
                    &[
                        (
                            "authorization".to_string(),
                            format!("token {}", tokens.access_token),
                        ),
                        ("user-agent".to_string(), "QioQio/1.0".to_string()),
                    ],
                    None,
                    ADAPTER_HTTP_TIMEOUT,
                )
                .await
            {
                if user_resp.status == 401 || user_resp.status == 403 {
                    return Err(AdapterError::AuthRejected(
                        "GitHub rejected token when fetching user identity".into(),
                    ));
                }
                if (200..300).contains(&user_resp.status)
                    && let Ok(uval) = serde_json::from_slice::<Value>(&user_resp.body)
                    && let Some(login) = uval.get("login").and_then(Value::as_str)
                {
                    let ident = match account
                        .adapter_config
                        .get("enterpriseHost")
                        .map(String::as_str)
                        .and_then(|h| validate_enterprise_host(h).ok().flatten())
                    {
                        Some(host) => format!("{login}@{host}"),
                        None => login.to_string(),
                    };
                    account_identity = Some(ident);
                }
            }

            if let Ok(sess_resp) = fetch_copilot_session(&eps, &tokens.access_token).await {
                match sess_resp {
                    Ok((sess_tok, sess_exp, sess_api)) => {
                        tokens.session_token = Some(sess_tok);
                        tokens.session_expires_at = Some(sess_exp);
                        if sess_api.is_some() {
                            tokens.session_api_base = sess_api;
                        }
                    }
                    Err(RefreshOutcome::Revoked { reason }) => {
                        return Err(AdapterError::Revoked(reason));
                    }
                    Err(RefreshOutcome::ReauthRequired { reason }) => {
                        return Err(AdapterError::AuthRejected(reason));
                    }
                    Err(RefreshOutcome::Refreshed { .. }) => {}
                }
            }
            if plan_type.is_none()
                && let Ok(q) = fetch_copilot_quota(&eps, &tokens.access_token, now_secs).await
            {
                plan_type = q.plan_type;
            }

            Ok(AuthCompletion::Completed {
                tokens,
                expires_in_secs,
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
            let eps = resolve_endpoints(account)?;
            if tokens.access_token.trim().is_empty() {
                return Ok(RefreshOutcome::ReauthRequired {
                    reason: "missing GitHub token; re-authentication required".into(),
                });
            }
            match fetch_copilot_session(&eps, &tokens.access_token).await? {
                Ok((sess_tok, sess_exp, sess_api)) => Ok(RefreshOutcome::Refreshed {
                    tokens: Box::new(SubscriptionTokenSet {
                        access_token: tokens.access_token.clone(),
                        refresh_token: tokens.refresh_token.clone(),
                        id_token: tokens.id_token.clone(),
                        session_token: Some(sess_tok),
                        session_expires_at: Some(sess_exp),
                        session_api_base: sess_api.or_else(|| tokens.session_api_base.clone()),
                        issued_client_id: tokens.issued_client_id.clone(),
                        host_id: tokens.host_id.clone(),
                    }),
                    expires_in_secs: None,
                    account_identity: None,
                    plan_type: None,
                }),
                Err(outcome) => Ok(outcome),
            }
        })
    }

    fn discover_models<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
    ) -> BoxFuture<'a, Result<Vec<SubscriptionModelRecord>, AdapterError>> {
        Box::pin(async move {
            let eps = resolve_endpoints(account)?;
            let base = tokens
                .session_api_base
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&eps.copilot_api_base)
                .trim_end_matches('/');
            let bearer = tokens
                .session_token
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&tokens.access_token);
            let mut headers = copilot_headers();
            headers.push(("authorization".to_string(), format!("Bearer {bearer}")));
            headers.push((
                "x-github-api-version".to_string(),
                COPILOT_MODELS_API_VERSION.to_string(),
            ));
            let resp = adapter_http(
                Method::GET,
                &format!("{base}/models"),
                &headers,
                None,
                ADAPTER_HTTP_TIMEOUT,
            )
            .await?;
            ensure_success_status(resp.status, &resp.headers, &resp.body)?;
            let val: Value = serde_json::from_slice(&resp.body).map_err(|e| {
                AdapterError::InvalidResponse(format!("invalid Copilot models JSON: {e}"))
            })?;
            let items = val.get("data").and_then(Value::as_array).ok_or_else(|| {
                AdapterError::InvalidResponse("Copilot models response missing data array".into())
            })?;

            let mut out = Vec::new();
            for item in items {
                let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if is_internal_copilot_model(id) {
                    continue;
                }
                let caps = item.get("capabilities");
                let cap_type = caps
                    .and_then(|c| c.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("chat");
                if cap_type != "chat" {
                    continue;
                }
                let policy_state = item
                    .get("policy")
                    .and_then(|p| p.get("state"))
                    .and_then(Value::as_str);
                let picker_enabled = item
                    .get("model_picker_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(st) = policy_state
                    && st != "enabled"
                {
                    continue;
                }
                if policy_state.is_none() && !picker_enabled {
                    continue;
                }

                let display_name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let context_window = caps
                    .and_then(|c| c.get("limits"))
                    .and_then(|l| l.get("max_prompt_tokens"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0);
                let supports_vision = caps
                    .and_then(|c| c.get("supports"))
                    .and_then(|s| s.get("vision"))
                    .and_then(Value::as_bool);
                let supports_tools = caps
                    .and_then(|c| c.get("supports"))
                    .and_then(|s| s.get("tool_calls"))
                    .and_then(Value::as_bool);
                let raw_endpoints: Vec<String> = item
                    .get("supported_endpoints")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                out.push(SubscriptionModelRecord {
                    id: id.to_string(),
                    display_name,
                    source: "provider_discovered".to_string(),
                    context_window,
                    supports_vision,
                    supports_tools,
                    supported_apis: map_supported_endpoints(&raw_endpoints),
                    available: true,
                    aliases: Vec::new(),
                });
            }
            Ok(dedupe_models(out))
        })
    }

    fn query_quota<'a>(
        &'a self,
        account: &'a SubscriptionAccount,
        tokens: &'a SubscriptionTokenSet,
        now_secs: f64,
    ) -> BoxFuture<'a, Result<SubscriptionQuota, AdapterError>> {
        Box::pin(async move {
            let eps = resolve_endpoints(account)?;
            fetch_copilot_quota(&eps, &tokens.access_token, now_secs).await
        })
    }
}

async fn fetch_copilot_session(
    eps: &CopilotEndpoints,
    github_token: &str,
) -> Result<Result<(String, f64, Option<String>), RefreshOutcome>, AdapterError> {
    let mut headers = copilot_headers();
    headers.push(("authorization".to_string(), format!("token {github_token}")));
    let resp = adapter_http(
        Method::GET,
        &format!("{}/copilot_internal/v2/token", eps.api_base),
        &headers,
        None,
        ADAPTER_HTTP_TIMEOUT,
    )
    .await?;

    if resp.status == 401 {
        return Ok(Err(RefreshOutcome::Revoked {
            reason: format!(
                "Copilot session token rejected (HTTP 401): {}",
                extract_error_summary(&resp.body, resp.status)
            ),
        }));
    }
    if resp.status == 403 {
        return Ok(Err(RefreshOutcome::ReauthRequired {
            reason: format!(
                "Copilot access forbidden (HTTP 403): {}",
                extract_error_summary(&resp.body, resp.status)
            ),
        }));
    }
    ensure_success_status(resp.status, &resp.headers, &resp.body)?;
    let val: Value = serde_json::from_slice(&resp.body)
        .map_err(|e| AdapterError::InvalidResponse(format!("invalid Copilot session JSON: {e}")))?;
    let tok = val
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AdapterError::InvalidResponse("Copilot session missing token".into()))?
        .to_string();
    let expires_at = val
        .get("expires_at")
        .and_then(Value::as_f64)
        .ok_or_else(|| {
            AdapterError::InvalidResponse("Copilot session missing expires_at".into())
        })?;
    let api_base = val
        .get("endpoints")
        .and_then(|e| e.get("api"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim_end_matches('/').to_string());
    Ok(Ok((tok, expires_at, api_base)))
}

async fn fetch_copilot_quota(
    eps: &CopilotEndpoints,
    github_token: &str,
    now_secs: f64,
) -> Result<SubscriptionQuota, AdapterError> {
    let mut headers = copilot_headers();
    headers.push(("authorization".to_string(), format!("token {github_token}")));
    let resp = adapter_http(
        Method::GET,
        &format!("{}/copilot_internal/user", eps.api_base),
        &headers,
        None,
        ADAPTER_HTTP_TIMEOUT,
    )
    .await?;
    ensure_success_status(resp.status, &resp.headers, &resp.body)?;

    let val: Value = serde_json::from_slice(&resp.body)
        .map_err(|e| AdapterError::InvalidResponse(format!("invalid Copilot quota JSON: {e}")))?;
    let raw_plan = val
        .get("copilot_plan")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_sku = val
        .get("access_type_sku")
        .and_then(Value::as_str)
        .unwrap_or("");
    let plan_type = map_copilot_plan_label(raw_plan, raw_sku);

    let default_reset = val
        .get("quota_reset_date_utc")
        .or_else(|| val.get("quota_reset_date"))
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_unix_secs);

    let Some(snaps) = val.get("quota_snapshots").and_then(Value::as_object) else {
        return Ok(SubscriptionQuota {
            plan_type,
            source: "copilot_internal_user".to_string(),
            updated_at: Some(now_secs),
            known: false,
            ..SubscriptionQuota::default()
        });
    };

    let mut windows = Vec::new();
    for (id, label) in [
        ("premium_interactions", "Premium requests"),
        ("chat", "Chat requests"),
        ("completions", "Completions"),
    ] {
        let Some(snap) = snaps.get(id).and_then(Value::as_object) else {
            continue;
        };
        let reset_at = parse_copilot_num(snap.get("quota_reset_at"))
            .filter(|n| *n > 0.0)
            .or(default_reset);
        let unlimited = snap
            .get("unlimited")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let has_quota = snap.get("has_quota").and_then(Value::as_bool);

        if unlimited {
            if id == "premium_interactions" && has_quota == Some(false) {
                windows.push(SubscriptionQuotaWindow {
                    name: label.to_string(),
                    used_percent: Some(100.0),
                    remaining: Some(0.0),
                    used: None,
                    limit: None,
                    unit: "percent".to_string(),
                    period: Some("month".to_string()),
                    reset_at,
                    unlimited: false,
                    stale: reset_at.is_some_and(|r| r <= now_secs),
                    known: true,
                });
            } else {
                windows.push(SubscriptionQuotaWindow {
                    name: label.to_string(),
                    used_percent: Some(0.0),
                    remaining: None,
                    used: None,
                    limit: None,
                    unit: "unlimited".to_string(),
                    period: Some("month".to_string()),
                    reset_at,
                    unlimited: true,
                    stale: false,
                    known: true,
                });
            }
            continue;
        }

        let ent = parse_copilot_num(snap.get("entitlement"));
        if ent.is_some_and(|e| e <= 0.0) {
            continue;
        }
        let rem = parse_copilot_num(snap.get("quota_remaining"));
        let pct_rem = snap.get("percent_remaining").and_then(Value::as_f64);

        if let (Some(limit), Some(remaining)) = (ent, rem) {
            let clamped_rem = remaining.max(0.0);
            let used = (limit - clamped_rem).max(0.0);
            let used_pct = (100.0 * used / limit).clamp(0.0, 100.0);
            windows.push(SubscriptionQuotaWindow {
                name: label.to_string(),
                used_percent: Some(used_pct),
                remaining: Some(clamped_rem),
                used: Some(used),
                limit: Some(limit),
                unit: "requests".to_string(),
                period: Some("month".to_string()),
                reset_at,
                unlimited: false,
                stale: reset_at.is_some_and(|r| r <= now_secs),
                known: true,
            });
        } else if let Some(pct) = pct_rem {
            let used_pct = (100.0 - pct).clamp(0.0, 100.0);
            let rem_pct = pct.clamp(0.0, 100.0);
            windows.push(SubscriptionQuotaWindow {
                name: label.to_string(),
                used_percent: Some(used_pct),
                remaining: Some(rem_pct),
                used: Some(used_pct),
                limit: Some(100.0),
                unit: "percent".to_string(),
                period: Some("month".to_string()),
                reset_at,
                unlimited: false,
                stale: reset_at.is_some_and(|r| r <= now_secs),
                known: true,
            });
        }
    }

    let primary = windows
        .iter()
        .find(|w| w.name == "Premium requests" && !w.unlimited)
        .or_else(|| windows.iter().find(|w| !w.unlimited));

    let (remaining, used, limit, unit, reset_at, known, stale) = match primary {
        Some(w) => (
            w.remaining,
            w.used,
            w.limit,
            Some(w.unit.clone()),
            w.reset_at,
            w.known,
            w.stale,
        ),
        None => {
            let any_unlimited = windows.iter().any(|w| w.unlimited);
            (
                None,
                None,
                None,
                any_unlimited.then(|| "unlimited".to_string()),
                default_reset,
                any_unlimited,
                false,
            )
        }
    };

    Ok(SubscriptionQuota {
        remaining,
        used,
        limit,
        unit,
        period: Some("month".to_string()),
        reset_at,
        plan_type,
        source: "copilot_internal_user".to_string(),
        updated_at: Some(now_secs),
        stale,
        last_error: None,
        windows,
        known,
    })
}
