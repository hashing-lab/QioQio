//! Pluggable search provider traits, credential/env resolution, and auto-chain ordering.

pub mod commercial;
pub mod deepseek;
pub mod public_academic;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, Proxy};
use serde::{Deserialize, Serialize};

use super::egress::{DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_FETCH_TIMEOUT_SECS, DEFAULT_USER_AGENT};

pub use commercial::{
    BraveProvider, CustomJsonSearchProvider, ExaProvider, SearxngProvider, TavilyProvider,
};
pub use deepseek::{
    DEEPSEEK_DEFAULT_BASE_URL, DEEPSEEK_MAX_QUERY_CHARS, DeepSeekFetchOutcome,
    DeepSeekFetchProvider, DeepSeekSearchProvider, truncate_deepseek_query,
};
pub use public_academic::{
    ArxivProvider, CrossrefProvider, OpenAlexProvider, PublicAcademicFallbackProvider,
    WikipediaProvider,
};

/// Normalized search query passed to every [`SearchProvider`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub max_results: usize,
    pub ori_question: Option<String>,
    pub need_content: bool,
    pub domains: Vec<String>,
    pub recency_days: Option<u32>,
    pub language: Option<String>,
}

/// Single normalized search hit returned by any search backend.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub rank: usize,
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

/// Result of executing a search against one provider.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchOutcome {
    pub provider: String,
    pub query_used: String,
    pub hits: Vec<SearchHit>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Runtime credentials and endpoint configuration resolved per tool invocation
/// from `ToolContext.env`, `$QIOQIO_HOME/credentials.toml`, and process env vars.
#[derive(Clone, Debug)]
pub struct WebResearchRuntimeConfig {
    pub timeout: Duration,
    pub proxy_url: Option<String>,
    pub deepseek_api_key: Option<String>,
    pub deepseek_base_url: String,
    pub tavily_api_key: Option<String>,
    pub tavily_base_url: String,
    pub brave_api_key: Option<String>,
    pub brave_base_url: String,
    pub exa_api_key: Option<String>,
    pub exa_base_url: String,
    pub searxng_url: Option<String>,
    pub custom_search_url: Option<String>,
    pub custom_search_api_key: Option<String>,
    pub gateway_base_url: String,
    pub gateway_token: Option<String>,
    pub arxiv_api_url: String,
    pub openalex_api_url: String,
    pub crossref_api_url: String,
    pub wikipedia_api_url: String,
}

impl Default for WebResearchRuntimeConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_FETCH_TIMEOUT_SECS),
            proxy_url: None,
            deepseek_api_key: None,
            deepseek_base_url: DEEPSEEK_DEFAULT_BASE_URL.to_owned(),
            tavily_api_key: None,
            tavily_base_url: "https://api.tavily.com".to_owned(),
            brave_api_key: None,
            brave_base_url: "https://api.search.brave.com".to_owned(),
            exa_api_key: None,
            exa_base_url: "https://api.exa.ai".to_owned(),
            searxng_url: None,
            custom_search_url: None,
            custom_search_api_key: None,
            gateway_base_url: "http://127.0.0.1:18082".to_owned(),
            gateway_token: None,
            arxiv_api_url: "https://export.arxiv.org/api/query".to_owned(),
            openalex_api_url: "https://api.openalex.org/works".to_owned(),
            crossref_api_url: "https://api.crossref.org/works".to_owned(),
            wikipedia_api_url: "https://en.wikipedia.org/w/api.php".to_owned(),
        }
    }
}

impl WebResearchRuntimeConfig {
    /// Resolves API keys and endpoints from `ctx_env` (`ToolContext.env`),
    /// `$QIOQIO_HOME/credentials.toml`, profile overrides, and process env vars.
    pub fn resolve(
        ctx_env: &BTreeMap<String, String>,
        profile_deepseek_base_url: Option<&str>,
        timeout: Duration,
        proxy_url: Option<String>,
    ) -> Self {
        Self::resolve_with_env_fn(
            ctx_env,
            profile_deepseek_base_url,
            timeout,
            proxy_url,
            |key| std::env::var(key).ok(),
        )
    }

    pub fn resolve_with_env_fn(
        ctx_env: &BTreeMap<String, String>,
        profile_deepseek_base_url: Option<&str>,
        timeout: Duration,
        proxy_url: Option<String>,
        process_env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let lookup = |key: &str| -> Option<String> {
            ctx_env
                .get(key)
                .cloned()
                .or_else(|| process_env(key))
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let qioqio_home = lookup("QIOQIO_HOME")
            .map(PathBuf::from)
            .or_else(|| lookup("HOME").map(|h| PathBuf::from(h).join(".qioqio")))
            .or_else(|| lookup("USERPROFILE").map(|h| PathBuf::from(h).join(".qioqio")));

        let creds_deepseek_key = qioqio_home
            .as_deref()
            .and_then(|home| read_credentials_provider_api_key(&home.join("credentials.toml"), "deepseek"));

        // Priority: explicit search key -> credentials.toml [providers.deepseek] -> DEEPSEEK_API_KEY
        let deepseek_api_key = lookup("QIOQIO_SEARCH_DEEPSEEK_API_KEY")
            .or(creds_deepseek_key)
            .or_else(|| lookup("DEEPSEEK_API_KEY"));

        let deepseek_base_url = lookup("QIOQIO_SEARCH_DEEPSEEK_BASE_URL")
            .or_else(|| {
                profile_deepseek_base_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| DEEPSEEK_DEFAULT_BASE_URL.to_owned());

        let gateway_base_url = lookup("QIOQIO_GATEWAY_BASE_URL")
            .or_else(|| lookup("QIOQIO_GATEWAY_CONTROL_URL"))
            .unwrap_or_else(|| "http://127.0.0.1:18082".to_owned());

        let gateway_token = lookup("QIOQIO_GATEWAY_TOKEN")
            .or_else(|| lookup("QIOQIO_RESEARCH_TOKEN"));

        Self {
            timeout,
            proxy_url,
            deepseek_api_key,
            deepseek_base_url,
            tavily_api_key: lookup("TAVILY_API_KEY"),
            tavily_base_url: lookup("TAVILY_BASE_URL")
                .unwrap_or_else(|| "https://api.tavily.com".to_owned()),
            brave_api_key: lookup("BRAVE_API_KEY"),
            brave_base_url: lookup("BRAVE_BASE_URL")
                .unwrap_or_else(|| "https://api.search.brave.com".to_owned()),
            exa_api_key: lookup("EXA_API_KEY"),
            exa_base_url: lookup("EXA_BASE_URL")
                .unwrap_or_else(|| "https://api.exa.ai".to_owned()),
            searxng_url: lookup("SEARXNG_URL"),
            custom_search_url: lookup("QIOQIO_CUSTOM_SEARCH_URL"),
            custom_search_api_key: lookup("QIOQIO_CUSTOM_SEARCH_API_KEY"),
            gateway_base_url,
            gateway_token,
            arxiv_api_url: lookup("QIOQIO_ARXIV_API_URL")
                .unwrap_or_else(|| "https://export.arxiv.org/api/query".to_owned()),
            openalex_api_url: lookup("QIOQIO_OPENALEX_API_URL")
                .unwrap_or_else(|| "https://api.openalex.org/works".to_owned()),
            crossref_api_url: lookup("QIOQIO_CROSSREF_API_URL")
                .unwrap_or_else(|| "https://api.crossref.org/works".to_owned()),
            wikipedia_api_url: lookup("QIOQIO_WIKIPEDIA_API_URL")
                .unwrap_or_else(|| "https://en.wikipedia.org/w/api.php".to_owned()),
        }
    }

    pub fn build_api_client(&self) -> Result<Client, String> {
        let mut builder = Client::builder()
            .timeout(self.timeout)
            .connect_timeout(self.timeout.min(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS)))
            .user_agent(DEFAULT_USER_AGENT);
        if let Some(proxy_url) = self.proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            let proxy = Proxy::all(proxy_url).map_err(|e| format!("invalid proxy URL: {e}"))?;
            builder = builder.proxy(proxy);
        } else {
            builder = builder.no_proxy();
        }
        builder
            .build()
            .map_err(|e| format!("failed to build HTTP client: {e}"))
    }
}

/// Minimal, zero-dependency reader for `[providers.<name>].api_key` inside
/// `$QIOQIO_HOME/credentials.toml` (avoids adding `toml` to `qioqio-tools`).
pub fn read_credentials_provider_api_key(path: &Path, provider: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_credentials_provider_api_key(&raw, provider)
}

pub fn parse_credentials_provider_api_key(raw: &str, provider: &str) -> Option<String> {
    let target_plain = format!("providers.{}", provider.to_ascii_lowercase());
    let target_quoted = format!("providers.\"{}\"", provider.to_ascii_lowercase());
    let mut in_target = false;

    for raw_line in raw.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            in_target = section == target_plain || section == target_quoted;
            continue;
        }
        if !in_target {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() == "api_key" {
            let val = parse_toml_basic_string(v.trim())?;
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_toml_basic_string(raw: &str) -> Option<String> {
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(inner.to_owned());
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => break,
                }
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    None
}

/// Pluggable search backend contract.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &'static str;

    fn is_configured(&self, rt: &WebResearchRuntimeConfig) -> bool;

    async fn search(
        &self,
        query: &SearchQuery,
        rt: &WebResearchRuntimeConfig,
    ) -> Result<SearchOutcome, String>;
}

/// Canonical auto-chain order for API-based search providers.
pub const API_PROVIDER_ORDER: &[&str] = &[
    "deepseek",
    "tavily",
    "brave",
    "exa",
    "searxng",
    "custom_json",
];

/// Instantiates API search providers in priority order (`primary_provider` moved to front when
/// explicitly named, followed by remaining auto-chain API providers as fallbacks).
pub fn ordered_api_providers(primary_provider: &str) -> Vec<Box<dyn SearchProvider>> {
    let pref = primary_provider.trim().to_ascii_lowercase();
    let mut order: Vec<&'static str> = Vec::with_capacity(API_PROVIDER_ORDER.len());
    if pref != "auto"
        && let Some(&matched) = API_PROVIDER_ORDER.iter().find(|&&id| id == pref)
    {
        order.push(matched);
    }
    for &id in API_PROVIDER_ORDER {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order.into_iter().filter_map(build_provider_by_id).collect()
}

pub fn build_provider_by_id(id: &str) -> Option<Box<dyn SearchProvider>> {
    match id.trim().to_ascii_lowercase().as_str() {
        "deepseek" => Some(Box::new(DeepSeekSearchProvider)),
        "tavily" => Some(Box::new(TavilyProvider)),
        "brave" => Some(Box::new(BraveProvider)),
        "exa" => Some(Box::new(ExaProvider)),
        "searxng" => Some(Box::new(SearxngProvider)),
        "custom_json" => Some(Box::new(CustomJsonSearchProvider)),
        "arxiv" => Some(Box::new(ArxivProvider)),
        "openalex" => Some(Box::new(OpenAlexProvider)),
        "crossref" => Some(Box::new(CrossrefProvider)),
        "wikipedia" => Some(Box::new(WikipediaProvider)),
        "public_academic" => Some(Box::new(PublicAcademicFallbackProvider)),
        _ => None,
    }
}
