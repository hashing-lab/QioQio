//! Native DeepSeek Search (`POST /tools/search`) and Fetch (`POST /tools/fetch`) API adapters.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{SearchHit, SearchOutcome, SearchProvider, SearchQuery, WebResearchRuntimeConfig};
use crate::web::egress::{
    WebEgressPolicy, parse_and_validate_url_syntax, validate_url_and_resolve,
};

pub const DEEPSEEK_DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";
pub const DEEPSEEK_MAX_QUERY_CHARS: usize = 128;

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

/// DeepSeek standalone web search provider (`POST <base_url>/tools/search`).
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

        let mut combined_query = query.query.trim().to_owned();
        if !query.domains.is_empty() && !combined_query.contains("site:") {
            let site_clause = query
                .domains
                .iter()
                .map(|d| format!("site:{}", d.trim()))
                .collect::<Vec<_>>()
                .join(" OR ");
            let candidate = format!("{combined_query} ({site_clause})");
            if candidate.chars().count() <= DEEPSEEK_MAX_QUERY_CHARS {
                combined_query = candidate;
            }
        }
        let query_used = truncate_deepseek_query(&combined_query, DEEPSEEK_MAX_QUERY_CHARS);
        if query_used.is_empty() {
            return Err("search query must not be empty".to_owned());
        }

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

        let endpoint = format!("{}/tools/search", rt.deepseek_base_url.trim_end_matches('/'));
        let client = rt.build_api_client()?;
        let resp = client
            .post(&endpoint)
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("DeepSeek search request failed: {e}"))?;

        let status = resp.status();
        let body_text = resp
            .text()
            .await
            .map_err(|e| format!("DeepSeek search response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "DeepSeek search returned HTTP {}: {}",
                status.as_u16(),
                clip_error_body(&body_text)
            ));
        }

        let parsed: Value = serde_json::from_str(&body_text)
            .map_err(|e| format!("DeepSeek search returned invalid JSON: {e}"))?;
        let items = extract_result_array(&parsed);

        let mut hits = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let Some(url) = item
                .get("url")
                .or_else(|| item.get("link"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| !u.is_empty())
            else {
                continue;
            };
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(url)
                .to_owned();
            let snippet = item
                .get("snippet")
                .or_else(|| item.get("description"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned();
            let summary = item
                .get("summary")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let published_at = item
                .get("published_at")
                .or_else(|| item.get("publish_time"))
                .or_else(|| item.get("date"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let score = item
                .get("rerank_score")
                .or_else(|| item.get("score"))
                .and_then(Value::as_f64);

            hits.push(SearchHit {
                rank: idx + 1,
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

        let mut warnings = Vec::new();
        if combined_query.chars().count() > DEEPSEEK_MAX_QUERY_CHARS {
            warnings.push(format!(
                "query truncated to {DEEPSEEK_MAX_QUERY_CHARS} Unicode chars for DeepSeek Search API"
            ));
        }

        Ok(SearchOutcome {
            provider: "deepseek".to_owned(),
            query_used,
            hits,
            warnings,
        })
    }
}

/// Extracted document returned by [`DeepSeekFetchProvider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepSeekFetchOutcome {
    pub title: String,
    pub content: String,
    pub final_url: String,
}

/// DeepSeek standalone web fetch provider (`POST <base_url>/tools/fetch`).
pub struct DeepSeekFetchProvider;

impl DeepSeekFetchProvider {
    pub fn is_configured(rt: &WebResearchRuntimeConfig) -> bool {
        rt.deepseek_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    /// Validates `raw_url` against `egress_policy` (blocking private/loopback/metadata/userinfo
    /// and enforcing `<= 8192` chars) BEFORE sending the URL to DeepSeek's fetch endpoint.
    pub async fn fetch(
        raw_url: &str,
        egress_policy: &WebEgressPolicy,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<DeepSeekFetchOutcome, String> {
        let api_key = rt
            .deepseek_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "DeepSeek API key not configured".to_owned())?;

        let parsed_url = parse_and_validate_url_syntax(raw_url).map_err(|e| e.to_string())?;
        validate_url_and_resolve(&parsed_url, egress_policy)
            .await
            .map_err(|e| e.to_string())?;

        let endpoint = format!("{}/tools/fetch", rt.deepseek_base_url.trim_end_matches('/'));
        let client = rt.build_api_client()?;
        let resp = client
            .post(&endpoint)
            .bearer_auth(api_key)
            .json(&json!({ "url": parsed_url.as_str() }))
            .send()
            .await
            .map_err(|e| format!("DeepSeek fetch request failed: {e}"))?;

        let status = resp.status();
        let body_text = resp
            .text()
            .await
            .map_err(|e| format!("DeepSeek fetch response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "DeepSeek fetch returned HTTP {}: {}",
                status.as_u16(),
                clip_error_body(&body_text)
            ));
        }

        let parsed: Value = serde_json::from_str(&body_text)
            .map_err(|e| format!("DeepSeek fetch returned invalid JSON: {e}"))?;
        let container = parsed
            .get("data")
            .filter(|v| v.is_object())
            .unwrap_or(&parsed);
        let title = container
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let content = container
            .get("content")
            .or_else(|| container.get("markdown"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let final_url = container
            .get("final_url")
            .or_else(|| container.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| parsed_url.as_str())
            .to_owned();

        if content.is_empty() {
            return Err("DeepSeek fetch returned empty content".to_owned());
        }
        Ok(DeepSeekFetchOutcome {
            title,
            content,
            final_url,
        })
    }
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
