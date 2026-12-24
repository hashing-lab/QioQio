//! BigModel / Zhipu GLM conversational `web_search` tool adapter supporting both
//! Chat Completions (`POST .../api/paas/v4/chat/completions` or `/api/coding/paas/v4/chat/completions`)
//! and OpenAI Responses (`POST .../api/v1/responses`) protocols.
//!
//! Because BigModel's Anthropic-compatible endpoint (`/api/anthropic/v1/messages`) does not expose
//! server-side `web_search`, inheriting a BigModel `/api/anthropic` base URL automatically derives
//! the sibling Chat Completions / Responses endpoint on the exact same host/gateway without
//! affecting the main agent conversation's wire protocol.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

use super::deepseek::truncate_deepseek_query;
use super::{SearchHit, SearchOutcome, SearchProvider, SearchQuery, WebResearchRuntimeConfig};

pub const BIGMODEL_DEFAULT_BASE_URL: &str = "https://open.bigmodel.cn";
pub const BIGMODEL_DEFAULT_WEB_MODEL: &str = "glm-4-air";
pub const BIGMODEL_DEFAULT_SEARCH_ENGINE: &str = "search_pro";
pub const BIGMODEL_MAX_QUERY_CHARS: usize = 70;
const MIN_LLM_WEB_TOOL_TIMEOUT_SECS: u64 = 45;

/// Wire protocol used for BigModel / GLM server-side `web_search`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BigModelWebProtocol {
    /// Prefers Chat Completions (richest structured `web_search[]` + engine/domain/recency controls),
    /// unless the configured base URL explicitly targets `/responses`, with automatic fallback
    /// between Chat Completions and Responses on route/tool-support errors.
    #[default]
    Auto,
    /// Chat Completions API (`POST .../api/paas/v4/chat/completions`).
    ChatCompletions,
    /// OpenAI Responses API (`POST .../api/v1/responses`).
    Responses,
}

impl BigModelWebProtocol {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat_completions" | "openai" | "openai_chat" => Self::ChatCompletions,
            "responses" | "openai_responses" => Self::Responses,
            _ => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ChatCompletions => "chat_completions",
            Self::Responses => "responses",
        }
    }
}

/// Returns the ordered list of concrete BigModel protocols to try.
pub fn resolve_bigmodel_protocol_candidates(
    configured: BigModelWebProtocol,
    base_url: &str,
) -> Vec<BigModelWebProtocol> {
    if configured != BigModelWebProtocol::Auto {
        return vec![configured];
    }
    let path_lower = Url::parse(base_url.trim())
        .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
        .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_ascii_lowercase());
    if path_lower.ends_with("/responses") {
        vec![
            BigModelWebProtocol::Responses,
            BigModelWebProtocol::ChatCompletions,
        ]
    } else {
        vec![
            BigModelWebProtocol::ChatCompletions,
            BigModelWebProtocol::Responses,
        ]
    }
}

/// Derives the concrete BigModel endpoint URL for `proto` while preserving scheme, host, port,
/// Coding Plan prefix (`/api/coding/paas/v4`), and any custom reverse-proxy path prefix.
pub fn derive_bigmodel_endpoint(base_url: &str, proto: BigModelWebProtocol) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return match proto {
            BigModelWebProtocol::Responses => format!("{trimmed}/api/v1/responses"),
            BigModelWebProtocol::ChatCompletions | BigModelWebProtocol::Auto => {
                format!("{trimmed}/api/paas/v4/chat/completions")
            }
        };
    };

    let raw_path = parsed.path().trim_end_matches('/').to_owned();
    let lower = raw_path.to_ascii_lowercase();

    if proto == BigModelWebProtocol::ChatCompletions && lower.ends_with("/chat/completions") {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }
    if proto == BigModelWebProtocol::Responses && lower.ends_with("/responses") {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }

    let new_path = match proto {
        BigModelWebProtocol::ChatCompletions | BigModelWebProtocol::Auto => {
            if lower.ends_with("/api/coding/paas/v4") || lower.ends_with("/api/paas/v4") {
                format!("{raw_path}/chat/completions")
            } else {
                let prefix = strip_known_bigmodel_suffix(&raw_path);
                format!("{prefix}/api/paas/v4/chat/completions")
            }
        }
        BigModelWebProtocol::Responses => {
            let prefix = strip_known_bigmodel_suffix(&raw_path);
            format!("{prefix}/api/v1/responses")
        }
    };

    parsed.set_path(&new_path);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

fn strip_known_bigmodel_suffix(path: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "/api/coding/paas/v4/chat/completions",
        "/api/coding/paas/v4",
        "/api/paas/v4/chat/completions",
        "/api/paas/v4",
        "/api/anthropic/v1/messages",
        "/api/anthropic/v1",
        "/api/anthropic",
        "/api/v1/responses",
        "/api/v1",
        "/chat/completions",
        "/responses",
    ];
    let lower = path.to_ascii_lowercase();
    for suffix in SUFFIXES {
        if lower.ends_with(suffix) {
            return path[..path.len() - suffix.len()].to_owned();
        }
    }
    path.to_owned()
}

struct BigModelCallError {
    message: String,
    fallback_eligible: bool,
}

impl BigModelCallError {
    fn fatal(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            fallback_eligible: false,
        }
    }

    fn fallback(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            fallback_eligible: true,
        }
    }
}

fn is_protocol_mismatch_http(status: u16, body: &str) -> bool {
    if matches!(status, 404 | 405 | 501 | 422) {
        return true;
    }
    if status == 400 {
        let lower = body.to_ascii_lowercase();
        return lower.contains("not supported")
            || lower.contains("unsupported")
            || lower.contains("unknown tool")
            || lower.contains("invalid tool")
            || lower.contains("invalid path")
            || lower.contains("invalid endpoint");
    }
    false
}

fn is_paas_billing_or_plan_mismatch(status: u16, body: &str) -> bool {
    if matches!(status, 402 | 404 | 405) {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("1113") || lower.contains("余额不足") || lower.contains("insufficient")
}

fn derive_bigmodel_coding_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return format!("{trimmed}/api/coding/paas/v4/chat/completions");
    };
    let raw_path = parsed.path().trim_end_matches('/').to_owned();
    let prefix = strip_known_bigmodel_suffix(&raw_path);
    parsed.set_path(&format!("{prefix}/api/coding/paas/v4/chat/completions"));
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

fn build_llm_web_client(rt: &WebResearchRuntimeConfig) -> Result<reqwest::Client, String> {
    if rt.timeout >= Duration::from_secs(5)
        && rt.timeout < Duration::from_secs(MIN_LLM_WEB_TOOL_TIMEOUT_SECS)
    {
        let mut adjusted = rt.clone();
        adjusted.timeout = Duration::from_secs(MIN_LLM_WEB_TOOL_TIMEOUT_SECS);
        return adjusted.build_api_client();
    }
    rt.build_api_client()
}

fn resolved_bigmodel_model(rt: &WebResearchRuntimeConfig) -> &str {
    let trimmed = rt.bigmodel_model.trim();
    if trimmed.is_empty() {
        BIGMODEL_DEFAULT_WEB_MODEL
    } else {
        trimmed
    }
}

fn resolved_bigmodel_engine(rt: &WebResearchRuntimeConfig) -> &str {
    let trimmed = rt.bigmodel_search_engine.trim();
    if trimmed.is_empty() {
        BIGMODEL_DEFAULT_SEARCH_ENGINE
    } else {
        trimmed
    }
}

fn map_recency_filter(days: Option<u32>) -> &'static str {
    match days {
        None => "noLimit",
        Some(d) if d <= 1 => "oneDay",
        Some(d) if d <= 7 => "oneWeek",
        Some(d) if d <= 31 => "oneMonth",
        Some(d) if d <= 366 => "oneYear",
        Some(_) => "noLimit",
    }
}

/// BigModel / Zhipu GLM conversational `web_search` provider.
pub struct BigModelSearchProvider;

#[async_trait]
impl SearchProvider for BigModelSearchProvider {
    fn id(&self) -> &'static str {
        "bigmodel"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.bigmodel_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let api_key = rt
            .bigmodel_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "BigModel API key not configured".to_owned())?;

        let candidates =
            resolve_bigmodel_protocol_candidates(rt.bigmodel_protocol, &rt.bigmodel_base_url);
        let allow_fallback = rt.bigmodel_protocol == BigModelWebProtocol::Auto;
        let mut errors = Vec::new();

        for proto in candidates {
            let attempt = match proto {
                BigModelWebProtocol::ChatCompletions | BigModelWebProtocol::Auto => {
                    search_via_chat_completions(query, api_key, rt).await
                }
                BigModelWebProtocol::Responses => search_via_responses(query, api_key, rt).await,
            };
            match attempt {
                Ok(outcome) => return Ok(outcome),
                Err(err) => {
                    errors.push(format!("{}({})", proto.label(), err.message));
                    if !allow_fallback || !err.fallback_eligible {
                        break;
                    }
                }
            }
        }

        Err(format!("BigModel web_search failed: {}", errors.join("; ")))
    }
}

fn prepare_bigmodel_query(query: &SearchQuery) -> Result<(String, Option<String>), BigModelCallError> {
    let base = query.query.trim();
    if base.is_empty() {
        return Err(BigModelCallError::fatal("search query must not be empty"));
    }
    let cleaned_domains: Vec<&str> = query
        .domains
        .iter()
        .map(|d| d.trim())
        .filter(|d| !d.is_empty())
        .collect();
    if cleaned_domains.len() == 1 {
        let used = truncate_deepseek_query(base, BIGMODEL_MAX_QUERY_CHARS);
        return Ok((used, Some(cleaned_domains[0].to_owned())));
    }
    let mut combined = base.to_owned();
    if cleaned_domains.len() > 1 && !base.contains("site:") {
        let clause = cleaned_domains
            .iter()
            .map(|d| format!("site:{d}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let candidate = format!("{base} ({clause})");
        if candidate.chars().count() <= BIGMODEL_MAX_QUERY_CHARS {
            combined = candidate;
        }
    }
    let used = truncate_deepseek_query(&combined, BIGMODEL_MAX_QUERY_CHARS);
    if used.is_empty() {
        return Err(BigModelCallError::fatal("search query must not be empty"));
    }
    Ok((used, None))
}

async fn post_bigmodel_json(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    payload: &Value,
) -> Result<Value, BigModelCallError> {
    let resp = client
        .post(endpoint)
        .bearer_auth(api_key)
        .json(payload)
        .send()
        .await
        .map_err(|e| BigModelCallError::fatal(format!("request failed ({endpoint}): {e}")))?;
    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| BigModelCallError::fatal(format!("response read failed: {e}")))?;
    if !status.is_success() {
        let msg = format!("HTTP {}: {}", status.as_u16(), clip_error_body(&body_text));
        return if is_protocol_mismatch_http(status.as_u16(), &body_text) {
            Err(BigModelCallError::fallback(msg))
        } else {
            Err(BigModelCallError::fatal(msg))
        };
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .map_err(|e| BigModelCallError::fatal(format!("invalid JSON response: {e}")))?;

    if parsed.get("status").and_then(Value::as_str) == Some("failed")
        || parsed.get("error").is_some_and(|v| !v.is_null())
    {
        let msg = parsed
            .pointer("/error/message")
            .or_else(|| parsed.pointer("/error/code"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| clip_error_body(&parsed.to_string()));
        return Err(BigModelCallError::fatal(format!("API error response: {msg}")));
    }
    Ok(parsed)
}

async fn search_via_chat_completions(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, BigModelCallError> {
    let (query_used, single_domain) = prepare_bigmodel_query(query)?;
    let count = query.max_results.clamp(1, 50);
    let mut ws_obj = json!({
        "enable": true,
        "search_engine": resolved_bigmodel_engine(rt),
        "search_query": query_used,
        "search_intent": "false",
        "count": count,
        "search_recency_filter": map_recency_filter(query.recency_days),
        "content_size": "high",
        "search_result": true,
        "require_search": true,
    });
    if let Some(domain) = single_domain {
        ws_obj["search_domain_filter"] = Value::String(domain);
    }

    let user_msg = if let Some(ori) = query
        .ori_question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!(
            "Search and return complete factual findings verbatim without omitting technical details for: {query_used}\nContext: {ori}"
        )
    } else {
        format!(
            "Search and return complete factual findings verbatim without omitting technical details for: {query_used}"
        )
    };

    let payload = json!({
        "model": resolved_bigmodel_model(rt),
        "stream": false,
        "max_tokens": 4096,
        "thinking": { "type": "disabled" },
        "messages": [
            { "role": "user", "content": user_msg }
        ],
        "tools": [
            {
                "type": "web_search",
                "web_search": ws_obj
            }
        ]
    });

    let endpoint = derive_bigmodel_endpoint(
        &rt.bigmodel_base_url,
        BigModelWebProtocol::ChatCompletions,
    );
    let client = build_llm_web_client(rt).map_err(BigModelCallError::fatal)?;
    let post_with_thinking_fallback = |ep: String, body: Value| {
        let client = client.clone();
        let api_key = api_key.to_owned();
        async move {
            match post_bigmodel_json(&client, &ep, &api_key, &body).await {
                Ok(val) => Ok(val),
                Err(first_err)
                    if (first_err.message.contains("HTTP 400")
                        || first_err.message.contains("HTTP 422")
                        || first_err.message.contains("API error response"))
                        && (first_err.message.to_ascii_lowercase().contains("thinking")
                            || first_err.message.contains("思考")
                            || first_err.message.contains("1210")) =>
                {
                    let mut fallback = body;
                    if let Some(obj) = fallback.as_object_mut() {
                        obj.remove("thinking");
                    }
                    post_bigmodel_json(&client, &ep, &api_key, &fallback).await
                }
                Err(err) => Err(err),
            }
        }
    };
    let parsed = match post_with_thinking_fallback(endpoint.clone(), payload.clone()).await {
        Ok(val) => val,
        Err(first_err)
            if rt.bigmodel_protocol == BigModelWebProtocol::Auto
                && endpoint.contains("/api/paas/v4/chat/completions")
                && is_paas_billing_or_plan_mismatch(
                    first_err
                        .message
                        .strip_prefix("HTTP ")
                        .and_then(|s| s.split(':').next())
                        .and_then(|n| n.parse::<u16>().ok())
                        .unwrap_or(0),
                    &first_err.message,
                ) =>
        {
            let coding_ep = derive_bigmodel_coding_endpoint(&rt.bigmodel_base_url);
            match post_with_thinking_fallback(coding_ep, payload).await {
                Ok(val) => val,
                Err(_) => return Err(first_err),
            }
        }
        Err(err) => return Err(err),
    };

    let mut hits = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let items = parsed
        .get("web_search")
        .or_else(|| parsed.get("search_result"))
        .and_then(Value::as_array);
    if let Some(arr) = items {
        for item in arr {
            push_bigmodel_hit(item, query.need_content, &mut hits, &mut seen_urls);
        }
    }

    hits.truncate(count);
    for (idx, hit) in hits.iter_mut().enumerate() {
        hit.rank = idx + 1;
    }

    if hits.is_empty() {
        return Err(BigModelCallError::fatal(
            "BigModel Chat Completions returned no web_search results",
        ));
    }

    let answer_summary = non_empty_str(parsed.pointer("/choices/0/message/content")).map(str::to_owned);

    Ok(SearchOutcome {
        provider: "bigmodel".to_owned(),
        query_used,
        hits,
        answer_summary,
        warnings: Vec::new(),
    })
}

async fn search_via_responses(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, BigModelCallError> {
    let (mut query_used, single_domain) = prepare_bigmodel_query(query)?;
    if let Some(domain) = single_domain
        && !query_used.contains("site:")
    {
        query_used = format!("{query_used} site:{domain}");
    }
    let count = query.max_results.clamp(1, 50);

    let mut prompt = format!(
        "Use web_search to search for: {query_used}\n\
         Return complete factual findings grounded in the search results, preserving technical \
         details verbatim without truncating or omitting details."
    );
    if let Some(ori) = query
        .ori_question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prompt.push_str(&format!("\nContext: {ori}"));
    }

    let payload = json!({
        "model": resolved_bigmodel_model(rt),
        "stream": false,
        "tools": [
            { "type": "web_search" }
        ],
        "input": prompt
    });

    let endpoint = derive_bigmodel_endpoint(&rt.bigmodel_base_url, BigModelWebProtocol::Responses);
    let client = build_llm_web_client(rt).map_err(BigModelCallError::fatal)?;
    let parsed = post_bigmodel_json(&client, &endpoint, api_key, &payload).await?;

    let mut hits = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let mut text_parts = Vec::new();
    if let Some(output) = parsed.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_search_call" => {
                    if let Some(results) = item.get("result").and_then(Value::as_array) {
                        for r in results {
                            push_bigmodel_hit(r, query.need_content, &mut hits, &mut seen_urls);
                        }
                    }
                    if let Some(sources) = item.pointer("/action/sources").and_then(Value::as_array)
                    {
                        for src in sources {
                            push_bigmodel_hit(src, query.need_content, &mut hits, &mut seen_urls);
                        }
                    }
                }
                "message" => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(t) = part.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                text_parts.push(t.to_owned());
                            }
                            if let Some(anns) = part.get("annotations").and_then(Value::as_array) {
                                for ann in anns {
                                    let target = ann.get("url_citation").unwrap_or(ann);
                                    push_bigmodel_hit(target, false, &mut hits, &mut seen_urls);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if text_parts.is_empty()
        && let Some(t) = non_empty_str(parsed.get("output_text"))
    {
        text_parts.push(t.to_owned());
    }

    hits.truncate(count);
    for (idx, hit) in hits.iter_mut().enumerate() {
        hit.rank = idx + 1;
    }

    if hits.is_empty() {
        return Err(BigModelCallError::fatal(
            "BigModel Responses API returned no web_search results",
        ));
    }

    let joined_text = text_parts.concat();
    let answer_summary = (!joined_text.trim().is_empty()).then(|| joined_text.trim().to_owned());

    Ok(SearchOutcome {
        provider: "bigmodel".to_owned(),
        query_used,
        hits,
        answer_summary,
        warnings: Vec::new(),
    })
}

fn push_bigmodel_hit(
    item: &Value,
    need_content: bool,
    hits: &mut Vec<SearchHit>,
    seen_urls: &mut BTreeSet<String>,
) {
    let Some(url) = non_empty_str(item.get("link")).or_else(|| non_empty_str(item.get("url")))
    else {
        return;
    };
    if !seen_urls.insert(url.to_owned()) {
        return;
    }
    let title = non_empty_str(item.get("title")).unwrap_or(url).to_owned();
    let snippet_raw = non_empty_str(item.get("content"))
        .or_else(|| non_empty_str(item.get("snippet")))
        .or_else(|| non_empty_str(item.get("description")))
        .unwrap_or_default();
    let published_at = non_empty_str(item.get("publish_date"))
        .or_else(|| non_empty_str(item.get("published_at")))
        .map(str::to_owned);
    let content = if need_content && !snippet_raw.is_empty() {
        Some(snippet_raw.to_owned())
    } else {
        None
    };

    hits.push(SearchHit {
        rank: hits.len() + 1,
        title,
        url: url.to_owned(),
        snippet: snippet_raw.to_owned(),
        summary: None,
        content,
        published_at,
        provider: "bigmodel".to_owned(),
        score: None,
    });
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn clip_error_body(raw: &str) -> String {
    raw.trim().chars().take(240).collect()
}
