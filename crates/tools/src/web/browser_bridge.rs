//! Browser extension research bridge talking to local `qioqiod` (`127.0.0.1:18082`)
//! over the locked camelCase `/api/v1/research/*` HTTP contract, plus `BrowserResearchTool`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::WebToolsConfig;
use super::egress::{parse_and_validate_url_syntax, validate_url_and_resolve};
use super::providers::{SearchHit, SearchOutcome, WebResearchRuntimeConfig};
use super::snapshot::{
    SearchLogEntry, append_search_log, format_heading_outline, read_numbered_window,
    write_source_snapshot,
};
use super::wrap_untrusted_source;

const DEFAULT_BROWSER_TASK_TIMEOUT_MS: u64 = 45_000;
const STATUS_PROBE_TIMEOUT_SECS: u64 = 5;

/// Locked camelCase status response from `GET /api/v1/research/extension-status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionStatusResponse {
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub research_enabled: bool,
    #[serde(default)]
    pub active_web_ai_sites: Vec<String>,
}

/// Locked camelCase request payload for `POST /api/v1/research/browser-tasks`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserTaskRequest {
    pub session_id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_ai_site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_results: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Single SERP hit returned by the browser extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSerpHit {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

/// Citation link extracted from a Web-AI answer or rendered page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserCitation {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub snippet: String,
}

/// Locked camelCase response payload from `POST /api/v1/research/browser-tasks`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserTaskResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default)]
    pub hits: Vec<BrowserSerpHit>,
    #[serde(default)]
    pub citations: Vec<BrowserCitation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Typed errors returned by [`BrowserExtensionClient`].
#[derive(Debug, thiserror::Error)]
pub enum BrowserBridgeError {
    #[error("browser extension is offline or unpaired: {0}")]
    ExtensionOffline(String),
    #[error("sensitive domain blocked by browser policy: {0}")]
    SensitiveDomainBlocked(String),
    #[error("forbidden web AI site '{0}' (policy redline)")]
    ForbiddenWebAiSite(String),
    #[error("browser gateway transport error: {0}")]
    Transport(String),
    #[error("browser task failed: {0}")]
    TaskFailed(String),
}

/// Hard compliance redline: Antigravity (`antigravity` / `agy`) is strictly forbidden
/// as a browser reverse-proxy / web-AI target.
pub fn is_forbidden_web_ai_site(site: &str) -> bool {
    let lower = site.trim().to_ascii_lowercase();
    lower == "agy"
        || lower == "antigravity"
        || lower.contains("antigravity")
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
}

/// Local HTTP client for the `qioqiod` browser extension research broker.
/// Always uses `.no_proxy()` so local loopback traffic to `127.0.0.1:18082`
/// is never diverted through an ambient HTTP proxy.
#[derive(Clone, Debug)]
pub struct BrowserExtensionClient {
    base_url: String,
    token: Option<String>,
}

impl BrowserExtensionClient {
    pub fn from_runtime(rt: &WebResearchRuntimeConfig) -> Self {
        Self {
            base_url: rt.gateway_base_url.trim_end_matches('/').to_owned(),
            token: rt.gateway_token.clone(),
        }
    }

    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token,
        }
    }

    fn build_client(timeout: Duration) -> Result<Client, BrowserBridgeError> {
        Client::builder()
            .no_proxy()
            .timeout(timeout)
            .build()
            .map_err(|e| BrowserBridgeError::Transport(e.to_string()))
    }

    /// Queries `GET /api/v1/research/extension-status`.
    pub async fn extension_status(&self) -> Result<ExtensionStatusResponse, BrowserBridgeError> {
        let client = Self::build_client(Duration::from_secs(STATUS_PROBE_TIMEOUT_SECS))?;
        let url = format!("{}/api/v1/research/extension-status", self.base_url);
        let mut req = client.get(&url);
        if let Some(tok) = self.token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BrowserBridgeError::Transport(e.to_string()))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| BrowserBridgeError::Transport(e.to_string()))?;
        if status == StatusCode::SERVICE_UNAVAILABLE {
            return Err(BrowserBridgeError::ExtensionOffline(body));
        }
        if !status.is_success() {
            return Err(BrowserBridgeError::TaskFailed(format!(
                "HTTP {}: {}",
                status.as_u16(),
                body.trim()
            )));
        }
        serde_json::from_str::<ExtensionStatusResponse>(&body)
            .map_err(|e| BrowserBridgeError::TaskFailed(format!("invalid status JSON: {e}")))
    }

    /// Submits `POST /api/v1/research/browser-tasks` and handles `200`, `503`, `403`.
    pub async fn submit_task(
        &self,
        task: &BrowserTaskRequest,
    ) -> Result<BrowserTaskResponse, BrowserBridgeError> {
        if let Some(site) = task.web_ai_site.as_deref()
            && is_forbidden_web_ai_site(site)
        {
            return Err(BrowserBridgeError::ForbiddenWebAiSite(site.to_owned()));
        }

        let wait_ms = task
            .timeout_ms
            .unwrap_or(DEFAULT_BROWSER_TASK_TIMEOUT_MS)
            .saturating_add(5_000);
        let client = Self::build_client(Duration::from_millis(wait_ms))?;
        let url = format!("{}/api/v1/research/browser-tasks", self.base_url);
        let mut req = client.post(&url).json(task);
        if let Some(tok) = self.token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BrowserBridgeError::Transport(e.to_string()))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| BrowserBridgeError::Transport(e.to_string()))?;

        match status {
            StatusCode::SERVICE_UNAVAILABLE => {
                Err(BrowserBridgeError::ExtensionOffline(extract_error_msg(&body)))
            }
            StatusCode::FORBIDDEN => Err(BrowserBridgeError::SensitiveDomainBlocked(
                extract_error_msg(&body),
            )),
            s if s.is_success() => serde_json::from_str::<BrowserTaskResponse>(&body)
                .map_err(|e| BrowserBridgeError::TaskFailed(format!("invalid task JSON: {e}"))),
            other => Err(BrowserBridgeError::TaskFailed(format!(
                "HTTP {}: {}",
                other.as_u16(),
                extract_error_msg(&body)
            ))),
        }
    }

    /// Convenience helper used by `web_search` when falling back to browser SERP search.
    pub async fn serp_search(
        &self,
        session_id: &str,
        query: &str,
        engine: Option<&str>,
        max_results: usize,
        timeout_ms: u64,
    ) -> Result<(SearchOutcome, Option<BrowserTaskResponse>), BrowserBridgeError> {
        let req = BrowserTaskRequest {
            session_id: session_id.to_owned(),
            kind: "serp_search".to_owned(),
            query: Some(query.to_owned()),
            engine: Some(engine.unwrap_or("google").to_owned()),
            url: None,
            web_ai_site: None,
            max_results: Some(max_results.clamp(1, 30)),
            timeout_ms: Some(timeout_ms),
        };
        let resp = self.submit_task(&req).await?;
        if resp.status == "human_action_required" {
            return Ok((
                SearchOutcome {
                    provider: "browser_extension".to_owned(),
                    query_used: query.to_owned(),
                    hits: Vec::new(),
                    answer_summary: None,
                    warnings: vec![format!(
                        "browser search triggered human_action_required at {}",
                        resp.challenge_url.as_deref().unwrap_or("(unknown URL)")
                    )],
                },
                Some(resp),
            ));
        }
        if resp.status != "ok" {
            return Err(BrowserBridgeError::TaskFailed(
                resp.error
                    .unwrap_or_else(|| format!("unexpected status '{}'", resp.status)),
            ));
        }
        let hits = resp
            .hits
            .iter()
            .enumerate()
            .filter(|(_, h)| !h.url.trim().is_empty())
            .map(|(idx, h)| SearchHit {
                rank: idx + 1,
                title: if h.title.trim().is_empty() {
                    h.url.clone()
                } else {
                    h.title.clone()
                },
                url: h.url.clone(),
                snippet: h.snippet.clone(),
                summary: None,
                content: None,
                published_at: h.published_at.clone(),
                provider: "browser_extension".to_owned(),
                score: None,
            })
            .collect();
        Ok((
            SearchOutcome {
                provider: "browser_extension".to_owned(),
                query_used: query.to_owned(),
                hits,
                answer_summary: None,
                warnings: Vec::new(),
            },
            Some(resp),
        ))
    }
}

fn extract_error_msg(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().chars().take(240).collect())
}

/// Built-in read-only tool exposing browser-extension research modes (`serp_search`,
/// `page_extract`, `web_ai_query`) with compliance guards and snapshot offloading.
pub struct BrowserResearchTool {
    config: WebToolsConfig,
}

impl BrowserResearchTool {
    pub fn new(config: WebToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for BrowserResearchTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "mode": {
                    "type": "string",
                    "enum": ["serp_search", "page_extract", "web_ai_query"],
                    "description": "Browser research action: 'serp_search' for search results, 'page_extract' for JS-rendered page DOM extraction, or 'web_ai_query' for web-AI discovery leads."
                },
                "query": {
                    "type": "string",
                    "description": "Search query (required for 'serp_search' and 'web_ai_query')."
                },
                "engine": {
                    "type": "string",
                    "enum": ["google", "bing", "duckduckgo"],
                    "description": "Search engine for 'serp_search' (default: google)."
                },
                "url": {
                    "type": "string",
                    "description": "Target HTTP/HTTPS URL (required for 'page_extract')."
                },
                "web_ai_site": {
                    "type": "string",
                    "description": "Target web AI site identifier for 'web_ai_query' (e.g. 'perplexity', 'deepseek', 'kimi', 'chatgpt', 'gemini')."
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 30,
                    "description": "Maximum SERP hits to extract for 'serp_search' (default: 10)."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": 120000,
                    "description": "Task timeout in milliseconds (default: 45000)."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["mode"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "browser_research",
            "Delegates read-only web research tasks (SERP extraction, JS-rendered page DOM extraction, or web-AI discovery leads) to the paired browser extension via local gateway. Persists extracted pages as session snapshots and never bypasses CAPTCHA/login walls.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["web".to_owned(), "research".to_owned(), "browser".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if !self.config.enable_browser_extension {
            return Ok(ToolOutput::err(
                "browser_research is disabled by profile configuration (web_research.enable_browser_extension = false).",
            ));
        }

        let mode = args
            .get("mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !matches!(mode, "serp_search" | "page_extract" | "web_ai_query") {
            return Ok(ToolOutput::err(format!(
                "invalid mode '{mode}': expected 'serp_search', 'page_extract', or 'web_ai_query'"
            )));
        }

        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let engine = args
            .get("engine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let web_ai_site = args
            .get("web_ai_site")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .map(|n| n.clamp(1, 30));
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_BROWSER_TASK_TIMEOUT_MS)
            .clamp(1_000, 120_000);

        match mode {
            "serp_search" => {
                if query.is_none() {
                    return Ok(ToolOutput::err("'query' is required for mode 'serp_search'"));
                }
            }
            "page_extract" => {
                let Some(ref raw_url) = url else {
                    return Ok(ToolOutput::err("'url' is required for mode 'page_extract'"));
                };
                let parsed = match parse_and_validate_url_syntax(raw_url) {
                    Ok(u) => u,
                    Err(err) => return Ok(ToolOutput::err(err.to_string())),
                };
                if let Err(err) = validate_url_and_resolve(&parsed, &self.config.egress_policy).await
                {
                    return Ok(ToolOutput::err(err.to_string()));
                }
            }
            "web_ai_query" => {
                if !self.config.enable_web_ai_assist {
                    return Ok(ToolOutput::err(
                        "web_ai_query is disabled by profile configuration (web_research.enable_web_ai_assist = false).",
                    ));
                }
                if query.is_none() {
                    return Ok(ToolOutput::err("'query' is required for mode 'web_ai_query'"));
                }
                let Some(ref site) = web_ai_site else {
                    return Ok(ToolOutput::err(
                        "'web_ai_site' is required for mode 'web_ai_query'",
                    ));
                };
                if is_forbidden_web_ai_site(site) {
                    return Ok(ToolOutput::err(format!(
                        "policy redline: web_ai_site '{site}' is forbidden (QioQio does not support reverse-proxying Antigravity)."
                    )));
                }
            }
            _ => unreachable!(),
        }

        let rt = WebResearchRuntimeConfig::resolve(
            &ctx.env,
            self.config.deepseek_base_url.as_deref(),
            Duration::from_secs(self.config.fetch_timeout_secs),
            self.config.proxy_url.clone(),
        );
        let client = BrowserExtensionClient::from_runtime(&rt);
        let req = BrowserTaskRequest {
            session_id: ctx.session_id.as_str().to_owned(),
            kind: mode.to_owned(),
            query: query.clone(),
            engine: engine.or_else(|| (mode == "serp_search").then(|| "google".to_owned())),
            url: url.clone(),
            web_ai_site: web_ai_site.clone(),
            max_results: max_results.or_else(|| (mode == "serp_search").then_some(10)),
            timeout_ms: Some(timeout_ms),
        };

        let resp = match client.submit_task(&req).await {
            Ok(r) => r,
            Err(err) => {
                let code = match &err {
                    BrowserBridgeError::ExtensionOffline(_) => "extension_offline",
                    BrowserBridgeError::SensitiveDomainBlocked(_) => "sensitive_domain_blocked",
                    BrowserBridgeError::ForbiddenWebAiSite(_) => "forbidden_web_ai_site",
                    BrowserBridgeError::Transport(_) => "transport_error",
                    BrowserBridgeError::TaskFailed(_) => "task_failed",
                };
                return Ok(ToolOutput::err(err.to_string())
                    .with_metadata("error_code", json!(code)));
            }
        };

        if resp.status == "human_action_required" {
            let challenge_url = resp
                .challenge_url
                .as_deref()
                .or(url.as_deref())
                .unwrap_or("(unknown)");
            let msg = format!(
                "Browser task paused (human_action_required): target triggered a verification challenge or login wall at {challenge_url}. Do NOT attempt to solve or bypass it automatically; switch to an alternative source or notify the user to handle it in their browser tab."
            );
            let mut out = ToolOutput::ok(msg)
                .with_metadata("status", json!("human_action_required"))
                .with_metadata("challenge_url", json!(challenge_url));
            if let Some(tid) = resp.tab_id {
                out = out.with_metadata("tab_id", json!(tid));
            }
            return Ok(out);
        }

        if resp.status != "ok" {
            return Ok(ToolOutput::err(format!(
                "browser_research failed (status={}): {}",
                resp.status,
                resp.error.unwrap_or_else(|| "unknown error".to_owned())
            )));
        }

        match mode {
            "serp_search" => {
                let q_str = query.as_deref().unwrap_or_default();
                let urls: Vec<String> = resp.hits.iter().map(|h| h.url.clone()).collect();
                let _ = append_search_log(
                    &ctx.work_dir,
                    ctx.session_id.as_str(),
                    &SearchLogEntry {
                        timestamp_utc: chrono::Utc::now().to_rfc3339(),
                        provider: "browser_extension".to_owned(),
                        query: q_str.to_owned(),
                        ori_question: None,
                        hit_count: resp.hits.len(),
                        urls,
                    },
                );
                let mut body = String::new();
                for (i, h) in resp.hits.iter().enumerate() {
                    body.push_str(&format!(
                        "[{}] {}\nURL: {}\nSnippet: {}\n\n",
                        i + 1,
                        h.title,
                        h.url,
                        h.snippet
                    ));
                }
                let wrapped = wrap_untrusted_source(
                    "browser_serp",
                    "browser_extension",
                    body.trim(),
                );
                Ok(ToolOutput::ok(format!(
                    "Browser SERP search returned {} hits for {:?}:\n\n{wrapped}",
                    resp.hits.len(),
                    q_str
                ))
                .with_metadata("status", json!("ok"))
                .with_metadata("hit_count", json!(resp.hits.len())))
            }
            "page_extract" | "web_ai_query" => {
                let channel = if mode == "web_ai_query" {
                    "web_ai_lead"
                } else {
                    "browser_dom"
                };
                let requested = url.clone().unwrap_or_else(|| {
                    format!(
                        "https://web-ai.local/{}",
                        web_ai_site.as_deref().unwrap_or("assistant")
                    )
                });
                let final_url = resp.final_url.clone().unwrap_or_else(|| requested.clone());
                let title = resp
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| final_url.clone());
                let mut md = resp.markdown.clone().unwrap_or_default();
                if !resp.citations.is_empty() {
                    md.push_str("\n\n## Extracted Citations\n");
                    for (idx, c) in resp.citations.iter().enumerate() {
                        let label = if c.title.trim().is_empty() {
                            c.url.as_str()
                        } else {
                            c.title.as_str()
                        };
                        md.push_str(&format!("{}. [{}]({})", idx + 1, label, c.url));
                        if !c.snippet.trim().is_empty() {
                            md.push_str(&format!(" — {}", c.snippet.trim()));
                        }
                        md.push('\n');
                    }
                }
                if md.trim().is_empty() {
                    return Ok(ToolOutput::err(
                        "browser_research returned empty markdown content",
                    ));
                }

                let snap = write_source_snapshot(
                    &ctx.work_dir,
                    ctx.session_id.as_str(),
                    &requested,
                    &final_url,
                    &title,
                    channel,
                    &md,
                    None,
                )?;
                let (window, shown_start, shown_end, total_lines) =
                    read_numbered_window(&snap.markdown, 1, None, 12_000);
                let outline = format_heading_outline(&snap.meta.headings, 20);
                let lead_note = if mode == "web_ai_query" {
                    "\nNote: Web-AI responses are secondary discovery leads (channel=web_ai_lead). Fetch primary cited URLs via web_fetch before treating claims as verified."
                } else {
                    ""
                };
                let wrapped = wrap_untrusted_source(&final_url, channel, window.trim_end());
                let rendered = format!(
                    "Source ID: {}\nTitle: {}\nFinal URL: {}\nIndependence Key: {}\nChannel: {}\nSnapshot: {} ({} lines, showing L{}–L{}){}\n\nHeadings:\n{}\n\n{}",
                    snap.meta.source_id,
                    snap.meta.title,
                    snap.meta.final_url,
                    snap.meta.independence_key,
                    snap.meta.channel,
                    snap.markdown_path.display(),
                    total_lines,
                    shown_start,
                    shown_end,
                    lead_note,
                    outline,
                    wrapped,
                );
                Ok(ToolOutput::ok(rendered)
                    .with_offloaded_path(snap.markdown_path.clone())
                    .with_metadata("status", json!("ok"))
                    .with_metadata("source_id", json!(snap.meta.source_id))
                    .with_metadata("final_url", json!(snap.meta.final_url))
                    .with_metadata("independence_key", json!(snap.meta.independence_key))
                    .with_metadata("channel", json!(channel))
                    .with_metadata("citation_count", json!(resp.citations.len())))
            }
            _ => unreachable!(),
        }
    }
}
