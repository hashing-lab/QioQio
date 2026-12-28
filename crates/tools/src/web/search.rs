//! Read-only `web_search` tool implementing API-first search (DeepSeek / Tavily / Brave /
//! Exa / SearXNG / Custom JSON) with automatic fallback to browser extension SERP search
//! and keyless public academic sources, logging to `search_log.jsonl` and pre-caching
//! prefetched full-page bodies to `.qioqio/research/<session_id>/sources/`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::WebToolsConfig;
use super::browser_bridge::BrowserExtensionClient;
use super::egress::WebEgressPolicy;
use super::providers::{
    PublicAcademicFallbackProvider, SearchOutcome, SearchProvider, SearchQuery,
    WebResearchRuntimeConfig, build_provider_by_id, ordered_api_providers_for_runtime,
};
use super::snapshot::{SearchLogEntry, append_search_log, write_source_snapshot};
use super::wrap_untrusted_source;

const DEFAULT_MAX_RESULTS: usize = 20;

/// Built-in read-only web search tool (`web_search`).
pub struct WebSearchTool {
    config: WebToolsConfig,
}

impl WebSearchTool {
    pub fn new(config: WebToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "query": {
                    "type": "string",
                    "description": "Search query string. Keep concise and specific; supports site:/-site: operators."
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "description": "Maximum number of results to return (default: 20, max: 50)."
                },
                "provider": {
                    "type": "string",
                    "enum": [
                        "auto",
                        "deepseek",
                        "bigmodel",
                        "tavily",
                        "brave",
                        "exa",
                        "searxng",
                        "custom_json",
                        "browser_extension",
                        "public_academic",
                        "arxiv",
                        "openalex",
                        "crossref",
                        "wikipedia"
                    ],
                    "description": "Optional explicit provider override (default: 'auto' API-first chain)."
                },
                "ori_question": {
                    "type": "string",
                    "description": "Optional original user research question to improve semantic reranking (e.g. DeepSeek Search)."
                },
                "prefetch_top_k_content": {
                    "type": "boolean",
                    "description": "When true, asks supported API providers (e.g. DeepSeek Search) to return page bodies and pre-caches them into session snapshots."
                },
                "domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional domain allowlist filter for search results."
                },
                "recency_days": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 3650,
                    "description": "Optional recency window in days (used by providers supporting freshness filtering)."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["query"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "web_search",
            "Searches the public web using API-first providers (DeepSeek Web Search, BigModel Web Search, Tavily, Brave, Exa, SearXNG, Custom JSON) with automatic fallback to browser-extension SERP search and keyless public academic sources. Persists queries to session search_log.jsonl.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["web".to_owned(), "research".to_owned(), "search".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if matches!(self.config.egress_policy, WebEgressPolicy::Offline)
            && !super::egress::is_egress_key_approved("web_search")
        {
            return Ok(ToolOutput::err(
                "web_search blocked: outbound web access is disabled by offline egress policy.",
            ));
        }

        let raw_query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if raw_query.is_empty() {
            return Ok(ToolOutput::err("web_search requires a non-empty 'query'"));
        }

        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, 50);
        let requested_provider = args
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.primary_provider);
        let ori_question = args
            .get("ori_question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let need_content = args
            .get("prefetch_top_k_content")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let domains: Vec<String> = args
            .get("domains")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let recency_days = args
            .get("recency_days")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());

        let search_query = SearchQuery {
            query: raw_query.to_owned(),
            max_results,
            ori_question,
            need_content,
            domains,
            recency_days,
            language: None,
        };

        let rt = WebResearchRuntimeConfig::resolve(
            &ctx.env,
            self.config.deepseek_base_url.as_deref(),
            Duration::from_secs(self.config.fetch_timeout_secs),
            self.config.proxy_url.clone(),
        );

        let mut attempt_errors: Vec<String> = Vec::new();
        let outcome = self
            .run_search_chain(
                requested_provider,
                &search_query,
                &rt,
                ctx.session_id.as_str(),
                &mut attempt_errors,
            )
            .await;

        let outcome = match outcome {
            Some(out) => out,
            None => {
                return Ok(ToolOutput::err(format!(
                    "web_search failed across all available channels: {}",
                    if attempt_errors.is_empty() {
                        "no configured search providers available".to_owned()
                    } else {
                        attempt_errors.join("; ")
                    }
                )));
            }
        };

        let log_urls: Vec<String> = outcome.hits.iter().map(|h| h.url.clone()).collect();
        let _ = append_search_log(
            &ctx.work_dir,
            ctx.session_id.as_str(),
            &SearchLogEntry {
                timestamp_utc: chrono::Utc::now().to_rfc3339(),
                provider: outcome.provider.clone(),
                query: outcome.query_used.clone(),
                ori_question: search_query.ori_question.clone(),
                hit_count: outcome.hits.len(),
                urls: log_urls,
            },
        );

        // Pre-cache any returned full page content (e.g. DeepSeek need_content=true) into sources/.
        let mut precached_paths: BTreeMap<usize, (String, String)> = BTreeMap::new();
        for hit in &outcome.hits {
            if let Some(body) = hit.content.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && let Ok(snap) = write_source_snapshot(
                    &ctx.work_dir,
                    ctx.session_id.as_str(),
                    &hit.url,
                    &hit.url,
                    &hit.title,
                    "api",
                    body,
                    None,
                )
            {
                precached_paths.insert(
                    hit.rank,
                    (
                        snap.meta.source_id,
                        snap.markdown_path.display().to_string(),
                    ),
                );
            }
        }

        let mut raw_hits_text = String::new();
        if let Some(summary) = outcome
            .answer_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            raw_hits_text.push_str("=== Full Search Findings ===\n");
            raw_hits_text.push_str(summary);
            raw_hits_text.push_str("\n\n=== Search Results ===\n");
        }
        for hit in &outcome.hits {
            raw_hits_text.push_str(&format!("[{}] {}\nURL: {}\n", hit.rank, hit.title, hit.url));
            if let Some(pub_at) = hit.published_at.as_deref() {
                raw_hits_text.push_str(&format!("Published: {pub_at}\n"));
            }
            if let Some(score) = hit.score {
                raw_hits_text.push_str(&format!("Score: {score:.3}\n"));
            }
            if !hit.snippet.is_empty() {
                raw_hits_text.push_str(&format!("Snippet: {}\n", hit.snippet));
            }
            if let Some(summary) = hit.summary.as_deref() {
                raw_hits_text.push_str(&format!("Summary: {summary}\n"));
            }
            if let Some(body) = hit.content.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && body != hit.snippet.trim()
            {
                raw_hits_text.push_str(&format!("Content:\n{body}\n"));
            }
            if let Some((sid, path)) = precached_paths.get(&hit.rank) {
                raw_hits_text.push_str(&format!("Cached Snapshot: source_id={sid} path={path}\n"));
            }
            raw_hits_text.push('\n');
        }

        let mut header = format!(
            "Provider: {}\nQuery: {}\nHits: {}",
            outcome.provider,
            outcome.query_used,
            outcome.hits.len()
        );
        if !outcome.warnings.is_empty() {
            header.push_str(&format!("\nWarnings: {}", outcome.warnings.join(" | ")));
        }
        if !attempt_errors.is_empty() {
            header.push_str(&format!("\nFallback Notes: {}", attempt_errors.join(" | ")));
        }

        let body = if outcome.hits.is_empty() {
            format!("{header}\n\n(No results returned.)")
        } else {
            let wrapped = wrap_untrusted_source(
                &format!("search:{}", outcome.provider),
                &outcome.provider,
                raw_hits_text.trim(),
            );
            format!("{header}\n\n{wrapped}")
        };

        Ok(ToolOutput::ok(body)
            .with_metadata("provider", json!(outcome.provider))
            .with_metadata("hit_count", json!(outcome.hits.len()))
            .with_metadata("precached_count", json!(precached_paths.len())))
    }
}

impl WebSearchTool {
    async fn run_search_chain(
        &self,
        requested_provider: &str,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
        session_id: &str,
        attempt_errors: &mut Vec<String>,
    ) -> Option<SearchOutcome> {
        let pref = requested_provider.trim().to_ascii_lowercase();

        // Explicit browser_extension request
        if pref == "browser_extension" {
            if !self.config.enable_browser_extension {
                attempt_errors.push("browser_extension disabled by config".to_owned());
                return None;
            }
            let client = BrowserExtensionClient::from_runtime(rt);
            match client
                .serp_search(session_id, &query.query, None, query.max_results, 45_000)
                .await
            {
                Ok((out, _)) => return Some(out),
                Err(err) => {
                    attempt_errors.push(format!("browser_extension: {err}"));
                    return None;
                }
            }
        }

        // Explicit single academic/keyless provider request
        if matches!(
            pref.as_str(),
            "public_academic" | "arxiv" | "openalex" | "crossref" | "wikipedia"
        ) && let Some(provider) = build_provider_by_id(&pref)
        {
            match provider.search(query, rt).await {
                Ok(out) => return Some(out),
                Err(err) => {
                    attempt_errors.push(format!("{}: {err}", provider.id()));
                    return None;
                }
            }
        }

        // 1. API-first chain (DeepSeek / BigModel -> Tavily -> Brave -> Exa -> SearXNG -> Custom JSON)
        for provider in ordered_api_providers_for_runtime(&pref, rt) {
            if !provider.is_configured(rt) {
                continue;
            }
            match provider.search(query, rt).await {
                Ok(out) => return Some(out),
                Err(err) => attempt_errors.push(format!("{}: {err}", provider.id())),
            }
        }

        // 2. Fallback to paired browser extension SERP search (if enabled & online)
        if self.config.enable_browser_extension {
            let client = BrowserExtensionClient::from_runtime(rt);
            match client
                .serp_search(session_id, &query.query, None, query.max_results, 45_000)
                .await
            {
                Ok((out, _)) if !out.hits.is_empty() || !out.warnings.is_empty() => {
                    return Some(out);
                }
                Ok(_) => {
                    attempt_errors.push("browser_extension returned 0 hits".to_owned());
                }
                Err(err) => attempt_errors.push(format!("browser_extension: {err}")),
            }
        }

        // 3. Final keyless public academic/reference fallback (opt-in for research profiles only;
        //    general/dev/audit profiles fail fast instead of returning unrelated academic papers).
        if !self.config.allow_academic_fallback {
            if attempt_errors.is_empty() {
                attempt_errors.push(
                    "no general web search provider configured (configure TAVILY_API_KEY / BRAVE_API_KEY / EXA_API_KEY / SEARXNG_URL or enable browser extension; pass provider=\"public_academic\"|\"wikipedia\"|\"arxiv\" explicitly for academic lookup)"
                        .to_owned(),
                );
            }
            return None;
        }
        match PublicAcademicFallbackProvider.search(query, rt).await {
            Ok(out) => Some(out),
            Err(err) => {
                attempt_errors.push(format!("public_academic: {err}"));
                None
            }
        }
    }
}
