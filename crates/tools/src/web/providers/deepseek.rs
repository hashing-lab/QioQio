//! DeepSeek web search & URL reader adapters supporting all three conversational LLM
//! protocols (`Anthropic Messages`, `OpenAI Responses`, `Chat Completions`) using the
//! server-side `deepseek_web_search` and `deepseek_read_url` tools, plus explicit opt-in
//! support for the legacy standalone `/tools/search` and `/tools/fetch` endpoints.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

use super::{SearchHit, SearchOutcome, SearchProvider, SearchQuery, WebResearchRuntimeConfig};
use crate::web::egress::{
    WebEgressPolicy, parse_and_validate_url_syntax, validate_url_static_policy,
};

pub const DEEPSEEK_DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const DEEPSEEK_DEFAULT_WEB_MODEL: &str = "deepseek-flash";
pub const DEEPSEEK_MAX_QUERY_CHARS: usize = 128;
const DEEPSEEK_CHAT_MAX_QUERY_CHARS: usize = 1024;
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const MIN_LLM_WEB_TOOL_TIMEOUT_SECS: u64 = 45;

/// Wire protocol used for DeepSeek server-side web tools (`deepseek_web_search`,
/// `deepseek_read_url`) or legacy standalone `/tools/*` endpoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeepSeekWebProtocol {
    /// Auto-detects from the configured base URL / active LLM protocol hint, preferring
    /// Anthropic Messages when unconstrained and falling back across protocols on
    /// route/tool-support errors (`404`/`405`/`501`/unsupported-tool `400`).
    #[default]
    Auto,
    /// Anthropic Messages API (`POST .../anthropic/v1/messages`).
    Anthropic,
    /// OpenAI Responses API (`POST .../responses`).
    Responses,
    /// OpenAI Chat Completions API (`POST .../chat/completions`).
    ChatCompletions,
    /// Legacy standalone Tools API (`POST .../tools/search` and `POST .../tools/fetch`).
    LegacyTools,
}

impl DeepSeekWebProtocol {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "messages" | "anthropic_messages" => Self::Anthropic,
            "responses" | "openai_responses" => Self::Responses,
            "chat" | "chat_completions" | "openai" | "openai_chat" => Self::ChatCompletions,
            "tools" | "tools_api" | "legacy" | "legacy_tools" => Self::LegacyTools,
            _ => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Anthropic => "anthropic",
            Self::Responses => "responses",
            Self::ChatCompletions => "chat_completions",
            Self::LegacyTools => "tools_api",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeepSeekOp {
    Search,
    Fetch,
}

/// Compacts whitespace and safely truncates `raw` to at most `max_chars` Unicode scalar values
/// (never panicking on multibyte UTF-8 / CJK / emoji), preferring a clean word boundary when one
/// exists in the trailing half of the budget.
pub fn truncate_deepseek_query(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let total_chars = compact.chars().count();
    if total_chars <= max_chars {
        return compact;
    }

    let mut cut_byte = compact.len();
    let mut next_is_ws = false;
    for (idx, (byte_pos, ch)) in compact.char_indices().enumerate() {
        if idx == max_chars {
            cut_byte = byte_pos;
            next_is_ws = ch.is_whitespace();
            break;
        }
    }
    let slice = &compact[..cut_byte];
    if !next_is_ws
        && let Some(last_ws_byte) = slice.rfind(char::is_whitespace)
    {
        let prefix = slice[..last_ws_byte].trim_end();
        if prefix.chars().count() >= max_chars / 2 {
            return prefix.to_owned();
        }
    }
    slice.trim_end().to_owned()
}

/// Returns the ordered list of concrete DeepSeek protocols to try for a request.
pub fn resolve_deepseek_protocol_candidates(
    configured: DeepSeekWebProtocol,
    base_url: &str,
    protocol_hint: Option<DeepSeekWebProtocol>,
) -> Vec<DeepSeekWebProtocol> {
    if configured != DeepSeekWebProtocol::Auto {
        return vec![configured];
    }

    let path_lower = Url::parse(base_url.trim())
        .map(|u| u.path().trim_end_matches('/').to_ascii_lowercase())
        .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_ascii_lowercase());

    if path_lower.ends_with("/tools/search") || path_lower.ends_with("/tools/fetch") {
        return vec![DeepSeekWebProtocol::LegacyTools];
    }
    if path_lower.ends_with("/anthropic")
        || path_lower.ends_with("/anthropic/v1")
        || path_lower.ends_with("/anthropic/v1/messages")
        || path_lower.ends_with("/messages")
    {
        return vec![
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::ChatCompletions,
            DeepSeekWebProtocol::Responses,
        ];
    }
    if path_lower.ends_with("/responses") {
        return vec![
            DeepSeekWebProtocol::Responses,
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::ChatCompletions,
        ];
    }
    if path_lower.ends_with("/chat/completions") {
        return vec![
            DeepSeekWebProtocol::ChatCompletions,
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::Responses,
        ];
    }

    match protocol_hint {
        Some(DeepSeekWebProtocol::ChatCompletions) => vec![
            DeepSeekWebProtocol::ChatCompletions,
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::Responses,
        ],
        Some(DeepSeekWebProtocol::Responses) => vec![
            DeepSeekWebProtocol::Responses,
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::ChatCompletions,
        ],
        Some(DeepSeekWebProtocol::LegacyTools) => vec![DeepSeekWebProtocol::LegacyTools],
        _ => vec![
            DeepSeekWebProtocol::Anthropic,
            DeepSeekWebProtocol::ChatCompletions,
            DeepSeekWebProtocol::Responses,
        ],
    }
}

/// Derives the concrete endpoint URL for `proto` while preserving scheme, host, port, and any
/// reverse-proxy path prefix present in `base_url`.
pub fn derive_deepseek_endpoint(
    base_url: &str,
    proto: DeepSeekWebProtocol,
    is_fetch: bool,
) -> String {
    let op = if is_fetch {
        DeepSeekOp::Fetch
    } else {
        DeepSeekOp::Search
    };
    derive_endpoint_inner(base_url, proto, op)
}

fn derive_endpoint_inner(base_url: &str, proto: DeepSeekWebProtocol, op: DeepSeekOp) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return match proto {
            DeepSeekWebProtocol::Anthropic | DeepSeekWebProtocol::Auto => {
                format!("{trimmed}/anthropic/v1/messages")
            }
            DeepSeekWebProtocol::Responses => format!("{trimmed}/responses"),
            DeepSeekWebProtocol::ChatCompletions => format!("{trimmed}/chat/completions"),
            DeepSeekWebProtocol::LegacyTools => match op {
                DeepSeekOp::Search => format!("{trimmed}/tools/search"),
                DeepSeekOp::Fetch => format!("{trimmed}/tools/fetch"),
            },
        };
    };

    let raw_path = parsed.path().trim_end_matches('/').to_owned();
    let lower = raw_path.to_ascii_lowercase();

    // Preserve explicit full endpoints when the target protocol already matches.
    if proto == DeepSeekWebProtocol::Anthropic && lower.ends_with("/messages") {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }
    if proto == DeepSeekWebProtocol::Responses && lower.ends_with("/responses") {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }
    if proto == DeepSeekWebProtocol::ChatCompletions && lower.ends_with("/chat/completions") {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }
    if proto == DeepSeekWebProtocol::LegacyTools
        && ((op == DeepSeekOp::Search && lower.ends_with("/tools/search"))
            || (op == DeepSeekOp::Fetch && lower.ends_with("/tools/fetch")))
    {
        parsed.set_path(&raw_path);
        return parsed.to_string();
    }

    let had_v1_root = lower == "/v1" || lower.ends_with("/v1");
    let root_prefix = strip_known_deepseek_suffix(&raw_path);

    let new_path = match proto {
        DeepSeekWebProtocol::Anthropic | DeepSeekWebProtocol::Auto => {
            format!("{root_prefix}/anthropic/v1/messages")
        }
        DeepSeekWebProtocol::Responses => format!("{root_prefix}/responses"),
        DeepSeekWebProtocol::ChatCompletions => {
            if had_v1_root && !lower.contains("/anthropic") {
                format!("{root_prefix}/v1/chat/completions")
            } else {
                format!("{root_prefix}/chat/completions")
            }
        }
        DeepSeekWebProtocol::LegacyTools => {
            let leaf = match op {
                DeepSeekOp::Search => "tools/search",
                DeepSeekOp::Fetch => "tools/fetch",
            };
            format!("{root_prefix}/v1/{leaf}")
        }
    };

    parsed.set_path(&new_path);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

fn strip_known_deepseek_suffix(path: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "/anthropic/v1/messages",
        "/anthropic/v1",
        "/anthropic",
        "/v1/messages",
        "/messages",
        "/v1/responses",
        "/responses",
        "/v1/chat/completions",
        "/chat/completions",
        "/v1/tools/search",
        "/v1/tools/fetch",
        "/tools/search",
        "/tools/fetch",
        "/v1",
    ];
    let lower = path.to_ascii_lowercase();
    for suffix in SUFFIXES {
        if lower.ends_with(suffix) {
            return path[..path.len() - suffix.len()].to_owned();
        }
    }
    path.to_owned()
}

/// Internal call error carrying whether `Auto` mode may safely retry with a sibling protocol.
struct ProtocolCallError {
    message: String,
    fallback_eligible: bool,
}

impl ProtocolCallError {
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
            || lower.contains("unknown field")
            || lower.contains("unrecognized")
            || lower.contains("invalid endpoint")
            || lower.contains("invalid path");
    }
    false
}

fn build_llm_web_client(rt: &WebResearchRuntimeConfig) -> Result<reqwest::Client, String> {
    if rt.timeout >= Duration::from_secs(5) && rt.timeout < Duration::from_secs(MIN_LLM_WEB_TOOL_TIMEOUT_SECS) {
        let mut adjusted = rt.clone();
        adjusted.timeout = Duration::from_secs(MIN_LLM_WEB_TOOL_TIMEOUT_SECS);
        return adjusted.build_api_client();
    }
    rt.build_api_client()
}

fn resolved_deepseek_model(rt: &WebResearchRuntimeConfig) -> &str {
    let trimmed = rt.deepseek_model.trim();
    if trimmed.is_empty() {
        DEEPSEEK_DEFAULT_WEB_MODEL
    } else {
        trimmed
    }
}

/// DeepSeek web search provider using server-side `deepseek_web_search` over
/// Anthropic Messages / OpenAI Responses / Chat Completions (or opt-in legacy `/tools/search`).
pub struct DeepSeekSearchProvider;

#[async_trait]
impl SearchProvider for DeepSeekSearchProvider {
    fn id(&self) -> &'static str {
        "deepseek"
    }

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool {
        rt.deepseek_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String> {
        let api_key = rt
            .deepseek_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "DeepSeek API key not configured".to_owned())?;

        let candidates = resolve_deepseek_protocol_candidates(
            rt.deepseek_protocol,
            &rt.deepseek_base_url,
            rt.deepseek_protocol_hint,
        );
        let allow_fallback = rt.deepseek_protocol == DeepSeekWebProtocol::Auto;
        let mut errors = Vec::new();

        for proto in candidates {
            let attempt = match proto {
                DeepSeekWebProtocol::LegacyTools => search_legacy_tools(query, api_key, rt).await,
                DeepSeekWebProtocol::Anthropic | DeepSeekWebProtocol::Auto => {
                    search_via_anthropic(query, api_key, rt).await
                }
                DeepSeekWebProtocol::Responses => search_via_responses(query, api_key, rt).await,
                DeepSeekWebProtocol::ChatCompletions => {
                    search_via_chat_completions(query, api_key, rt).await
                }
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

        Err(format!("DeepSeek search failed: {}", errors.join("; ")))
    }
}

fn prepare_search_query_string(query: &SearchQuery, max_chars: usize) -> Result<(String, bool), ProtocolCallError> {
    let mut combined = query.query.trim().to_owned();
    if !query.domains.is_empty() && !combined.contains("site:") {
        let site_clause = query
            .domains
            .iter()
            .map(|d| format!("site:{}", d.trim()))
            .collect::<Vec<_>>()
            .join(" OR ");
        let candidate = format!("{combined} ({site_clause})");
        if candidate.chars().count() <= max_chars {
            combined = candidate;
        }
    }
    let truncated = combined.chars().count() > max_chars;
    let used = truncate_deepseek_query(&combined, max_chars);
    if used.is_empty() {
        return Err(ProtocolCallError::fatal("search query must not be empty"));
    }
    Ok((used, truncated))
}

fn build_search_user_prompt(query_used: &str, query: &SearchQuery) -> String {
    let mut prompt = format!(
        "Search the web using deepseek_web_search for: {query_used}\n\
         Return complete, comprehensive factual findings grounded strictly in the search results. \
         Preserve all exact technical details, identifiers, parameter names, code snippets, \
         version numbers, paths, and URLs verbatim without truncating or omitting details."
    );
    if let Some(ori) = query.ori_question.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\nContext question: {ori}"));
    }
    if let Some(days) = query.recency_days {
        prompt.push_str(&format!("\nPrefer sources published within the last {days} days."));
    }
    prompt
}

async fn post_deepseek_json(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    proto: DeepSeekWebProtocol,
    payload: &Value,
) -> Result<Value, ProtocolCallError> {
    let mut req = client.post(endpoint).json(payload);
    req = match proto {
        DeepSeekWebProtocol::Anthropic | DeepSeekWebProtocol::Auto => req
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION),
        DeepSeekWebProtocol::Responses
        | DeepSeekWebProtocol::ChatCompletions
        | DeepSeekWebProtocol::LegacyTools => req.bearer_auth(api_key),
    };

    let resp = req
        .send()
        .await
        .map_err(|e| ProtocolCallError::fatal(format!("request failed ({endpoint}): {e}")))?;
    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| ProtocolCallError::fatal(format!("response read failed: {e}")))?;

    if !status.is_success() {
        let msg = format!("HTTP {}: {}", status.as_u16(), clip_error_body(&body_text));
        return if is_protocol_mismatch_http(status.as_u16(), &body_text) {
            Err(ProtocolCallError::fallback(msg))
        } else {
            Err(ProtocolCallError::fatal(msg))
        };
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .map_err(|e| ProtocolCallError::fatal(format!("invalid JSON response: {e}")))?;

    // DeepSeek web tools may return HTTP 200 with a JSON error envelope on generation failure.
    if let Some(err_msg) = detect_http200_error(&parsed) {
        return Err(ProtocolCallError::fatal(err_msg));
    }
    Ok(parsed)
}

fn detect_http200_error(parsed: &Value) -> Option<String> {
    if parsed.get("type").and_then(Value::as_str) == Some("error")
        || parsed.get("status").and_then(Value::as_str) == Some("failed")
        || parsed.get("error").is_some_and(|v| !v.is_null())
    {
        let msg = parsed
            .pointer("/error/message")
            .or_else(|| parsed.pointer("/error/code"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| clip_error_body(&parsed.to_string()));
        return Some(format!("API error response: {msg}"));
    }
    None
}

async fn search_via_anthropic(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, ProtocolCallError> {
    let (query_used, _) = prepare_search_query_string(query, DEEPSEEK_CHAT_MAX_QUERY_CHARS)?;
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::Anthropic,
        DeepSeekOp::Search,
    );
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_tokens": 8192,
        "stream": false,
        "thinking": { "type": "disabled" },
        "tools": [
            { "type": "deepseek_web_search", "name": "deepseek_web_search" }
        ],
        "messages": [
            { "role": "user", "content": build_search_user_prompt(&query_used, query) }
        ]
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::Anthropic,
        &payload,
    )
    .await?;

    let mut hits = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let mut tool_errors = Vec::new();
    let mut text_parts = Vec::new();

    if let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_search_tool_result" => {
                    if let Some(obj) = block.get("content").and_then(Value::as_object) {
                        if obj.get("type").and_then(Value::as_str)
                            == Some("web_search_tool_result_error")
                        {
                            let code = obj
                                .get("error_code")
                                .and_then(Value::as_str)
                                .unwrap_or("unavailable");
                            tool_errors.push(code.to_owned());
                        }
                    } else if let Some(items) = block.get("content").and_then(Value::as_array) {
                        for item in items {
                            if item.get("type").and_then(Value::as_str)
                                == Some("web_search_tool_result_error")
                            {
                                let code = item
                                    .get("error_code")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unavailable");
                                tool_errors.push(code.to_owned());
                                continue;
                            }
                            push_normalized_hit(item, &mut hits, &mut seen_urls);
                        }
                    }
                }
                "text" => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        text_parts.push(t.to_owned());
                    }
                    if let Some(citations) = block.get("citations").and_then(Value::as_array) {
                        for cite in citations {
                            push_citation_hit(cite, &mut hits, &mut seen_urls);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let answer_summary = non_empty_trimmed(text_parts.concat());
    finalize_web_tool_search_outcome(
        query_used,
        query.max_results,
        hits,
        answer_summary,
        tool_errors,
    )
}

async fn search_via_responses(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, ProtocolCallError> {
    let (query_used, _) = prepare_search_query_string(query, DEEPSEEK_CHAT_MAX_QUERY_CHARS)?;
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::Responses,
        DeepSeekOp::Search,
    );
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_output_tokens": 8192,
        "stream": false,
        "reasoning": { "effort": "none" },
        "tools": [
            { "type": "deepseek_web_search" }
        ],
        "input": build_search_user_prompt(&query_used, query)
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::Responses,
        &payload,
    )
    .await?;

    let mut hits = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let mut tool_errors = Vec::new();
    let mut text_parts = Vec::new();

    if let Some(items) = parsed.get("output").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_search_call" => {
                    if item.get("status").and_then(Value::as_str) == Some("failed") {
                        let code = item
                            .pointer("/error/code")
                            .and_then(Value::as_str)
                            .unwrap_or("unavailable");
                        tool_errors.push(code.to_owned());
                    }
                    if let Some(sources) = item.pointer("/action/sources").and_then(Value::as_array)
                    {
                        for src in sources {
                            push_normalized_hit(src, &mut hits, &mut seen_urls);
                        }
                    }
                    if let Some(page) = item.get("page").filter(|v| v.is_object()) {
                        push_normalized_hit(page, &mut hits, &mut seen_urls);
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
                                    push_citation_hit(ann, &mut hits, &mut seen_urls);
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

    let answer_summary = non_empty_trimmed(text_parts.concat());
    finalize_web_tool_search_outcome(
        query_used,
        query.max_results,
        hits,
        answer_summary,
        tool_errors,
    )
}

async fn search_via_chat_completions(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, ProtocolCallError> {
    let (query_used, _) = prepare_search_query_string(query, DEEPSEEK_CHAT_MAX_QUERY_CHARS)?;
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::ChatCompletions,
        DeepSeekOp::Search,
    );
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_tokens": 8192,
        "stream": false,
        "thinking": { "type": "disabled" },
        "tools": [
            { "type": "deepseek_web_search" }
        ],
        "messages": [
            { "role": "user", "content": build_search_user_prompt(&query_used, query) }
        ]
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::ChatCompletions,
        &payload,
    )
    .await?;

    let mut hits = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let mut tool_errors = Vec::new();
    let mut answer_summary = None;

    if let Some(msg) = parsed.pointer("/choices/0/message") {
        if let Some(content) = non_empty_str(msg.get("content")) {
            answer_summary = Some(content.to_owned());
        }
        if let Some(steps) = msg.get("server_tool_calls").and_then(Value::as_array) {
            for step in steps {
                if let Some(calls) = step.get("calls").and_then(Value::as_array) {
                    for call in calls {
                        if call.get("status").and_then(Value::as_str) == Some("failed") {
                            let code = call
                                .pointer("/error/code")
                                .and_then(Value::as_str)
                                .unwrap_or("unavailable");
                            tool_errors.push(code.to_owned());
                        }
                        if let Some(sources) = call.get("sources").and_then(Value::as_array) {
                            for src in sources {
                                push_normalized_hit(src, &mut hits, &mut seen_urls);
                            }
                        }
                        if let Some(page) = call.get("page").filter(|v| v.is_object()) {
                            push_normalized_hit(page, &mut hits, &mut seen_urls);
                        }
                    }
                }
            }
        }
        if let Some(anns) = msg.get("annotations").and_then(Value::as_array) {
            for ann in anns {
                let target = ann.get("url_citation").unwrap_or(ann);
                push_citation_hit(target, &mut hits, &mut seen_urls);
            }
        }
    }

    finalize_web_tool_search_outcome(
        query_used,
        query.max_results,
        hits,
        answer_summary,
        tool_errors,
    )
}

fn finalize_web_tool_search_outcome(
    query_used: String,
    max_results: usize,
    mut hits: Vec<SearchHit>,
    answer_summary: Option<String>,
    tool_errors: Vec<String>,
) -> Result<SearchOutcome, ProtocolCallError> {
    if hits.is_empty() {
        if !tool_errors.is_empty() {
            return Err(ProtocolCallError::fatal(format!(
                "deepseek_web_search tool error: {}",
                tool_errors.join(", ")
            )));
        }
        return Err(ProtocolCallError::fatal(
            "deepseek_web_search returned 0 structured results",
        ));
    }
    hits.truncate(max_results.clamp(1, 50));
    for (idx, hit) in hits.iter_mut().enumerate() {
        hit.rank = idx + 1;
    }
    let warnings = if !tool_errors.is_empty() {
        vec![format!(
            "partial deepseek_web_search tool errors: {}",
            tool_errors.join(", ")
        )]
    } else {
        Vec::new()
    };
    Ok(SearchOutcome {
        provider: "deepseek".to_owned(),
        query_used,
        hits,
        answer_summary,
        warnings,
    })
}

async fn search_legacy_tools(
    query: &SearchQuery,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<SearchOutcome, ProtocolCallError> {
    let (query_used, was_truncated) = prepare_search_query_string(query, DEEPSEEK_MAX_QUERY_CHARS)?;
    let count = query.max_results.clamp(1, 50);
    let mut payload = json!({
        "query": query_used,
        "count": count,
        "need_content": query.need_content,
    });
    if let Some(ori) = query
        .ori_question
        .as_deref()
        .map(|q| truncate_deepseek_query(q, DEEPSEEK_MAX_QUERY_CHARS))
        .filter(|q| !q.is_empty())
    {
        payload["ori_question"] = Value::String(ori);
    }

    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::LegacyTools,
        DeepSeekOp::Search,
    );
    let client = rt.build_api_client().map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::LegacyTools,
        &payload,
    )
    .await?;

    let items = extract_result_array(&parsed);
    let mut hits = Vec::with_capacity(items.len());
    let mut seen_urls = BTreeSet::new();
    for item in items {
        push_normalized_hit(item, &mut hits, &mut seen_urls);
    }
    for (idx, hit) in hits.iter_mut().enumerate() {
        hit.rank = idx + 1;
    }

    let mut warnings = Vec::new();
    if was_truncated {
        warnings.push(format!(
            "query truncated to {DEEPSEEK_MAX_QUERY_CHARS} Unicode chars for DeepSeek Search API"
        ));
    }

    Ok(SearchOutcome {
        provider: "deepseek".to_owned(),
        query_used,
        hits,
        answer_summary: None,
        warnings,
    })
}

/// Extracted document returned by [`DeepSeekFetchProvider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepSeekFetchOutcome {
    pub title: String,
    pub content: String,
    pub final_url: String,
}

/// DeepSeek URL reader provider using server-side `deepseek_read_url` over
/// Anthropic Messages / OpenAI Responses / Chat Completions (or opt-in legacy `/tools/fetch`).
pub struct DeepSeekFetchProvider;

impl DeepSeekFetchProvider {
    pub fn is_configured(rt: &WebResearchRuntimeConfig) -> bool {
        rt.deepseek_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    /// Validates `raw_url` against `egress_policy` (blocking private/loopback/metadata/userinfo
    /// and enforcing `<= 8192` chars) BEFORE sending the URL to DeepSeek.
    pub async fn fetch(
        raw_url: &str,
        egress_policy: &WebEgressPolicy,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<DeepSeekFetchOutcome, String> {
        Self::fetch_with_focus(raw_url, None, egress_policy, rt).await
    }

    /// Like [`Self::fetch`], with an optional `extract_focus` directive instructing `deepseek_read_url`
    /// to extract matching sections/code/identifiers verbatim from large documents.
    pub async fn fetch_with_focus(
        raw_url: &str,
        extract_focus: Option<&str>,
        egress_policy: &WebEgressPolicy,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<DeepSeekFetchOutcome, String> {
        let api_key = rt
            .deepseek_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "DeepSeek API key not configured".to_owned())?;

        let parsed_url = parse_and_validate_url_syntax(raw_url).map_err(|e| e.to_string())?;
        validate_url_static_policy(&parsed_url, egress_policy).map_err(|e| e.to_string())?;
        let focus = extract_focus.map(str::trim).filter(|s| !s.is_empty());

        let candidates = resolve_deepseek_protocol_candidates(
            rt.deepseek_protocol,
            &rt.deepseek_base_url,
            rt.deepseek_protocol_hint,
        );
        let allow_fallback = rt.deepseek_protocol == DeepSeekWebProtocol::Auto;
        let mut errors = Vec::new();

        for proto in candidates {
            let attempt = match proto {
                DeepSeekWebProtocol::LegacyTools => {
                    fetch_legacy_tools(parsed_url.as_str(), api_key, rt).await
                }
                DeepSeekWebProtocol::Anthropic | DeepSeekWebProtocol::Auto => {
                    fetch_via_anthropic(parsed_url.as_str(), focus, api_key, rt).await
                }
                DeepSeekWebProtocol::Responses => {
                    fetch_via_responses(parsed_url.as_str(), focus, api_key, rt).await
                }
                DeepSeekWebProtocol::ChatCompletions => {
                    fetch_via_chat_completions(parsed_url.as_str(), focus, api_key, rt).await
                }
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

        Err(format!("DeepSeek read_url failed: {}", errors.join("; ")))
    }
}

fn build_read_url_prompt(url: &str, extract_focus: Option<&str>) -> String {
    if let Some(focus) = extract_focus.map(str::trim).filter(|s| !s.is_empty()) {
        return format!(
            "Read the following webpage using deepseek_read_url and faithfully extract verbatim all \
             sections, code blocks, identifiers, parameters, tables, and technical details matching \
             this focus:\n\nFocus: {focus}\n\nPreserve exact source code, names, and values verbatim \
             without omitting details. If the retrieved page is truncated before or inside the \
             requested section, state that explicitly and do not invent information outside the \
             page:\n\n{url}"
        );
    }
    format!(
        "Read the following webpage using deepseek_read_url and faithfully extract its full factual \
         content in clean Markdown (preserve headings, code blocks, version numbers, tables, and \
         important technical details verbatim; do not invent information outside the page):\n\n{url}"
    )
}

async fn fetch_via_anthropic(
    url: &str,
    extract_focus: Option<&str>,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<DeepSeekFetchOutcome, ProtocolCallError> {
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::Anthropic,
        DeepSeekOp::Fetch,
    );
    // Explicitly disable thinking on `deepseek-flash` (which enables thinking by default)
    // so `deepseek_read_url` executes direct `read_link` extraction quickly without spending
    // output tokens on internal reasoning.
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_tokens": 8192,
        "stream": false,
        "thinking": { "type": "disabled" },
        "tools": [
            { "type": "deepseek_read_url", "name": "deepseek_read_url" }
        ],
        "messages": [
            { "role": "user", "content": build_read_url_prompt(url, extract_focus) }
        ]
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::Anthropic,
        &payload,
    )
    .await?;

    let mut saw_read_success = false;
    let mut fetch_errors = Vec::new();
    let mut title = String::new();
    let mut final_url = url.to_owned();
    let mut inline_data = String::new();
    let mut text_parts = Vec::new();

    if let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_fetch_tool_result" => {
                    let inner = block.get("content").unwrap_or(&Value::Null);
                    if inner.get("type").and_then(Value::as_str)
                        == Some("web_fetch_tool_result_error")
                    {
                        let code = inner
                            .get("error_code")
                            .and_then(Value::as_str)
                            .unwrap_or("unavailable");
                        fetch_errors.push(code.to_owned());
                    } else {
                        saw_read_success = true;
                        if let Some(u) = non_empty_str(inner.get("url")) {
                            final_url = u.to_owned();
                        }
                        if let Some(t) = non_empty_str(inner.pointer("/content/title"))
                            .or_else(|| non_empty_str(inner.get("title")))
                        {
                            title = t.to_owned();
                        }
                        if let Some(d) = non_empty_str(inner.pointer("/content/source/data")) {
                            inline_data = d.to_owned();
                        }
                    }
                }
                "text" => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        text_parts.push(t.trim().to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    finalize_read_url_outcome(
        saw_read_success,
        fetch_errors,
        title,
        final_url,
        inline_data,
        text_parts.join("\n\n"),
    )
}

async fn fetch_via_responses(
    url: &str,
    extract_focus: Option<&str>,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<DeepSeekFetchOutcome, ProtocolCallError> {
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::Responses,
        DeepSeekOp::Fetch,
    );
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_output_tokens": 8192,
        "stream": false,
        "reasoning": { "effort": "none" },
        "tools": [
            { "type": "deepseek_read_url" }
        ],
        "input": build_read_url_prompt(url, extract_focus)
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::Responses,
        &payload,
    )
    .await?;

    let mut saw_read_success = false;
    let mut fetch_errors = Vec::new();
    let mut title = String::new();
    let mut final_url = url.to_owned();
    let mut text_parts = Vec::new();

    if let Some(items) = parsed.get("output").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_search_call" => {
                    let is_read = item.get("kind").and_then(Value::as_str) == Some("read_link")
                        || matches!(
                            item.pointer("/action/type").and_then(Value::as_str),
                            Some("read_link" | "open_page")
                        );
                    if !is_read {
                        continue;
                    }
                    if item.get("status").and_then(Value::as_str) == Some("failed") {
                        let code = item
                            .pointer("/error/code")
                            .and_then(Value::as_str)
                            .unwrap_or("unavailable");
                        fetch_errors.push(code.to_owned());
                    } else {
                        saw_read_success = true;
                        if let Some(u) = non_empty_str(item.pointer("/page/url"))
                            .or_else(|| non_empty_str(item.pointer("/action/url")))
                        {
                            final_url = u.to_owned();
                        }
                        if let Some(t) = non_empty_str(item.pointer("/page/title")) {
                            title = t.to_owned();
                        }
                    }
                }
                "message" => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(t) = part.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                text_parts.push(t.trim().to_owned());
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

    finalize_read_url_outcome(
        saw_read_success,
        fetch_errors,
        title,
        final_url,
        String::new(),
        text_parts.join("\n\n"),
    )
}

async fn fetch_via_chat_completions(
    url: &str,
    extract_focus: Option<&str>,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<DeepSeekFetchOutcome, ProtocolCallError> {
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::ChatCompletions,
        DeepSeekOp::Fetch,
    );
    let payload = json!({
        "model": resolved_deepseek_model(rt),
        "max_tokens": 8192,
        "stream": false,
        "thinking": { "type": "disabled" },
        "tools": [
            { "type": "deepseek_read_url" }
        ],
        "messages": [
            { "role": "user", "content": build_read_url_prompt(url, extract_focus) }
        ]
    });
    let client = build_llm_web_client(rt).map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::ChatCompletions,
        &payload,
    )
    .await?;

    let mut saw_read_success = false;
    let mut fetch_errors = Vec::new();
    let mut title = String::new();
    let mut final_url = url.to_owned();
    let mut assistant_text = String::new();

    if let Some(msg) = parsed.pointer("/choices/0/message") {
        if let Some(steps) = msg.get("server_tool_calls").and_then(Value::as_array) {
            for step in steps {
                if let Some(calls) = step.get("calls").and_then(Value::as_array) {
                    for call in calls {
                        let is_read = call.get("kind").and_then(Value::as_str) == Some("read_link")
                            || call.get("type").and_then(Value::as_str)
                                == Some("deepseek_read_url")
                            || call.pointer("/action/type").and_then(Value::as_str)
                                == Some("read_link");
                        if !is_read {
                            continue;
                        }
                        if call.get("status").and_then(Value::as_str) == Some("failed") {
                            let code = call
                                .pointer("/error/code")
                                .and_then(Value::as_str)
                                .unwrap_or("unavailable");
                            fetch_errors.push(code.to_owned());
                        } else {
                            saw_read_success = true;
                            if let Some(u) = non_empty_str(call.pointer("/page/url"))
                                .or_else(|| non_empty_str(call.pointer("/action/url")))
                            {
                                final_url = u.to_owned();
                            }
                            if let Some(t) = non_empty_str(call.pointer("/page/title")) {
                                title = t.to_owned();
                            }
                        }
                    }
                }
            }
        }
        if let Some(c) = msg.get("content").and_then(Value::as_str) {
            assistant_text = c.trim().to_owned();
        }
    }

    finalize_read_url_outcome(
        saw_read_success,
        fetch_errors,
        title,
        final_url,
        String::new(),
        assistant_text,
    )
}

fn finalize_read_url_outcome(
    saw_read_success: bool,
    fetch_errors: Vec<String>,
    title: String,
    final_url: String,
    inline_data: String,
    assistant_text: String,
) -> Result<DeepSeekFetchOutcome, ProtocolCallError> {
    if !saw_read_success {
        if !fetch_errors.is_empty() {
            return Err(ProtocolCallError::fatal(format!(
                "deepseek_read_url failed ({})",
                fetch_errors.join(", ")
            )));
        }
        return Err(ProtocolCallError::fatal(
            "deepseek_read_url did not execute read_link for target URL",
        ));
    }
    let content = if !assistant_text.trim().is_empty() {
        assistant_text.trim().to_owned()
    } else {
        inline_data.trim().to_owned()
    };
    if content.is_empty() {
        return Err(ProtocolCallError::fatal(
            "deepseek_read_url returned empty extracted content",
        ));
    }
    Ok(DeepSeekFetchOutcome {
        title,
        content,
        final_url,
    })
}

async fn fetch_legacy_tools(
    url: &str,
    api_key: &str,
    rt: &WebResearchRuntimeConfig,
) -> Result<DeepSeekFetchOutcome, ProtocolCallError> {
    let endpoint = derive_endpoint_inner(
        &rt.deepseek_base_url,
        DeepSeekWebProtocol::LegacyTools,
        DeepSeekOp::Fetch,
    );
    let client = rt.build_api_client().map_err(ProtocolCallError::fatal)?;
    let parsed = post_deepseek_json(
        &client,
        &endpoint,
        api_key,
        DeepSeekWebProtocol::LegacyTools,
        &json!({ "url": url }),
    )
    .await?;

    let container = parsed
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(&parsed);
    let title = non_empty_str(container.get("title"))
        .unwrap_or_default()
        .to_owned();
    let content = non_empty_str(container.get("content"))
        .or_else(|| non_empty_str(container.get("markdown")))
        .unwrap_or_default()
        .to_owned();
    let final_url = non_empty_str(container.get("final_url"))
        .or_else(|| non_empty_str(container.get("url")))
        .unwrap_or(url)
        .to_owned();

    if content.is_empty() {
        return Err(ProtocolCallError::fatal(
            "DeepSeek legacy fetch returned empty content",
        ));
    }
    Ok(DeepSeekFetchOutcome {
        title,
        content,
        final_url,
    })
}

fn push_normalized_hit(item: &Value, hits: &mut Vec<SearchHit>, seen_urls: &mut BTreeSet<String>) {
    let Some(url) = non_empty_str(item.get("url")).or_else(|| non_empty_str(item.get("link")))
    else {
        return;
    };
    if !seen_urls.insert(url.to_owned()) {
        return;
    }
    let title = non_empty_str(item.get("title")).unwrap_or(url).to_owned();
    let snippet = non_empty_str(item.get("snippet"))
        .or_else(|| non_empty_str(item.get("description")))
        .unwrap_or_default()
        .to_owned();
    let summary = non_empty_str(item.get("summary")).map(str::to_owned);
    let content = non_empty_str(item.get("content")).map(str::to_owned);
    let published_at = non_empty_str(item.get("published_at"))
        .or_else(|| non_empty_str(item.get("page_age")))
        .or_else(|| non_empty_str(item.get("publish_time")))
        .or_else(|| non_empty_str(item.get("date")))
        .map(str::to_owned);
    let score = item
        .get("rerank_score")
        .or_else(|| item.get("score"))
        .and_then(Value::as_f64);

    hits.push(SearchHit {
        rank: hits.len() + 1,
        title,
        url: url.to_owned(),
        snippet,
        summary,
        content,
        published_at,
        provider: "deepseek".to_owned(),
        score,
    });
}

fn push_citation_hit(cite: &Value, hits: &mut Vec<SearchHit>, seen_urls: &mut BTreeSet<String>) {
    let Some(url) = non_empty_str(cite.get("url")) else {
        return;
    };
    let cited_text = non_empty_str(cite.get("cited_text")).unwrap_or_default();
    if !seen_urls.insert(url.to_owned()) {
        if !cited_text.is_empty()
            && let Some(existing) = hits.iter_mut().find(|h| h.url == url)
            && !existing.snippet.contains(cited_text)
        {
            if existing.snippet.is_empty() {
                existing.snippet = cited_text.to_owned();
            } else {
                existing.snippet.push('\n');
                existing.snippet.push_str(cited_text);
            }
        }
        return;
    }
    let title = non_empty_str(cite.get("title")).unwrap_or(url).to_owned();
    hits.push(SearchHit {
        rank: hits.len() + 1,
        title,
        url: url.to_owned(),
        snippet: cited_text.to_owned(),
        summary: None,
        content: None,
        published_at: None,
        provider: "deepseek".to_owned(),
        score: None,
    });
}

fn non_empty_trimmed(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_result_array(root: &Value) -> Vec<&Value> {
    let candidate = root
        .get("results")
        .or_else(|| root.get("items"))
        .or_else(|| root.get("pages"))
        .or_else(|| root.pointer("/data/results"))
        .or_else(|| root.pointer("/data/items"))
        .or_else(|| root.pointer("/data/pages"))
        .or_else(|| root.as_array().map(|_| root));
    candidate
        .and_then(Value::as_array)
        .map(|arr| arr.iter().collect())
        .unwrap_or_default()
}

fn clip_error_body(raw: &str) -> String {
    raw.trim().chars().take(240).collect()
}
