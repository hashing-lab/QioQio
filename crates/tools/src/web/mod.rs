//! Domain-agnostic web research toolset: egress-guarded HTTP fetch, HTML5-to-Markdown
//! extraction, pluggable API/keyless search providers, browser-extension bridge, session
//! snapshot storage, and M5 document parser seam.

pub mod browser_bridge;
pub mod doc_seam;
pub mod egress;
pub mod fetch;
pub mod html_md;
pub mod providers;
pub mod search;
pub mod snapshot;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use qioqio_core::ToolRegistry;

pub use browser_bridge::{
    BrowserBridgeError, BrowserCitation, BrowserExtensionClient, BrowserResearchTool,
    BrowserSerpHit, BrowserTaskRequest, BrowserTaskResponse, ExtensionStatusResponse,
    is_forbidden_web_ai_site,
};
pub use doc_seam::{
    DocumentPageAnchor, DocumentParseProvider, DocumentParseRequest, DocumentSource,
    ParsedDocumentMarkdown,
};
pub use egress::{
    DEFAULT_FETCH_TIMEOUT_SECS, DEFAULT_MAX_FETCH_BYTES, DEFAULT_MAX_REDIRECTS,
    DEFAULT_USER_AGENT, EgressHttpError, GuardedHttpOptions, GuardedHttpResponse, MAX_URL_CHARS,
    WebEgressPolicy, guarded_http_get, is_egress_key_approved, is_egress_url_approved,
    is_private_or_reserved_ip, parse_and_validate_url_syntax,
    strip_sensitive_cross_origin_headers, validate_url_and_resolve, validate_url_static_policy,
    with_approved_egress_url,
};
pub use fetch::WebFetchTool;
pub use html_md::{ExtractedMarkdown, decode_html_bytes, html_to_markdown};
pub use providers::{
    API_PROVIDER_ORDER, ArxivProvider, BIGMODEL_DEFAULT_BASE_URL, BIGMODEL_DEFAULT_SEARCH_ENGINE,
    BIGMODEL_DEFAULT_WEB_MODEL, BigModelSearchProvider, BigModelWebProtocol, BraveProvider,
    CrossrefProvider, CustomJsonSearchProvider, DEEPSEEK_DEFAULT_BASE_URL,
    DEEPSEEK_DEFAULT_WEB_MODEL, DEEPSEEK_MAX_QUERY_CHARS, DeepSeekFetchOutcome,
    DeepSeekFetchProvider, DeepSeekSearchProvider, DeepSeekWebProtocol, ExaProvider,
    OpenAlexProvider, PublicAcademicFallbackProvider, SearchHit, SearchOutcome, SearchProvider,
    SearchQuery, SearxngProvider, TavilyProvider, WebResearchRuntimeConfig, WikipediaProvider,
    build_provider_by_id, derive_bigmodel_endpoint, derive_deepseek_endpoint,
    ordered_api_providers, ordered_api_providers_for_runtime, parse_credentials_provider_api_key,
    read_credentials_provider_api_key, resolve_bigmodel_protocol_candidates,
    resolve_deepseek_protocol_candidates, truncate_deepseek_query,
};
pub use search::WebSearchTool;
pub use snapshot::{
    HeadingAnchor, PersistedSnapshot, SearchLogEntry, SourceSnapshotMeta, append_search_log,
    collect_markdown_headings, extract_independence_key, find_cached_snapshot_by_url,
    format_heading_outline, read_numbered_window, sanitize_session_id, session_research_dir,
    session_sources_dir, sha256_hex, slugify_url, write_source_snapshot,
};

/// Runtime configuration passed when mounting `web_search`, `web_fetch`, and `browser_research`.
#[derive(Clone, Debug)]
pub struct WebToolsConfig {
    pub primary_provider: String,
    pub deepseek_base_url: Option<String>,
    pub enable_browser_extension: bool,
    pub enable_web_ai_assist: bool,
    /// When `true`, `primary_provider = "auto"` may fall back to keyless public academic APIs
    /// (arXiv / OpenAlex / Wikipedia / Crossref) if no general search provider is configured.
    /// Explicit `provider = "arxiv" | "wikipedia" | "public_academic" | ...` always works.
    pub allow_academic_fallback: bool,
    pub max_fetch_bytes: usize,
    pub fetch_timeout_secs: u64,
    pub max_redirects: usize,
    pub prefer_browser_domains: Vec<String>,
    pub egress_policy: WebEgressPolicy,
    pub proxy_url: Option<String>,
}

impl Default for WebToolsConfig {
    fn default() -> Self {
        Self {
            primary_provider: "auto".to_owned(),
            deepseek_base_url: None,
            enable_browser_extension: true,
            enable_web_ai_assist: true,
            allow_academic_fallback: false,
            max_fetch_bytes: DEFAULT_MAX_FETCH_BYTES,
            fetch_timeout_secs: DEFAULT_FETCH_TIMEOUT_SECS,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            prefer_browser_domains: Vec::new(),
            egress_policy: WebEgressPolicy::default(),
            proxy_url: None,
        }
    }
}

/// Wraps external untrusted web text in an explicit delimiter envelope to help prevent
/// indirect prompt injection from external web pages or search snippets.
pub fn wrap_untrusted_source(source: &str, channel: &str, content: &str) -> String {
    let safe_source = source.replace('"', "'");
    let safe_channel = channel.replace('"', "'");
    let sanitized_body = content.replace("</untrusted_source>", "&lt;/untrusted_source&gt;");
    format!(
        "<untrusted_source url=\"{safe_source}\" channel=\"{safe_channel}\">\n{sanitized_body}\n</untrusted_source>"
    )
}

/// Registers the three read-only web research tools (`web_search`, `web_fetch`, `browser_research`).
/// Callers MUST invoke this ONLY when `profile.plugins.config.web_research.enabled == true`.
pub fn register_web_research_tools(
    registry: &mut ToolRegistry,
    config: WebToolsConfig,
) -> qioqio_core::CoreResult<()> {
    registry.register_builtin(Arc::new(WebSearchTool::new(config.clone())))?;
    registry.register_builtin(Arc::new(WebFetchTool::new(config.clone())))?;
    registry.register_builtin(Arc::new(BrowserResearchTool::new(config)))?;
    Ok(())
}
