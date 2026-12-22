//! Pluggable search provider traits, credential/env resolution, and auto-chain ordering.

pub mod bigmodel;
pub mod commercial;
pub mod deepseek;
pub mod public_academic;

#[cfg(test)]
mod tests_llm_web_tools;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, Proxy};
use serde::{Deserialize, Serialize};

use super::egress::{DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_FETCH_TIMEOUT_SECS, DEFAULT_USER_AGENT};

pub use bigmodel::{
    BIGMODEL_DEFAULT_BASE_URL, BIGMODEL_DEFAULT_SEARCH_ENGINE, BIGMODEL_DEFAULT_WEB_MODEL,
    BigModelSearchProvider, BigModelWebProtocol, derive_bigmodel_endpoint,
    resolve_bigmodel_protocol_candidates,
};
pub use commercial::{
    BraveProvider, CustomJsonSearchProvider, ExaProvider, SearxngProvider, TavilyProvider,
};
pub use deepseek::{
    DEEPSEEK_DEFAULT_BASE_URL, DEEPSEEK_DEFAULT_WEB_MODEL, DEEPSEEK_MAX_QUERY_CHARS,
    DeepSeekFetchOutcome, DeepSeekFetchProvider, DeepSeekSearchProvider, DeepSeekWebProtocol,
    derive_deepseek_endpoint, resolve_deepseek_protocol_candidates, truncate_deepseek_query,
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
    pub deepseek_protocol: DeepSeekWebProtocol,
    pub deepseek_protocol_hint: Option<DeepSeekWebProtocol>,
    pub deepseek_model: String,
    pub bigmodel_api_key: Option<String>,
    pub bigmodel_base_url: String,
    pub bigmodel_protocol: BigModelWebProtocol,
    pub bigmodel_model: String,
    pub bigmodel_search_engine: String,
    pub active_llm_provider_hint: Option<String>,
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
            deepseek_protocol: DeepSeekWebProtocol::Auto,
            deepseek_protocol_hint: None,
            deepseek_model: DEEPSEEK_DEFAULT_WEB_MODEL.to_owned(),
            bigmodel_api_key: None,
            bigmodel_base_url: BIGMODEL_DEFAULT_BASE_URL.to_owned(),
            bigmodel_protocol: BigModelWebProtocol::Auto,
            bigmodel_model: BIGMODEL_DEFAULT_WEB_MODEL.to_owned(),
            bigmodel_search_engine: BIGMODEL_DEFAULT_SEARCH_ENGINE.to_owned(),
            active_llm_provider_hint: None,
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

        let creds_deepseek_key = qioqio_home.as_deref().and_then(|home| {
            read_credentials_provider_api_key(&home.join("credentials.toml"), "deepseek")
        });
        let creds_bigmodel_key = qioqio_home.as_deref().and_then(|home| {
            let path = home.join("credentials.toml");
            read_credentials_provider_api_key(&path, "zhipu")
                .or_else(|| read_credentials_provider_api_key(&path, "bigmodel"))
                .or_else(|| read_credentials_provider_api_key(&path, "bigmodel-glm"))
        });

        // Inspect active LLM environment so gateway runs (QIOQIO_LLM_* / ANTHROPIC_BASE_URL)
        // seamlessly reuse their own provider key, base URL, model, and protocol hint without
        // ever leaking credentials across unrelated providers.
        let qioqio_llm_url = lookup("QIOQIO_LLM_URL");
        let (active_llm_url, active_llm_key, active_llm_model, active_llm_proto) =
            if let Some(url) = qioqio_llm_url {
                let key = lookup("QIOQIO_LLM_KEY")
                    .or_else(|| lookup("QIOQIO_LLM_API_KEY"))
                    .and_then(|raw| first_non_empty_key(&raw));
                let model = lookup("QIOQIO_LLM_MODEL");
                let proto = lookup("QIOQIO_LLM_PROTOCOL");
                (Some(url), key, model, proto)
            } else if let Some(url) = lookup("ANTHROPIC_BASE_URL") {
                let key = lookup("ANTHROPIC_AUTH_TOKEN")
                    .or_else(|| lookup("ANTHROPIC_API_KEY"))
                    .and_then(|raw| first_non_empty_key(&raw));
                let model = lookup("ANTHROPIC_MODEL").or_else(|| lookup("QIOQIO_LLM_MODEL"));
                (Some(url), key, model, Some("anthropic".to_owned()))
            } else {
                (None, None, lookup("QIOQIO_LLM_MODEL"), lookup("QIOQIO_LLM_PROTOCOL"))
            };

        let active_family =
            detect_llm_provider_family(active_llm_url.as_deref(), active_llm_model.as_deref());
        let active_is_deepseek = active_family == Some("deepseek");
        let active_is_bigmodel = active_family == Some("bigmodel");

        let explicit_ds_key = lookup("QIOQIO_SEARCH_DEEPSEEK_API_KEY");
        let explicit_ds_url = lookup("QIOQIO_SEARCH_DEEPSEEK_BASE_URL").or_else(|| {
            profile_deepseek_base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let inherit_active_ds =
            active_is_deepseek && explicit_ds_key.is_none() && explicit_ds_url.is_none() && active_llm_url.is_some();

        // Priority: explicit search key -> matching active LLM gateway key -> credentials.toml -> DEEPSEEK_API_KEY
        let deepseek_api_key = explicit_ds_key
            .clone()
            .or_else(|| inherit_active_ds.then(|| active_llm_key.clone()).flatten())
            .or(creds_deepseek_key)
            .or_else(|| lookup("DEEPSEEK_API_KEY"))
            .or_else(|| active_is_deepseek.then(|| active_llm_key.clone()).flatten());

        let deepseek_base_url = explicit_ds_url
            .clone()
            .or_else(|| active_is_deepseek.then(|| active_llm_url.clone()).flatten())
            .or_else(|| lookup("DEEPSEEK_BASE_URL"))
            .unwrap_or_else(|| DEEPSEEK_DEFAULT_BASE_URL.to_owned());

        let deepseek_protocol = lookup("QIOQIO_SEARCH_DEEPSEEK_PROTOCOL")
            .map(|v| DeepSeekWebProtocol::parse(&v))
            .unwrap_or(DeepSeekWebProtocol::Auto);

        let deepseek_protocol_hint = if explicit_ds_url.is_none() && active_is_deepseek {
            active_llm_proto
                .as_deref()
                .map(DeepSeekWebProtocol::parse)
                .filter(|&p| p != DeepSeekWebProtocol::Auto)
        } else {
            None
        };

        let deepseek_model = lookup("QIOQIO_SEARCH_DEEPSEEK_MODEL")
            .or_else(|| {
                active_is_deepseek
                    .then(|| active_llm_model.clone())
                    .flatten()
                    .filter(|m| m.to_ascii_lowercase().starts_with("deepseek"))
            })
            .or_else(|| {
                lookup("DEEPSEEK_MODEL")
                    .filter(|m| m.to_ascii_lowercase().starts_with("deepseek"))
            })
            .unwrap_or_else(|| DEEPSEEK_DEFAULT_WEB_MODEL.to_owned());

        let explicit_bm_key = lookup("QIOQIO_SEARCH_BIGMODEL_API_KEY")
            .or_else(|| lookup("QIOQIO_SEARCH_ZHIPU_API_KEY"));
        let explicit_bm_url = lookup("QIOQIO_SEARCH_BIGMODEL_BASE_URL")
            .or_else(|| lookup("QIOQIO_SEARCH_ZHIPU_BASE_URL"));
        let inherit_active_bm =
            active_is_bigmodel && explicit_bm_key.is_none() && explicit_bm_url.is_none() && active_llm_url.is_some();

        let bigmodel_api_key = explicit_bm_key
            .clone()
            .or_else(|| inherit_active_bm.then(|| active_llm_key.clone()).flatten())
            .or(creds_bigmodel_key)
            .or_else(|| lookup("BIGMODEL_API_KEY"))
            .or_else(|| lookup("ZHIPU_API_KEY"))
            .or_else(|| lookup("ZHIPUAI_API_KEY"))
            .or_else(|| active_is_bigmodel.then(|| active_llm_key.clone()).flatten());

        let bigmodel_base_url = explicit_bm_url
            .or_else(|| active_is_bigmodel.then(|| active_llm_url.clone()).flatten())
            .or_else(|| lookup("BIGMODEL_BASE_URL"))
            .or_else(|| lookup("ZHIPU_BASE_URL"))
            .unwrap_or_else(|| BIGMODEL_DEFAULT_BASE_URL.to_owned());

        let bigmodel_protocol = lookup("QIOQIO_SEARCH_BIGMODEL_PROTOCOL")
            .or_else(|| lookup("QIOQIO_SEARCH_ZHIPU_PROTOCOL"))
            .map(|v| BigModelWebProtocol::parse(&v))
            .unwrap_or(BigModelWebProtocol::Auto);

        let bigmodel_model = lookup("QIOQIO_SEARCH_BIGMODEL_MODEL")
            .or_else(|| lookup("QIOQIO_SEARCH_ZHIPU_MODEL"))
            .or_else(|| {
                active_is_bigmodel
                    .then(|| active_llm_model.clone())
                    .flatten()
                    .filter(|m| m.to_ascii_lowercase().starts_with("glm"))
            })
            .unwrap_or_else(|| BIGMODEL_DEFAULT_WEB_MODEL.to_owned());

        let bigmodel_search_engine = lookup("QIOQIO_SEARCH_BIGMODEL_ENGINE")
            .unwrap_or_else(|| BIGMODEL_DEFAULT_SEARCH_ENGINE.to_owned());

        let active_llm_provider_hint =
            if explicit_ds_key.is_none() && explicit_bm_key.is_none() {
                active_family.map(str::to_owned)
            } else {
                None
            };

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
            deepseek_protocol,
            deepseek_protocol_hint,
            deepseek_model,
            bigmodel_api_key,
            bigmodel_base_url,
            bigmodel_protocol,
            bigmodel_model,
            bigmodel_search_engine,
            active_llm_provider_hint,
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
    "bigmodel",
    "tavily",
    "brave",
    "exa",
    "searxng",
    "custom_json",
];

fn normalize_provider_alias(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "zhipu" | "glm" | "bigmodel-glm" => "bigmodel".to_owned(),
        other => other.to_owned(),
    }
}

/// Instantiates API search providers in priority order (`primary_provider` moved to front when
/// explicitly named, followed by remaining auto-chain API providers as fallbacks).
pub fn ordered_api_providers(primary_provider: &str) -> Vec<Box<dyn SearchProvider>> {
    let pref = normalize_provider_alias(primary_provider);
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

/// Runtime-aware variant of [`ordered_api_providers`]: in `"auto"` mode, prioritizes the active
/// LLM provider family (e.g. `bigmodel` when running on a BigModel gateway) so searches hit the
/// reachable active channel first without waiting on an unreachable sibling provider.
pub fn ordered_api_providers_for_runtime(
    primary_provider: &str,
    rt: &WebResearchRuntimeConfig,
) -> Vec<Box<dyn SearchProvider>> {
    let pref = normalize_provider_alias(primary_provider);
    if pref == "auto"
        && let Some(hint) = rt.active_llm_provider_hint.as_deref()
    {
        return ordered_api_providers(hint);
    }
    ordered_api_providers(&pref)
}

pub fn build_provider_by_id(id: &str) -> Option<Box<dyn SearchProvider>> {
    match normalize_provider_alias(id).as_str() {
        "deepseek" => Some(Box::new(DeepSeekSearchProvider)),
        "bigmodel" => Some(Box::new(BigModelSearchProvider)),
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

fn first_non_empty_key(raw: &str) -> Option<String> {
    raw.split(',')
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

fn detect_llm_provider_family(url: Option<&str>, model: Option<&str>) -> Option<&'static str> {
    if let Some(u) = url {
        let lower = u.to_ascii_lowercase();
        if lower.contains("deepseek") {
            return Some("deepseek");
        }
        if lower.contains("bigmodel") || lower.contains("zhipu") {
            return Some("bigmodel");
        }
    }
    if let Some(m) = model {
        let lower = m.to_ascii_lowercase();
        if lower.starts_with("deepseek") {
            return Some("deepseek");
        }
        if lower.starts_with("glm") {
            return Some("bigmodel");
        }
    }
    None
}
