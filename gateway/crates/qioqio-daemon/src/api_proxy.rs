//! CLIProxyAPI-style unified local OpenAI & Anthropic API proxy on `qioqiod`.
//!
//! Exposes standard loopback endpoints so any coding agent (Claude Code, Codex CLI,
//! OpenCode, Cursor, QioQio Harness, `curl`) can consume QioQio's OAuth subscriptions
//! (`openai_chatgpt`, `claude_oauth`, `openai_siwc`, `copilot`) and Keychain-backed
//! API-key providers through one standard local base URL:
//! - `GET  /v1/models`
//! - `POST /v1/chat/completions` (streaming SSE & non-streaming JSON)
//! - `POST /v1/responses` (OpenAI Responses / Codex Backend pass-through)
//! - `POST /v1/messages` (Anthropic Messages pass-through + OpenAI/Codex translation)

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, Method, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use qioqio_contract::{ProviderProtocol, SubscriptionAccount, SubscriptionAuthStatus};
use qioqio_policy::providers::ProviderMeta;
use serde_json::{Value, json};

use crate::adapters::claude_oauth::CLAUDE_OAUTH_BETA_HEADER;
use crate::api_proxy_translate::{
    anthropic_messages_to_openai_chat, convert_openai_chat_response_to_anthropic,
    convert_openai_chat_to_responses, is_forbidden_antigravity_id, responses_to_openai_chat,
};
use crate::providers::scrub_secrets;
use crate::subscriptions::ScopedSubscriptionCredentialReader;
use crate::supervisor::DaemonRuntime;

pub const MAX_PROXY_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_CODEX_BACKEND_BASE: &str = "https://chatgpt.com/backend-api/codex";
const DEFAULT_CODEX_VERSION: &str = "0.169.1";
const DEFAULT_ANTHROPIC_BASE: &str = "https://api.anthropic.com";
const DEFAULT_OPENAI_BASE: &str = "https://api.openai.com/v1";

pub type ProxyBoxBody =
    http_body_util::combinators::UnsyncBoxBody<Bytes, std::convert::Infallible>;

fn full_body(bytes: Bytes) -> ProxyBoxBody {
    Full::new(bytes).boxed_unsync()
}

fn load_provider_raw_key(rt: &Arc<DaemonRuntime>, provider_id: &str) -> Result<Option<String>, String> {
    let reader = rt.key_store.scoped_reader(provider_id);
    Ok(reader
        .read_key(provider_id)?
        .map(|sec| sec.expose_secret().to_string()))
}

fn unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn unix_secs_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn openai_error_response(
    status: StatusCode,
    message: &str,
    err_type: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let payload = json!({
        "error": {
            "message": message,
            "type": err_type,
            "code": status.as_u16(),
        }
    });
    json_raw_response(status, payload, cors)
}

fn json_raw_response(
    status: StatusCode,
    body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(cors) = cors {
        for (k, v) in cors {
            builder = builder.header(k, v);
        }
    }
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
    builder.body(full_body(bytes)).unwrap()
}

fn build_http_client() -> wreq::Client {
    wreq::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| wreq::Client::new())
}

#[derive(Debug, Clone)]
enum ProxyTarget {
    Subscription {
        account: Box<SubscriptionAccount>,
        effective_model: String,
    },
    Provider {
        meta: Box<ProviderMeta>,
        effective_model: String,
    },
}

fn strip_explicit_prefix(
    raw_model: &str,
    subs: &[SubscriptionAccount],
    providers: &[ProviderMeta],
) -> (Option<String>, String) {
    let trimmed = raw_model.trim();
    if let Some(rest) = trimmed.strip_prefix("sub:")
        && let Some((sub_id, model)) = rest.split_once('/')
    {
        return (Some(format!("sub:{sub_id}")), model.to_string());
    }
    if let Some((prefix, rest)) = trimmed.split_once('/') {
        let p_low = prefix.to_ascii_lowercase();
        if p_low == "codex" || p_low == "chatgpt" || p_low == "openai_chatgpt" {
            return (Some("adapter:openai_chatgpt".to_string()), rest.to_string());
        }
        if p_low == "claude-oauth" || p_low == "claude_oauth" {
            return (Some("adapter:claude_oauth".to_string()), rest.to_string());
        }
        if subs.iter().any(|s| s.id.eq_ignore_ascii_case(prefix)) {
            return (Some(format!("sub:{prefix}")), rest.to_string());
        }
        // Keep OpenRouter's own `org/model` slug intact if `prefix` is not a direct non-openrouter provider ID,
        // or if the provider IS `openrouter` and the model is `openrouter/free` keep it as `openrouter/free`.
        if let Some(prov) = providers
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(prefix) && p.enabled)
        {
            if prov.id.eq_ignore_ascii_case("openrouter") {
                return (Some(format!("prov:{}", prov.id)), trimmed.to_string());
            }
            return (Some(format!("prov:{}", prov.id)), rest.to_string());
        }
    }
    (None, trimmed.to_string())
}

fn is_subscription_usable(sub: &SubscriptionAccount) -> bool {
    sub.enabled
        && sub.token_stored
        && matches!(
            sub.auth_status,
            SubscriptionAuthStatus::Active
                | SubscriptionAuthStatus::Expiring
                | SubscriptionAuthStatus::Expired
        )
}

fn model_looks_claude(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("claude") || m.contains("/claude")
}

fn model_looks_openai_codex(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("gpt-")
        || m.starts_with("codex")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("codex")
}

fn model_looks_gemini(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("gemini")
}

enum ProxyResolveError {
    Forbidden(String),
    Unavailable(String),
}

impl ProxyResolveError {
    fn into_response(self, cors: Option<Vec<(&'static str, String)>>) -> Response<ProxyBoxBody> {
        match self {
            Self::Forbidden(msg) => {
                openai_error_response(StatusCode::FORBIDDEN, &msg, "permission_error", cors)
            }
            Self::Unavailable(msg) => openai_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &msg,
                "configuration_error",
                cors,
            ),
        }
    }
}

fn resolve_proxy_target(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    raw_model: &str,
    prefer_anthropic: bool,
) -> Result<ProxyTarget, ProxyResolveError> {
    let header_account = headers
        .get("x-qioqio-account")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let header_provider = headers
        .get("x-qioqio-provider")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if is_forbidden_antigravity_id(raw_model)
        || header_account.is_some_and(is_forbidden_antigravity_id)
        || header_provider.is_some_and(is_forbidden_antigravity_id)
    {
        return Err(ProxyResolveError::Forbidden(
            "Antigravity reverse-proxy is prohibited; use official `agy acp` directly.".to_string(),
        ));
    }

    let now = unix_secs();
    let subs: Vec<SubscriptionAccount> = rt
        .subscriptions
        .list(now)
        .into_iter()
        .filter(|s| {
            is_subscription_usable(s)
                && !is_forbidden_antigravity_id(&s.id)
                && !is_forbidden_antigravity_id(&s.adapter_id)
                && !is_forbidden_antigravity_id(&s.provider_id)
        })
        .collect();

    let providers: Vec<ProviderMeta> = rt
        .plane
        .providers()
        .map(|reg| {
            reg.list()
                .into_iter()
                .filter(|p| {
                    p.enabled
                        && (p.local || reg.key_stored(&p.id))
                        && !is_forbidden_antigravity_id(&p.id)
                        && !is_forbidden_antigravity_id(&p.name)
                        && !is_forbidden_antigravity_id(&p.base_url)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let (prefix_hint, model_clean) = strip_explicit_prefix(raw_model, &subs, &providers);
    let effective_model = if model_clean.is_empty() {
        "gpt-5.3-codex".to_string()
    } else {
        model_clean
    };

    // 1. Explicit header selection
    if let Some(acc_id) = header_account {
        if let Some(acc) = subs.iter().find(|s| s.id == acc_id) {
            return Ok(ProxyTarget::Subscription {
                account: Box::new(acc.clone()),
                effective_model,
            });
        }
        return Err(ProxyResolveError::Unavailable(format!(
            "requested X-QioQio-Account '{acc_id}' is not connected or enabled"
        )));
    }
    if let Some(prov_id) = header_provider {
        if let Some(meta) = providers.iter().find(|p| p.id == prov_id) {
            return Ok(ProxyTarget::Provider {
                meta: Box::new(meta.clone()),
                effective_model,
            });
        }
        return Err(ProxyResolveError::Unavailable(format!(
            "requested X-QioQio-Provider '{prov_id}' is not configured or has no key"
        )));
    }

    // 2. Explicit model prefix (`codex/...`, `claude-oauth/...`, `sub:<id>/...`, `<provider>/<model>`)
    if let Some(hint) = prefix_hint {
        if let Some(sub_id) = hint.strip_prefix("sub:")
            && let Some(acc) = subs.iter().find(|s| s.id.eq_ignore_ascii_case(sub_id))
        {
            return Ok(ProxyTarget::Subscription {
                account: Box::new(acc.clone()),
                effective_model,
            });
        }
        if let Some(adapter_id) = hint.strip_prefix("adapter:")
            && let Some(acc) = subs.iter().find(|s| s.adapter_id == adapter_id)
        {
            return Ok(ProxyTarget::Subscription {
                account: Box::new(acc.clone()),
                effective_model,
            });
        }
        if let Some(prov_id) = hint.strip_prefix("prov:")
            && let Some(meta) = providers.iter().find(|p| p.id.eq_ignore_ascii_case(prov_id))
        {
            return Ok(ProxyTarget::Provider {
                meta: Box::new(meta.clone()),
                effective_model,
            });
        }
    }

    // 3. Exact model match in Subscription accounts' available / discovered models
    if let Some(acc) = subs.iter().find(|s| {
        s.available_models.iter().any(|m| m == &effective_model)
            || s.discovered_models
                .iter()
                .any(|m| m.available && m.id == effective_model)
    }) {
        return Ok(ProxyTarget::Subscription {
            account: Box::new(acc.clone()),
            effective_model,
        });
    }

    // 4. Exact model match in Provider discovered_models
    if let Some(meta) = providers.iter().find(|p| {
        p.discovered_models
            .as_ref()
            .is_some_and(|ms| ms.iter().any(|m| m == &effective_model))
    }) {
        return Ok(ProxyTarget::Provider {
            meta: Box::new(meta.clone()),
            effective_model,
        });
    }

    // 5. Family heuristic: Subscription accounts first (CLIProxyAPI-style OAuth priority), then Providers
    if model_looks_claude(&effective_model) || prefer_anthropic {
        if let Some(acc) = subs.iter().find(|s| s.adapter_id == "claude_oauth") {
            return Ok(ProxyTarget::Subscription {
                account: Box::new(acc.clone()),
                effective_model,
            });
        }
        if let Some(meta) = providers
            .iter()
            .find(|p| p.protocol == ProviderProtocol::Anthropic || p.id.contains("anthropic"))
        {
            return Ok(ProxyTarget::Provider {
                meta: Box::new(meta.clone()),
                effective_model,
            });
        }
    }

    if model_looks_openai_codex(&effective_model) {
        if let Some(acc) = subs
            .iter()
            .find(|s| s.adapter_id == "openai_chatgpt" || s.adapter_id == "openai_siwc")
        {
            return Ok(ProxyTarget::Subscription {
                account: Box::new(acc.clone()),
                effective_model,
            });
        }
        if let Some(meta) = providers.iter().find(|p| p.id.contains("openai")) {
            return Ok(ProxyTarget::Provider {
                meta: Box::new(meta.clone()),
                effective_model,
            });
        }
    }

    if model_looks_gemini(&effective_model)
        && let Some(meta) = providers
            .iter()
            .find(|p| p.protocol == ProviderProtocol::Gemini || p.id.contains("gemini"))
    {
        return Ok(ProxyTarget::Provider {
            meta: Box::new(meta.clone()),
            effective_model,
        });
    }

    let m_low = effective_model.to_ascii_lowercase();
    for (needle, provider_hints) in [
        ("deepseek", &["deepseek"][..]),
        ("glm", &["zhipu", "bigmodel", "glm", "claude-code-settings"][..]),
        ("minimax", &["minimax"][..]),
        ("kimi", &["moonshot", "kimi"][..]),
        ("moonshot", &["moonshot", "kimi"][..]),
        ("qwen", &["qwen", "dashscope", "ollama"][..]),
    ] {
        if m_low.contains(needle)
            && let Some(meta) = providers.iter().find(|p| {
                let id_l = p.id.to_ascii_lowercase();
                let name_l = p.name.to_ascii_lowercase();
                let url_l = p.base_url.to_ascii_lowercase();
                provider_hints
                    .iter()
                    .any(|h| id_l.contains(h) || name_l.contains(h) || url_l.contains(h))
            })
        {
            return Ok(ProxyTarget::Provider {
                meta: Box::new(meta.clone()),
                effective_model,
            });
        }
    }

    if effective_model.contains('/')
        && let Some(meta) = providers.iter().find(|p| p.id.contains("openrouter"))
    {
        return Ok(ProxyTarget::Provider {
            meta: Box::new(meta.clone()),
            effective_model,
        });
    }

    // 6. Fallback to first usable Subscription or Provider
    if let Some(acc) = subs.first() {
        return Ok(ProxyTarget::Subscription {
            account: Box::new(acc.clone()),
            effective_model,
        });
    }
    if let Some(meta) = providers.first() {
        return Ok(ProxyTarget::Provider {
            meta: Box::new(meta.clone()),
            effective_model,
        });
    }

    Err(ProxyResolveError::Unavailable(
        "no active OAuth subscription or configured provider with API key found in qioqiod; add one in Providers & Accounts"
            .to_string(),
    ))
}

/// Entry point called by `control.rs` for `/v1/*` requests (after Host & auth validation).
pub async fn handle_v1_proxy_request(
    rt: Arc<DaemonRuntime>,
    method: Method,
    path: String,
    headers: HeaderMap,
    req: http::Request<Incoming>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let trimmed_path = path.trim_end_matches('/');
    match (method, trimmed_path) {
        (Method::GET, "/v1/models") => handle_list_models(&rt, cors),
        (Method::POST, "/v1/chat/completions") => {
            let body = match read_json_body(req).await {
                Ok(v) => v,
                Err((st, msg)) => return openai_error_response(st, &msg, "invalid_request_error", cors),
            };
            handle_chat_completions(&rt, &headers, body, cors).await
        }
        (Method::POST, "/v1/responses") => {
            let body = match read_json_body(req).await {
                Ok(v) => v,
                Err((st, msg)) => return openai_error_response(st, &msg, "invalid_request_error", cors),
            };
            handle_responses(&rt, &headers, body, cors).await
        }
        (Method::POST, "/v1/messages") => {
            let body = match read_json_body(req).await {
                Ok(v) => v,
                Err((st, msg)) => return openai_error_response(st, &msg, "invalid_request_error", cors),
            };
            handle_anthropic_messages(&rt, &headers, body, cors).await
        }
        _ => openai_error_response(
            StatusCode::NOT_FOUND,
            &format!("unsupported local proxy route: {trimmed_path}"),
            "invalid_request_error",
            cors,
        ),
    }
}

async fn read_json_body(req: http::Request<Incoming>) -> Result<Value, (StatusCode, String)> {
    let limited = Limited::new(req.into_body(), MAX_PROXY_BODY_BYTES);
    let collected = limited.collect().await.map_err(|_| {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body exceeds 32 MiB proxy limit".to_string(),
        )
    })?;
    let bytes = collected.to_bytes();
    serde_json::from_slice::<Value>(&bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("invalid JSON request body: {e}"),
        )
    })
}

fn handle_list_models(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let now = unix_secs();
    let created = unix_secs_u64();
    let mut seen = BTreeSet::new();
    let mut data = Vec::new();

    let mut push_model = |id: String, owned_by: &str, source_kind: &str| {
        if !id.trim().is_empty() && seen.insert(id.clone()) {
            data.push(json!({
                "id": id,
                "object": "model",
                "created": created,
                "owned_by": owned_by,
                "qioqio_source": source_kind,
            }));
        }
    };

    for sub in rt.subscriptions.list(now) {
        if !is_subscription_usable(&sub)
            || is_forbidden_antigravity_id(&sub.id)
            || is_forbidden_antigravity_id(&sub.adapter_id)
        {
            continue;
        }
        let owner = format!("subscription:{}", sub.adapter_id);
        let mut any = false;
        for m in &sub.available_models {
            push_model(m.clone(), &owner, "oauth_subscription");
            any = true;
        }
        for rec in &sub.discovered_models {
            if rec.available {
                push_model(rec.id.clone(), &owner, "oauth_subscription");
                any = true;
            }
        }
        if !any {
            let defaults: &[&str] = match sub.adapter_id.as_str() {
                "openai_chatgpt" | "openai_siwc" => {
                    &["gpt-5.4", "gpt-5.3-codex", "gpt-5.2-codex", "gpt-5-codex"]
                }
                "claude_oauth" => &[
                    "claude-sonnet-4-6",
                    "claude-opus-4-6",
                    "claude-haiku-4-5",
                ],
                "copilot" | "github_copilot" => &["gpt-4.1", "claude-sonnet-4"],
                _ => &[],
            };
            for d in defaults {
                push_model((*d).to_string(), &owner, "oauth_subscription");
            }
        }
    }

    if let Some(reg) = rt.plane.providers() {
        for p in reg.list() {
            if !p.enabled
                || (!p.local && !reg.key_stored(&p.id))
                || is_forbidden_antigravity_id(&p.id)
                || is_forbidden_antigravity_id(&p.name)
            {
                continue;
            }
            let owner = format!("provider:{}", p.id);
            let mut any = false;
            if let Some(ref discovered) = p.discovered_models {
                for m in discovered {
                    push_model(m.clone(), &owner, "api_key_provider");
                    any = true;
                }
            }
            if !any {
                push_model(format!("{}/default", p.id), &owner, "api_key_provider");
            }
        }
    }

    json_raw_response(
        StatusCode::OK,
        json!({
            "object": "list",
            "data": data,
        }),
        cors,
    )
}

async fn load_fresh_subscription_tokens(
    rt: &Arc<DaemonRuntime>,
    account: &SubscriptionAccount,
) -> Result<(SubscriptionAccount, crate::adapters::SubscriptionTokenSet), String> {
    let now = unix_secs();
    // Best-effort proactive refresh when expiring within 120s (ignore if no refresh_token)
    let effective_acc = match rt.subscriptions.ensure_fresh(&account.id, 120.0, now).await {
        Ok(refreshed) => refreshed,
        Err(_) => account.clone(),
    };
    let reader = ScopedSubscriptionCredentialReader::new(&effective_acc.id, Arc::clone(&rt.keychain));
    let tokens = reader
        .read_token_set(&effective_acc.id)?
        .ok_or_else(|| format!("subscription '{}' has no token in keychain", effective_acc.id))?;
    Ok((effective_acc, tokens))
}

// Apply the selected provider's limit before protocol translation, preserving
// any smaller budget requested by the caller (including streaming requests).
fn cap_provider_output(body: &mut Value, meta: &ProviderMeta, model: &str, default_key: &str) {
    let Some(cap) = meta.model_limits.get(model).and_then(|v| v.max_output_tokens) else {
        return;
    };
    let Some(obj) = body.as_object_mut() else { return };
    let mut keys = vec![default_key];
    if default_key == "max_tokens" && obj.contains_key("max_completion_tokens") {
        if !obj.contains_key(default_key) {
            keys.clear();
        }
        keys.push("max_completion_tokens");
    }
    for key in keys {
        let limit = obj.get(key).and_then(Value::as_u64).unwrap_or(u64::from(cap));
        obj.insert(key.to_owned(), json!(limit.min(u64::from(cap))));
    }
}

async fn handle_chat_completions(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    mut body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let raw_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let target = match resolve_proxy_target(rt, headers, &raw_model, false) {
        Ok(t) => t,
        Err(err) => return err.into_response(cors),
    };

    match target {
        ProxyTarget::Subscription {
            account,
            effective_model,
        } => {
            let (acc, tokens) = match load_fresh_subscription_tokens(rt, &account).await {
                Ok(pair) => pair,
                Err(msg) => {
                    return openai_error_response(
                        StatusCode::UNAUTHORIZED,
                        &msg,
                        "authentication_error",
                        cors,
                    );
                }
            };
            let secret_refs: Vec<&str> = tokens.secret_slices();
            match acc.adapter_id.as_str() {
                "openai_chatgpt" => {
                    forward_chat_via_codex_responses(
                        &acc,
                        &tokens.access_token,
                        &secret_refs,
                        &effective_model,
                        &body,
                        stream,
                        cors,
                    )
                    .await
                }
                "claude_oauth" => {
                    let base = acc
                        .adapter_config
                        .get("apiBaseUrl")
                        .map(|s| s.trim().trim_end_matches('/').to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE.to_string());
                    forward_chat_via_anthropic_messages(
                        &base,
                        AnthropicAuth::OAuthBearer(&tokens.access_token),
                        &secret_refs,
                        &effective_model,
                        &body,
                        stream,
                        cors,
                    )
                    .await
                }
                _ => {
                    let base = acc
                        .adapter_config
                        .get("apiBaseUrl")
                        .or(tokens.session_api_base.as_ref())
                        .map(|s| s.trim().trim_end_matches('/').to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| DEFAULT_OPENAI_BASE.to_string());
                    let bearer = tokens
                        .session_token
                        .as_deref()
                        .unwrap_or(&tokens.access_token);
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert("model".to_string(), Value::String(effective_model));
                    }
                    let url = join_openai_path(&base, "/chat/completions");
                    forward_raw_openai_json(
                        &url,
                        Some(&format!("Bearer {bearer}")),
                        &[],
                        &secret_refs,
                        &body,
                        cors,
                    )
                    .await
                }
            }
        }
        ProxyTarget::Provider {
            meta,
            effective_model,
        } => {
            cap_provider_output(&mut body, &meta, &effective_model, "max_tokens");
            let raw_key = if meta.local {
                None
            } else {
                match load_provider_raw_key(rt, &meta.id) {
                    Ok(k) => k,
                    Err(e) => {
                        return openai_error_response(
                            StatusCode::UNAUTHORIZED,
                            &format!("provider '{}' key load failed: {e}", meta.id),
                            "authentication_error",
                            cors,
                        );
                    }
                }
            };
            let secret_refs: Vec<&str> = raw_key.as_deref().into_iter().collect();
            if meta.protocol == ProviderProtocol::Anthropic {
                let Some(key) = raw_key.as_deref() else {
                    return openai_error_response(
                        StatusCode::UNAUTHORIZED,
                        &format!("Anthropic provider '{}' has no API key", meta.id),
                        "authentication_error",
                        cors,
                    );
                };
                forward_chat_via_anthropic_messages(
                    meta.base_url.trim_end_matches('/'),
                    AnthropicAuth::ApiKey(key),
                    &secret_refs,
                    &effective_model,
                    &body,
                    stream,
                    cors,
                )
                .await
            } else {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(effective_model));
                }
                let url = join_openai_path(&meta.base_url, "/chat/completions");
                let auth = raw_key.as_deref().map(|k| format!("Bearer {k}"));
                forward_raw_openai_json(&url, auth.as_deref(), &[], &secret_refs, &body, cors)
                    .await
            }
        }
    }
}

async fn handle_responses(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    mut body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let raw_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client_wants_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let target = match resolve_proxy_target(rt, headers, &raw_model, false) {
        Ok(t) => t,
        Err(err) => return err.into_response(cors),
    };

    match target {
        ProxyTarget::Subscription {
            account,
            effective_model,
        } => {
            let (acc, tokens) = match load_fresh_subscription_tokens(rt, &account).await {
                Ok(pair) => pair,
                Err(msg) => {
                    return openai_error_response(
                        StatusCode::UNAUTHORIZED,
                        &msg,
                        "authentication_error",
                        cors,
                    );
                }
            };
            let secret_refs: Vec<&str> = tokens.secret_slices();
            if acc.adapter_id == "claude_oauth" {
                let chat_body = responses_to_openai_chat(&body, &effective_model);
                let base = acc
                    .adapter_config
                    .get("apiBaseUrl")
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE.to_string());
                let chat_resp = forward_chat_via_anthropic_messages(
                    &base,
                    AnthropicAuth::OAuthBearer(&tokens.access_token),
                    &secret_refs,
                    &effective_model,
                    &chat_body,
                    false,
                    None,
                )
                .await;
                return convert_openai_chat_to_responses(
                    chat_resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await;
            }
            if let Some(obj) = body.as_object_mut() {
                obj.insert("model".to_string(), Value::String(effective_model.clone()));
                if acc.adapter_id == "openai_chatgpt" {
                    obj.insert("store".to_string(), Value::Bool(false));
                }
            }
            if acc.adapter_id == "openai_chatgpt" {
                let base = acc
                    .adapter_config
                    .get("backendBaseUrl")
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_CODEX_BACKEND_BASE.to_string());
                let ver = acc
                    .adapter_config
                    .get("clientVersion")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_CODEX_VERSION.to_string());
                let mut extra = vec![
                    ("originator".to_string(), "codex_cli_rs".to_string()),
                    ("user-agent".to_string(), format!("codex_cli_rs/{ver}")),
                    ("version".to_string(), ver),
                ];
                if let Some(aid) = acc
                    .adapter_config
                    .get("chatgptAccountId")
                    .filter(|s| !s.trim().is_empty())
                {
                    extra.push(("chatgpt-account-id".to_string(), aid.clone()));
                }
                let url = format!("{base}/responses");
                forward_raw_openai_json(
                    &url,
                    Some(&format!("Bearer {}", tokens.access_token)),
                    &extra,
                    &secret_refs,
                    &body,
                    cors,
                )
                .await
            } else {
                let base = acc
                    .adapter_config
                    .get("apiBaseUrl")
                    .or(tokens.session_api_base.as_ref())
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_OPENAI_BASE.to_string());
                let bearer = tokens
                    .session_token
                    .as_deref()
                    .unwrap_or(&tokens.access_token);
                if acc.adapter_id == "openai_siwc" {
                    let url = join_openai_path(&base, "/responses");
                    forward_raw_openai_json(
                        &url,
                        Some(&format!("Bearer {bearer}")),
                        &[],
                        &secret_refs,
                        &body,
                        cors,
                    )
                    .await
                } else {
                    let chat_body = responses_to_openai_chat(&body, &effective_model);
                    let url = join_openai_path(&base, "/chat/completions");
                    let chat_resp = forward_raw_openai_json(
                        &url,
                        Some(&format!("Bearer {bearer}")),
                        &[],
                        &secret_refs,
                        &chat_body,
                        None,
                    )
                    .await;
                    convert_openai_chat_to_responses(
                        chat_resp,
                        &effective_model,
                        client_wants_stream,
                        cors,
                    )
                    .await
                }
            }
        }
        ProxyTarget::Provider {
            meta,
            effective_model,
        } => {
            cap_provider_output(&mut body, &meta, &effective_model, "max_output_tokens");
            let raw_key = if meta.local {
                None
            } else {
                load_provider_raw_key(rt, &meta.id).ok().flatten()
            };
            let secret_refs: Vec<&str> = raw_key.as_deref().into_iter().collect();
            if meta.protocol == ProviderProtocol::Anthropic {
                let Some(key) = raw_key.as_deref() else {
                    return openai_error_response(
                        StatusCode::UNAUTHORIZED,
                        &format!("Anthropic provider '{}' has no API key", meta.id),
                        "authentication_error",
                        cors,
                    );
                };
                let chat_body = responses_to_openai_chat(&body, &effective_model);
                let chat_resp = forward_chat_via_anthropic_messages(
                    meta.base_url.trim_end_matches('/'),
                    AnthropicAuth::ApiKey(key),
                    &secret_refs,
                    &effective_model,
                    &chat_body,
                    false,
                    None,
                )
                .await;
                return convert_openai_chat_to_responses(
                    chat_resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await;
            }
            let native_responses = meta.protocol == ProviderProtocol::OpenaiResponses
                || meta.base_url.to_ascii_lowercase().contains("api.openai.com");
            if native_responses {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(effective_model));
                }
                let url = join_openai_path(&meta.base_url, "/responses");
                let auth = raw_key.as_deref().map(|k| format!("Bearer {k}"));
                forward_raw_openai_json(&url, auth.as_deref(), &[], &secret_refs, &body, cors)
                    .await
            } else {
                let chat_body = responses_to_openai_chat(&body, &effective_model);
                let url = join_openai_path(&meta.base_url, "/chat/completions");
                let auth = raw_key.as_deref().map(|k| format!("Bearer {k}"));
                let chat_resp =
                    forward_raw_openai_json(&url, auth.as_deref(), &[], &secret_refs, &chat_body, None)
                        .await;
                convert_openai_chat_to_responses(
                    chat_resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await
            }
        }
    }
}

async fn handle_anthropic_messages(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    mut body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let raw_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client_wants_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let target = match resolve_proxy_target(rt, headers, &raw_model, true) {
        Ok(t) => t,
        Err(err) => return err.into_response(cors),
    };

    let incoming_ver = headers
        .get("anthropic-version")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("2023-06-01")
        .to_string();

    match target {
        ProxyTarget::Subscription {
            account,
            effective_model,
        } => {
            let (acc, tokens) = match load_fresh_subscription_tokens(rt, &account).await {
                Ok(pair) => pair,
                Err(msg) => {
                    return openai_error_response(
                        StatusCode::UNAUTHORIZED,
                        &msg,
                        "authentication_error",
                        cors,
                    );
                }
            };
            let secret_refs: Vec<&str> = tokens.secret_slices();
            if acc.adapter_id == "claude_oauth" {
                let base = acc
                    .adapter_config
                    .get("apiBaseUrl")
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE.to_string());
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(effective_model));
                }
                let url = join_anthropic_messages_url(&base);
                let mut beta_tokens: Vec<String> = Vec::new();
                let mut push_beta = |tok: &str| {
                    let trimmed = tok.trim();
                    if !trimmed.is_empty()
                        && !beta_tokens
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
                    {
                        beta_tokens.push(trimmed.to_string());
                    }
                };
                if let Some(incoming_beta) =
                    headers.get("anthropic-beta").and_then(|v| v.to_str().ok())
                {
                    for part in incoming_beta.split(',') {
                        push_beta(part);
                    }
                }
                for part in CLAUDE_OAUTH_BETA_HEADER.split(',') {
                    push_beta(part);
                }
                let extra = vec![
                    ("anthropic-version".to_string(), incoming_ver),
                    ("anthropic-beta".to_string(), beta_tokens.join(",")),
                ];
                forward_raw_openai_json(
                    &url,
                    Some(&format!("Bearer {}", tokens.access_token)),
                    &extra,
                    &secret_refs,
                    &body,
                    cors,
                )
                .await
            } else if acc.adapter_id == "openai_chatgpt" {
                let openai_body = anthropic_messages_to_openai_chat(&body, &effective_model);
                let resp = forward_chat_via_codex_responses(
                    &acc,
                    &tokens.access_token,
                    &secret_refs,
                    &effective_model,
                    &openai_body,
                    false,
                    None,
                )
                .await;
                convert_openai_chat_response_to_anthropic(
                    resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await
            } else {
                let openai_body = anthropic_messages_to_openai_chat(&body, &effective_model);
                let base = acc
                    .adapter_config
                    .get("apiBaseUrl")
                    .or(tokens.session_api_base.as_ref())
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_OPENAI_BASE.to_string());
                let bearer = tokens
                    .session_token
                    .as_deref()
                    .unwrap_or(&tokens.access_token);
                let url = join_openai_path(&base, "/chat/completions");
                let resp = forward_raw_openai_json(
                    &url,
                    Some(&format!("Bearer {bearer}")),
                    &[],
                    &secret_refs,
                    &openai_body,
                    None,
                )
                .await;
                convert_openai_chat_response_to_anthropic(
                    resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await
            }
        }
        ProxyTarget::Provider {
            meta,
            effective_model,
        } => {
            cap_provider_output(&mut body, &meta, &effective_model, "max_tokens");
            let raw_key = if meta.local {
                None
            } else {
                load_provider_raw_key(rt, &meta.id).ok().flatten()
            };
            let secret_refs: Vec<&str> = raw_key.as_deref().into_iter().collect();
            if meta.protocol == ProviderProtocol::Anthropic {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(effective_model));
                }
                let url = join_anthropic_messages_url(&meta.base_url);
                let mut extra = vec![("anthropic-version".to_string(), incoming_ver)];
                if let Some(ref key) = raw_key {
                    extra.push(("x-api-key".to_string(), key.clone()));
                }
                forward_raw_openai_json(&url, None, &extra, &secret_refs, &body, cors).await
            } else {
                let openai_body = anthropic_messages_to_openai_chat(&body, &effective_model);
                let url = join_openai_path(&meta.base_url, "/chat/completions");
                let auth = raw_key.as_deref().map(|k| format!("Bearer {k}"));
                let resp =
                    forward_raw_openai_json(&url, auth.as_deref(), &[], &secret_refs, &openai_body, None)
                        .await;
                convert_openai_chat_response_to_anthropic(
                    resp,
                    &effective_model,
                    client_wants_stream,
                    cors,
                )
                .await
            }
        }
    }
}

fn join_openai_path(base_url: &str, suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let suf = suffix.trim_start_matches('/');
    let seg = base.rsplit('/').next().unwrap_or("");
    let mut chars = seg.chars();
    let ends_versioned = matches!(chars.next(), Some('v' | 'V'))
        && chars.next().is_some_and(|c| c.is_ascii_digit());
    if ends_versioned || base.contains("/v1/") {
        format!("{base}/{suf}")
    } else {
        format!("{base}/v1/{suf}")
    }
}

fn join_anthropic_messages_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/v1/messages") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

async fn forward_raw_openai_json(
    url: &str,
    authorization: Option<&str>,
    extra_headers: &[(String, String)],
    secret_refs: &[&str],
    body: &Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let client = build_http_client();
    let payload = serde_json::to_vec(body).unwrap_or_default();
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .body(payload);
    if let Some(auth) = authorization {
        req = req.header("authorization", auth);
    }
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            let clean = scrub_secrets(&err.to_string(), secret_refs);
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                &format!("upstream request failed: {clean}"),
                "api_connection_error",
                cors,
            );
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, content_type);
    if let Some(cors) = cors {
        for (k, v) in cors {
            builder = builder.header(k, v);
        }
    }

    let stream = futures_util::stream::unfold(upstream.bytes_stream(), |mut inner| async move {
        match inner.next().await {
            Some(Ok(b)) => Some((Ok::<Frame<Bytes>, std::convert::Infallible>(Frame::data(b)), inner)),
            Some(Err(err)) => {
                eprintln!("api_proxy upstream stream aborted on error: {err}");
                None
            }
            None => None,
        }
    });
    builder
        .body(BodyExt::boxed_unsync(StreamBody::new(stream)))
        .unwrap()
}

/// Converts OpenAI `/v1/chat/completions` JSON into ChatGPT Codex Backend `/responses` payload.
fn chat_completions_to_codex_responses_payload(body: &Value, effective_model: &str) -> Value {
    let mut instructions_parts = Vec::new();
    let mut input_items = Vec::new();

    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let text = extract_text_content(msg.get("content"));
            match role {
                "system" | "developer" => {
                    if !text.is_empty() {
                        instructions_parts.push(text);
                    }
                }
                "assistant" => {
                    if !text.is_empty() {
                        input_items.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": text }],
                        }));
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            let call_id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("call_0");
                            if let Some(func) = tc.get("function")
                                && let Some(name) = func.get("name").and_then(Value::as_str)
                            {
                                let args = func
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .unwrap_or("{}");
                                input_items.push(json!({
                                    "type": "function_call",
                                    "call_id": call_id,
                                    "name": name,
                                    "arguments": args,
                                }));
                            }
                        }
                    }
                }
                "tool" => {
                    let call_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    input_items.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": text,
                    }));
                }
                _ => {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": [{ "type": "input_text", "text": text }],
                    }));
                }
            }
        }
    }

    let instructions = if instructions_parts.is_empty() {
        "You are a helpful AI assistant.".to_string()
    } else {
        instructions_parts.join("\n\n")
    };

    let mut payload = json!({
        "model": effective_model,
        "instructions": instructions,
        "input": input_items,
        "store": false,
        "stream": true,
    });

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let mapped: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                Some(json!({
                    "type": "function",
                    "name": f.get("name")?.as_str()?,
                    "description": f.get("description").and_then(Value::as_str).unwrap_or(""),
                    "parameters": f.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}})),
                }))
            })
            .collect();
        if !mapped.is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("tools".to_string(), Value::Array(mapped));
        }
    }

    payload
}

fn extract_text_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

async fn forward_chat_via_codex_responses(
    account: &SubscriptionAccount,
    access_token: &str,
    secret_refs: &[&str],
    effective_model: &str,
    chat_body: &Value,
    client_wants_stream: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let base = account
        .adapter_config
        .get("backendBaseUrl")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_BACKEND_BASE.to_string());
    let ver = account
        .adapter_config
        .get("clientVersion")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_VERSION.to_string());
    let url = format!("{base}/responses");
    let payload = chat_completions_to_codex_responses_payload(chat_body, effective_model);

    let client = build_http_client();
    let mut req = client
        .post(&url)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("authorization", format!("Bearer {access_token}"))
        .header("originator", "codex_cli_rs")
        .header("user-agent", format!("codex_cli_rs/{ver}"))
        .header("version", ver)
        .body(serde_json::to_vec(&payload).unwrap_or_default());

    if let Some(aid) = account
        .adapter_config
        .get("chatgptAccountId")
        .filter(|s| !s.trim().is_empty())
    {
        req = req.header("chatgpt-account-id", aid.as_str());
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            let clean = scrub_secrets(&err.to_string(), secret_refs);
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                &format!("Codex OAuth upstream failed: {clean}"),
                "api_connection_error",
                cors,
            );
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        let err_bytes = upstream.bytes().await.unwrap_or_default();
        let clean = scrub_secrets(&String::from_utf8_lossy(&err_bytes), secret_refs);
        return openai_error_response(status, &clean, "upstream_error", cors);
    }

    let raw_bytes = match upstream.bytes().await {
        Ok(b) => b,
        Err(err) => {
            let clean = scrub_secrets(&err.to_string(), secret_refs);
            return openai_error_response(StatusCode::BAD_GATEWAY, &clean, "api_connection_error", cors);
        }
    };

    let parsed = parse_codex_responses_sse(&String::from_utf8_lossy(&raw_bytes));
    let completion_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let created = unix_secs_u64();
    let has_tool_calls = !parsed.tool_calls.is_empty();
    let finish_reason = if has_tool_calls { "tool_calls" } else { "stop" };

    if client_wants_stream {
        let mut sse = String::new();
        let role_chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant" },
                "finish_reason": Value::Null,
            }],
        });
        sse.push_str(&format!("data: {role_chunk}\n\n"));
        for piece in &parsed.deltas {
            if piece.is_empty() {
                continue;
            }
            let chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": effective_model,
                "choices": [{
                    "index": 0,
                    "delta": { "content": piece },
                    "finish_reason": Value::Null,
                }],
            });
            sse.push_str(&format!("data: {chunk}\n\n"));
        }
        for (idx, (call_id, name, args)) in parsed.tool_calls.iter().enumerate() {
            let chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": effective_model,
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": idx,
                            "id": call_id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": args,
                            }
                        }]
                    },
                    "finish_reason": Value::Null,
                }],
            });
            sse.push_str(&format!("data: {chunk}\n\n"));
        }
        let finish_chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": finish_reason,
            }],
        });
        sse.push_str(&format!("data: {finish_chunk}\n\n"));
        sse.push_str("data: [DONE]\n\n");

        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(http::header::CONTENT_TYPE, "text/event-stream")
            .header(http::header::CACHE_CONTROL, "no-cache");
        if let Some(cors) = cors {
            for (k, v) in cors {
                builder = builder.header(k, v);
            }
        }
        builder.body(full_body(Bytes::from(sse))).unwrap()
    } else {
        let mut message = json!({
            "role": "assistant",
            "content": parsed.full_text,
        });
        if has_tool_calls
            && let Some(obj) = message.as_object_mut()
        {
            let mapped: Vec<Value> = parsed
                .tool_calls
                .into_iter()
                .map(|(call_id, name, args)| {
                    json!({
                        "id": call_id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args,
                        }
                    })
                })
                .collect();
            obj.insert("tool_calls".to_string(), Value::Array(mapped));
        }
        let resp_json = json!({
            "id": completion_id,
            "object": "chat.completion",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish_reason,
            }],
            "usage": {
                "prompt_tokens": parsed.input_tokens,
                "completion_tokens": parsed.output_tokens,
                "total_tokens": parsed.input_tokens + parsed.output_tokens,
            }
        });
        json_raw_response(StatusCode::OK, resp_json, cors)
    }
}

struct ParsedCodexSse {
    deltas: Vec<String>,
    full_text: String,
    tool_calls: Vec<(String, String, String)>,
    input_tokens: u64,
    output_tokens: u64,
}

fn parse_codex_responses_sse(raw: &str) -> ParsedCodexSse {
    let mut deltas = Vec::new();
    let mut full_text = String::new();
    let mut tool_calls: Vec<(String, String, String)> = Vec::new();
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;

    let push_tool_call = |list: &mut Vec<(String, String, String)>, item: &Value| {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            return;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            return;
        };
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("call_0")
            .to_string();
        let args = item
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or("{}")
            .to_string();
        if !list.iter().any(|(id, _, _)| id == &call_id) {
            list.push((call_id, name.to_string(), args));
        }
    };

    // Also handle non-SSE JSON response if a custom backend returned JSON directly
    if let Ok(val) = serde_json::from_str::<Value>(raw.trim()) {
        if let Some(output) = val.get("output").and_then(Value::as_array) {
            for item in output {
                push_tool_call(&mut tool_calls, item);
                if let Some(content) = item.get("content").and_then(Value::as_array) {
                    for part in content {
                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                            deltas.push(t.to_string());
                            full_text.push_str(t);
                        }
                    }
                }
            }
        }
        if let Some(usage) = val.get("usage") {
            input_tokens = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            output_tokens = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        }
        return ParsedCodexSse {
            deltas,
            full_text,
            tool_calls,
            input_tokens,
            output_tokens,
        };
    }

    for line in raw.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(evt) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let typ = evt.get("type").and_then(Value::as_str).unwrap_or("");
        if typ == "response.output_text.delta"
            && let Some(d) = evt.get("delta").and_then(Value::as_str)
        {
            deltas.push(d.to_string());
            full_text.push_str(d);
        } else if typ == "response.output_item.done"
            && let Some(item) = evt.get("item")
        {
            push_tool_call(&mut tool_calls, item);
        } else if typ == "response.completed" {
            if let Some(usage) = evt.pointer("/response/usage") {
                input_tokens = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                output_tokens = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            }
            if let Some(output) = evt.pointer("/response/output").and_then(Value::as_array) {
                for item in output {
                    push_tool_call(&mut tool_calls, item);
                    if full_text.is_empty()
                        && let Some(content) = item.get("content").and_then(Value::as_array)
                    {
                        for part in content {
                            if let Some(t) = part.get("text").and_then(Value::as_str) {
                                deltas.push(t.to_string());
                                full_text.push_str(t);
                            }
                        }
                    }
                }
            }
        }
    }

    ParsedCodexSse {
        deltas,
        full_text,
        tool_calls,
        input_tokens,
        output_tokens,
    }
}

enum AnthropicAuth<'a> {
    OAuthBearer(&'a str),
    ApiKey(&'a str),
}

async fn forward_chat_via_anthropic_messages(
    base_url: &str,
    auth: AnthropicAuth<'_>,
    secret_refs: &[&str],
    effective_model: &str,
    chat_body: &Value,
    client_wants_stream: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let mut system_parts = Vec::new();
    let mut messages_out = Vec::new();
    if let Some(msgs) = chat_body.get("messages").and_then(Value::as_array) {
        for m in msgs {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            let text = extract_text_content(m.get("content"));
            match role {
                "system" | "developer" => {
                    if !text.is_empty() {
                        system_parts.push(text);
                    }
                }
                "tool" => {
                    let call_id = m
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    messages_out.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": call_id,
                            "content": text,
                        }]
                    }));
                }
                "assistant" => {
                    if let Some(tcs) = m.get("tool_calls").and_then(Value::as_array)
                        && !tcs.is_empty()
                    {
                        let mut blocks = Vec::new();
                        if !text.is_empty() {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                        for tc in tcs {
                            let id = tc.get("id").and_then(Value::as_str).unwrap_or("call_0");
                            if let Some(func) = tc.get("function")
                                && let Some(name) = func.get("name").and_then(Value::as_str)
                            {
                                let args_str = func
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .unwrap_or("{}");
                                let input_val = serde_json::from_str::<Value>(args_str)
                                    .unwrap_or_else(|_| json!({}));
                                blocks.push(json!({
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": input_val,
                                }));
                            }
                        }
                        messages_out.push(json!({ "role": "assistant", "content": blocks }));
                    } else {
                        messages_out.push(json!({ "role": "assistant", "content": text }));
                    }
                }
                _ => {
                    messages_out.push(json!({ "role": "user", "content": text }));
                }
            }
        }
    }

    let max_tokens = chat_body
        .get("max_tokens")
        .or_else(|| chat_body.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(4096);

    let mut payload = json!({
        "model": effective_model,
        "max_tokens": max_tokens,
        "messages": messages_out,
        "stream": false,
    });
    if let Some(obj) = payload.as_object_mut() {
        if !system_parts.is_empty() {
            obj.insert("system".to_string(), Value::String(system_parts.join("\n\n")));
        }
        if let Some(tools) = chat_body.get("tools").and_then(Value::as_array) {
            let mapped: Vec<Value> = tools
                .iter()
                .filter_map(|t| {
                    let f = t.get("function")?;
                    let name = f.get("name")?.as_str()?;
                    let desc = f.get("description").and_then(Value::as_str).unwrap_or("");
                    let schema = f
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                    Some(json!({
                        "name": name,
                        "description": desc,
                        "input_schema": schema,
                    }))
                })
                .collect();
            if !mapped.is_empty() {
                obj.insert("tools".to_string(), Value::Array(mapped));
            }
        }
    }

    let url = join_anthropic_messages_url(base_url);
    let client = build_http_client();
    let mut req = client
        .post(&url)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .body(serde_json::to_vec(&payload).unwrap_or_default());

    match auth {
        AnthropicAuth::OAuthBearer(tok) => {
            req = req
                .header("authorization", format!("Bearer {tok}"))
                .header("anthropic-beta", CLAUDE_OAUTH_BETA_HEADER);
        }
        AnthropicAuth::ApiKey(key) => {
            req = req.header("x-api-key", key);
        }
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            let clean = scrub_secrets(&err.to_string(), secret_refs);
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                &format!("Anthropic upstream failed: {clean}"),
                "api_connection_error",
                cors,
            );
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let bytes = upstream.bytes().await.unwrap_or_default();
    if !status.is_success() {
        let clean = scrub_secrets(&String::from_utf8_lossy(&bytes), secret_refs);
        return openai_error_response(status, &clean, "upstream_error", cors);
    }

    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let mut text_parts = Vec::new();
    let mut tool_calls: Vec<(String, String, String)> = Vec::new();
    if let Some(arr) = val.get("content").and_then(Value::as_array) {
        for b in arr {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    if let Some(name) = b.get("name").and_then(Value::as_str) {
                        let id = b
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("call_0")
                            .to_string();
                        let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                        let args = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                        tool_calls.push((id, name.to_string(), args));
                    }
                }
                _ => {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        text_parts.push(t.to_string());
                    }
                }
            }
        }
    }
    let text = text_parts.join("");
    let has_tool_calls = !tool_calls.is_empty();
    let finish_reason = if has_tool_calls { "tool_calls" } else { "stop" };
    let input_tokens = val
        .pointer("/usage/input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = val
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion_id = val
        .get("id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()));
    let created = unix_secs_u64();

    if client_wants_stream {
        let mut sse = String::new();
        let chunk1 = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": text },
                "finish_reason": Value::Null,
            }],
        });
        sse.push_str(&format!("data: {chunk1}\n\n"));
        for (idx, (id, name, args)) in tool_calls.iter().enumerate() {
            let tc_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": effective_model,
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": idx,
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": args }
                        }]
                    },
                    "finish_reason": Value::Null,
                }],
            });
            sse.push_str(&format!("data: {tc_chunk}\n\n"));
        }
        let chunk2 = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": finish_reason,
            }],
        });
        sse.push_str(&format!("data: {chunk2}\n\ndata: [DONE]\n\n"));
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(http::header::CONTENT_TYPE, "text/event-stream")
            .header(http::header::CACHE_CONTROL, "no-cache");
        if let Some(cors) = cors {
            for (k, v) in cors {
                builder = builder.header(k, v);
            }
        }
        builder.body(full_body(Bytes::from(sse))).unwrap()
    } else {
        let mut message = json!({
            "role": "assistant",
            "content": text,
        });
        if has_tool_calls
            && let Some(obj) = message.as_object_mut()
        {
            let mapped: Vec<Value> = tool_calls
                .into_iter()
                .map(|(id, name, args)| {
                    json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    })
                })
                .collect();
            obj.insert("tool_calls".to_string(), Value::Array(mapped));
        }
        let resp_json = json!({
            "id": completion_id,
            "object": "chat.completion",
            "created": created,
            "model": effective_model,
            "choices": [{
                "index": 0,
                "message": message,
                "finish_reason": finish_reason,
            }],
            "usage": {
                "prompt_tokens": input_tokens,
                "completion_tokens": output_tokens,
                "total_tokens": input_tokens + output_tokens,
            }
        });
        json_raw_response(StatusCode::OK, resp_json, cors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn model_limits_cap_only_matching_upstream_and_keep_lower_budgets() {
        let meta = ProviderMeta {
            model_limits: serde_json::from_value(json!({"m": {"maxOutputTokens": 512}})).unwrap(),
            ..ProviderMeta::default()
        };
        for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
            let default_key = if key == "max_completion_tokens" { "max_tokens" } else { key };
            for n in [64, 1024] {
                let mut body = json!({(key): n});
                cap_provider_output(&mut body, &meta, "other", default_key);
                assert_eq!(body, json!({(key): n}));
                cap_provider_output(&mut body, &meta, "m", default_key);
                assert_eq!(body, json!({(key): n.min(512)}));
            }
        }
        let mut body = json!({"stream":true});
        cap_provider_output(&mut body, &meta, "m", "max_tokens");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(responses_to_openai_chat(&json!({"max_output_tokens":512}), "m")["max_tokens"], 512);
    }

    #[test]
    fn converts_openai_chat_to_codex_responses_and_parses_sse() {
        let chat = json!({
            "model": "gpt-5.3-codex",
            "messages": [
                {"role": "system", "content": "Be terse."},
                {"role": "user", "content": "Reply OK"}
            ],
            "stream": true
        });
        let codex = chat_completions_to_codex_responses_payload(&chat, "gpt-5.3-codex");
        assert_eq!(codex["model"], "gpt-5.3-codex");
        assert_eq!(codex["instructions"], "Be terse.");
        assert_eq!(codex["store"], false);
        assert_eq!(codex["stream"], true);
        assert_eq!(codex["input"][0]["role"], "user");

        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n",
        );
        let parsed = parse_codex_responses_sse(sse);
        assert_eq!(parsed.full_text, "Hello");
        assert_eq!(parsed.deltas, vec!["Hel", "lo"]);
        assert_eq!(parsed.input_tokens, 10);
        assert_eq!(parsed.output_tokens, 2);
    }

    #[tokio::test]
    async fn proxies_chat_completions_through_codex_oauth_and_claude_oauth_upstreams() {
        // Spawn a local mock upstream server that simulates BOTH Codex /responses SSE and Anthropic /v1/messages JSON
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let is_codex = req_str.starts_with("POST /responses ");
                let is_claude = req_str.starts_with("POST /v1/messages ");
                let resp = if is_codex {
                    assert!(
                        req_str.to_ascii_lowercase().contains("authorization: bearer codex-oauth-tok"),
                        "missing codex bearer header: {req_str}"
                    );
                    let body = concat!(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"CODEX_PROXY_OK\"}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":3}}}\n\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if is_claude {
                    assert!(
                        req_str.to_ascii_lowercase().contains("authorization: bearer claude-oauth-tok"),
                        "missing claude bearer header: {req_str}"
                    );
                    assert!(
                        req_str.to_ascii_lowercase().contains("anthropic-beta: oauth-2025-04-20"),
                        "missing claude oauth beta header: {req_str}"
                    );
                    let body = r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"CLAUDE_PROXY_OK"}],"usage":{"input_tokens":5,"output_tokens":4}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut codex_cfg = std::collections::BTreeMap::new();
        codex_cfg.insert("backendBaseUrl".to_string(), format!("http://127.0.0.1:{port}"));
        let codex_acc = SubscriptionAccount {
            id: "sub-codex".to_string(),
            provider_id: "openai".to_string(),
            adapter_id: "openai_chatgpt".to_string(),
            label: "Codex OAuth".to_string(),
            enabled: true,
            auth_method: qioqio_contract::SubscriptionAuthMethod::OauthPkce,
            auth_status: SubscriptionAuthStatus::Active,
            availability: "available".to_string(),
            token_stored: true,
            expires_at: None,
            last_refresh_at: None,
            last_error: None,
            health: qioqio_contract::ProviderHealth::Ok,
            account_identity: None,
            plan_type: None,
            oauth_authorize_url: None,
            oauth_token_url: None,
            device_auth_url: None,
            client_id: None,
            scopes: None,
            adapter_config: codex_cfg,
            available_models: vec!["gpt-5.3-codex".to_string()],
            discovered_models: Vec::new(),
            last_model_discovery_at: None,
            quota: None,
            created_at: 0.0,
            updated_at: 0.0,
        };

        let resp1 = forward_chat_via_codex_responses(
            &codex_acc,
            "codex-oauth-tok",
            &["codex-oauth-tok"],
            "gpt-5.3-codex",
            &json!({"model":"gpt-5.3-codex","messages":[{"role":"user","content":"hi"}]}),
            false,
            None,
        )
        .await;
        assert_eq!(resp1.status(), StatusCode::OK);
        let body1 = resp1.into_body().collect().await.unwrap().to_bytes();
        let json1: Value = serde_json::from_slice(&body1).unwrap();
        assert_eq!(json1["choices"][0]["message"]["content"], "CODEX_PROXY_OK");

        let resp2 = forward_chat_via_anthropic_messages(
            &format!("http://127.0.0.1:{port}"),
            AnthropicAuth::OAuthBearer("claude-oauth-tok"),
            &["claude-oauth-tok"],
            "claude-sonnet-4-6",
            &json!({"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"hi"}]}),
            false,
            None,
        )
        .await;
        assert_eq!(resp2.status(), StatusCode::OK);
        let body2 = resp2.into_body().collect().await.unwrap().to_bytes();
        let json2: Value = serde_json::from_slice(&body2).unwrap();
        assert_eq!(json2["choices"][0]["message"]["content"], "CLAUDE_PROXY_OK");
    }

    #[tokio::test]
    async fn translates_anthropic_sse_and_responses_sse_with_tool_calls_and_blocks_antigravity() {
        assert!(is_forbidden_antigravity_id("antigravity/gemini-2.5-pro"));
        assert!(is_forbidden_antigravity_id("agy-oauth"));
        assert!(!is_forbidden_antigravity_id("glm-5.3-flash"));

        // 1. Anthropic /v1/messages (with tools + tool_use + tool_result) -> OpenAI Chat -> Anthropic SSE
        let anth_req = json!({
            "model": "glm-5.3-flash",
            "system": "Be concise.",
            "stream": true,
            "tools": [{
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }],
            "messages": [
                {"role": "user", "content": "Read Cargo.toml"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "Cargo.toml"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "[workspace]"}
                ]}
            ]
        });
        let chat_req = anthropic_messages_to_openai_chat(&anth_req, "glm-5.3-flash");
        assert_eq!(chat_req["tools"][0]["function"]["name"], "read_file");
        assert_eq!(chat_req["messages"][2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(chat_req["messages"][3]["role"], "tool");
        assert_eq!(chat_req["messages"][3]["tool_call_id"], "toolu_1");

        let mock_openai_resp = json_raw_response(
            StatusCode::OK,
            json!({
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "Checking file",
                        "tool_calls": [{
                            "id": "call_abc",
                            "type": "function",
                            "function": { "name": "read_file", "arguments": "{\"path\":\"README.md\"}" }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 12, "completion_tokens": 8 }
            }),
            None,
        );
        let sse_resp =
            convert_openai_chat_response_to_anthropic(mock_openai_resp, "glm-5.3-flash", true, None)
                .await;
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let sse_text = String::from_utf8_lossy(
            &sse_resp.into_body().collect().await.unwrap().to_bytes(),
        )
        .to_string();
        assert!(sse_text.contains("event: message_start"));
        assert!(sse_text.contains("\"type\":\"tool_use\""));
        assert!(sse_text.contains("\"type\":\"input_json_delta\""));
        assert!(sse_text.contains("\"stop_reason\":\"tool_use\""));

        // 2. OpenAI /v1/responses -> OpenAI Chat -> Responses SSE with function_call
        let resp_req = json!({
            "model": "claude-sonnet-4-6",
            "instructions": "Use tools carefully.",
            "stream": true,
            "tools": [{
                "type": "function",
                "name": "bash",
                "description": "Run shell",
                "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
            }],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ls"}]},
                {"type": "function_call", "call_id": "fc_1", "name": "bash", "arguments": "{\"cmd\":\"ls\"}"},
                {"type": "function_call_output", "call_id": "fc_1", "output": "Cargo.toml"}
            ]
        });
        let chat_from_resp = responses_to_openai_chat(&resp_req, "claude-sonnet-4-6");
        assert_eq!(chat_from_resp["messages"][0]["role"], "system");
        assert_eq!(chat_from_resp["messages"][2]["tool_calls"][0]["id"], "fc_1");
        assert_eq!(chat_from_resp["messages"][3]["role"], "tool");
        assert_eq!(chat_from_resp["tools"][0]["function"]["name"], "bash");

        let mock_chat_resp = json_raw_response(
            StatusCode::OK,
            json!({
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "Done",
                        "tool_calls": [{
                            "id": "call_99",
                            "type": "function",
                            "function": { "name": "bash", "arguments": "{\"cmd\":\"pwd\"}" }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 15, "completion_tokens": 9 }
            }),
            None,
        );
        let responses_sse =
            convert_openai_chat_to_responses(mock_chat_resp, "claude-sonnet-4-6", true, None).await;
        assert_eq!(responses_sse.status(), StatusCode::OK);
        let resp_sse_text = String::from_utf8_lossy(
            &responses_sse.into_body().collect().await.unwrap().to_bytes(),
        )
        .to_string();
        assert!(resp_sse_text.contains("event: response.created"));
        assert!(resp_sse_text.contains("event: response.output_text.delta"));
        assert!(resp_sse_text.contains("event: response.function_call_arguments.done"));
        assert!(resp_sse_text.contains("event: response.completed"));
    }
}
