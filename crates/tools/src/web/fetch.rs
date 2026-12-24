//! Read-only `web_fetch` tool with hop-by-hop `WebEgressPolicy` enforcement,
//! session snapshot caching & line-window pagination (`start_line`/`end_line`/`max_chars`),
//! DeepSeek Fetch API + local `html5ever` Readability extraction, automatic browser-extension
//! escalation on 401/403/429 or JS-empty skeletons, and `offloaded_path` preservation.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_sandbox::domain_allowed;
use reqwest::StatusCode;
use serde_json::{Value, json};
use url::Url;

use super::WebToolsConfig;
use super::browser_bridge::{BrowserExtensionClient, BrowserTaskRequest};
use super::egress::{
    GuardedHttpOptions, guarded_http_get, parse_and_validate_url_syntax,
    validate_url_static_policy,
};
use super::html_md::{decode_html_bytes, html_to_markdown};
use super::providers::{DeepSeekFetchProvider, WebResearchRuntimeConfig};
use super::snapshot::{
    HeadingAnchor, PersistedSnapshot, find_cached_snapshot_by_url_and_focus, format_heading_outline,
    read_numbered_window, write_source_snapshot_with_focus,
};
use super::wrap_untrusted_source;

const DEFAULT_WINDOW_MAX_CHARS: usize = 12_000;
const JS_SKELETON_MIN_CHARS: usize = 200;

/// Built-in read-only web fetch & snapshot reader tool (`web_fetch`).
pub struct WebFetchTool {
    config: WebToolsConfig,
}

impl WebFetchTool {
    pub fn new(config: WebToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "url": {
                    "type": "string",
                    "description": "HTTP or HTTPS URL to fetch (or re-read from session snapshot cache)."
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based starting line index into the persisted Markdown snapshot (default: 1)."
                },
                "end_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional inclusive 1-based ending line index."
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 256,
                    "maximum": 65536,
                    "description": "Maximum characters to return in this page window (default: 12000)."
                },
                "extract_focus": {
                    "type": "string",
                    "description": "Optional targeted extraction focus for upstream URL readers (e.g., a function name, section heading, table, or code block to extract verbatim from large pages/files). Omit to extract the full document."
                },
                "force_refresh": {
                    "type": "boolean",
                    "description": "When true, bypasses the on-disk session snapshot cache and re-fetches from the network."
                },
                "use_browser": {
                    "type": "boolean",
                    "description": "When true, prioritizes browser-extension DOM extraction for dynamic/JS-heavy pages."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["url"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "web_fetch",
            "Fetches an HTTP/HTTPS document under strict egress policy, extracts clean GFM Markdown (via DeepSeek read_url, local html5ever Readability, or automatic browser-extension escalation), persists a lossless session snapshot, and returns a line-numbered window with heading outline and offloaded_path.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["web".to_owned(), "research".to_owned(), "fetch".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let raw_url = args
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if raw_url.is_empty() {
            return Ok(ToolOutput::err("web_fetch requires a non-empty 'url'"));
        }

        let start_line = args
            .get("start_line")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(1)
            .max(1);
        let end_line = args
            .get("end_line")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_WINDOW_MAX_CHARS)
            .clamp(256, 65_536);
        let extract_focus = args
            .get("extract_focus")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let force_refresh = args
            .get("force_refresh")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let use_browser = args
            .get("use_browser")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Validate syntax + static egress policy without local DNS lookup so server-side URL
        // readers (`deepseek_read_url`) work in gateway-only containers without public local DNS.
        // Local direct HTTP fetches (`guarded_http_get`) still enforce full DNS+IP validation.
        let parsed_url = match parse_and_validate_url_syntax(raw_url) {
            Ok(u) => u,
            Err(err) => return Ok(ToolOutput::err(err.to_string())),
        };
        if let Err(err) = validate_url_static_policy(&parsed_url, &self.config.egress_policy) {
            return Ok(ToolOutput::err(err.to_string()));
        }

        // Fast path: paginate directly from on-disk session cache without re-downloading.
        if !force_refresh
            && let Some(cached) = find_cached_snapshot_by_url_and_focus(
                &ctx.work_dir,
                ctx.session_id.as_str(),
                parsed_url.as_str(),
                extract_focus,
            )
        {
            return Ok(format_snapshot_output(
                &cached,
                start_line,
                end_line,
                max_chars,
                true,
                &[],
            ));
        }

        let rt = WebResearchRuntimeConfig::resolve(
            &ctx.env,
            self.config.deepseek_base_url.as_deref(),
            Duration::from_secs(self.config.fetch_timeout_secs),
            self.config.proxy_url.clone(),
        );

        let host = parsed_url
            .host_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let prefer_browser = use_browser
            || (!self.config.prefer_browser_domains.is_empty()
                && domain_allowed(&host, &self.config.prefer_browser_domains));

        let mut notes: Vec<String> = Vec::new();
        let mut extracted: Option<FetchedDocument> = None;
        let mut should_escalate_browser = false;
        let mut upstream_fetch_attempted = false;
        let mut upstream_fetch_err: Option<String> = None;

        // 1. Optional browser-first path for configured dynamic domains / explicit request
        if prefer_browser && self.config.enable_browser_extension {
            match try_browser_extract(&parsed_url, ctx.session_id.as_str(), &rt).await {
                BrowserExtractOutcome::Document(doc) => extracted = Some(doc),
                BrowserExtractOutcome::HumanActionRequired {
                    challenge_url,
                    tab_id,
                } => {
                    return Ok(human_action_required_output(&challenge_url, tab_id));
                }
                BrowserExtractOutcome::Unavailable(reason) => {
                    notes.push(format!("browser-first skipped: {reason}"));
                }
            }
        }

        // 2. DeepSeek Fetch API when DeepSeek credentials are configured
        if extracted.is_none() && DeepSeekFetchProvider::is_configured(&rt) {
            upstream_fetch_attempted = true;
            match DeepSeekFetchProvider::fetch_with_focus(
                parsed_url.as_str(),
                extract_focus,
                &self.config.egress_policy,
                &rt,
            )
            .await
            {
                Ok(ds) => {
                    if ds.content.chars().count() < JS_SKELETON_MIN_CHARS {
                        notes.push(format!(
                            "deepseek fetch returned thin body ({} chars); trying local/browser fallback",
                            ds.content.chars().count()
                        ));
                        should_escalate_browser = true;
                        extracted = Some(FetchedDocument {
                            final_url: ds.final_url,
                            title: ds.title,
                            markdown: ds.content,
                            headings: None,
                            channel: "api".to_owned(),
                        });
                    } else {
                        extracted = Some(FetchedDocument {
                            final_url: ds.final_url,
                            title: ds.title,
                            markdown: ds.content,
                            headings: None,
                            channel: "api".to_owned(),
                        });
                    }
                }
                Err(err) => {
                    upstream_fetch_err = Some(err.clone());
                    notes.push(format!("deepseek fetch fallback: {err}"));
                }
            }
        }

        // 3. Local guarded reqwest + html5ever Readability fallback (also runs when DeepSeek returned thin content)
        let need_local = extracted
            .as_ref()
            .is_none_or(|d| d.markdown.chars().count() < JS_SKELETON_MIN_CHARS);
        if need_local {
            let http_opts = GuardedHttpOptions {
                timeout: Duration::from_secs(self.config.fetch_timeout_secs),
                max_bytes: self.config.max_fetch_bytes,
                max_redirects: self.config.max_redirects,
                proxy_url: self.config.proxy_url.clone(),
                ..GuardedHttpOptions::default()
            };
            match guarded_http_get(parsed_url.as_str(), &self.config.egress_policy, &http_opts)
                .await
            {
                Ok(resp) => {
                    if matches!(
                        resp.status,
                        StatusCode::UNAUTHORIZED
                            | StatusCode::FORBIDDEN
                            | StatusCode::TOO_MANY_REQUESTS
                    ) {
                        should_escalate_browser = true;
                        notes.push(format!(
                            "local fetch received HTTP {}; eligible for browser escalation",
                            resp.status.as_u16()
                        ));
                    } else if !resp.status.is_success() {
                        notes.push(format!("local fetch returned HTTP {}", resp.status.as_u16()));
                    } else {
                        let local_doc =
                            parse_http_body(&resp.final_url, resp.content_type.as_deref(), &resp.body_bytes);
                        if local_doc.markdown.chars().count() < JS_SKELETON_MIN_CHARS {
                            should_escalate_browser = true;
                            notes.push(format!(
                                "local extraction produced thin body ({} chars); eligible for browser escalation",
                                local_doc.markdown.chars().count()
                            ));
                        }
                        if extracted.as_ref().is_none_or(|prev| {
                            local_doc.markdown.chars().count() > prev.markdown.chars().count()
                        }) {
                            extracted = Some(local_doc);
                        }
                    }
                }
                Err(err) => {
                    let err_s = err.to_string();
                    let err_low = err_s.to_ascii_lowercase();
                    let is_local_egress_noise = upstream_fetch_err.is_some()
                        && (err_low.contains("dns resolution failed")
                            || err_low.contains("failed to lookup address")
                            || err_low.contains("blocked")
                            || err_low.contains("egress")
                            || err_low.contains("connection refused")
                            || err_low.contains("network is unreachable")
                            || err_low.contains("timed out"));
                    if !is_local_egress_noise {
                        notes.push(format!("local fetch error: {err_s}"));
                    }
                }
            }
        }

        // 4. Automatic escalation to browser extension on 401/403/429 or JS-empty skeleton
        if should_escalate_browser && !prefer_browser && self.config.enable_browser_extension {
            match try_browser_extract(&parsed_url, ctx.session_id.as_str(), &rt).await {
                BrowserExtractOutcome::Document(browser_doc) => {
                    if extracted.as_ref().is_none_or(|prev| {
                        browser_doc.markdown.chars().count() > prev.markdown.chars().count()
                    }) {
                        extracted = Some(browser_doc);
                    }
                }
                BrowserExtractOutcome::HumanActionRequired {
                    challenge_url,
                    tab_id,
                } => {
                    if extracted.is_none() {
                        return Ok(human_action_required_output(&challenge_url, tab_id));
                    }
                    notes.push(format!(
                        "browser escalation encountered human_action_required at {challenge_url}"
                    ));
                }
                BrowserExtractOutcome::Unavailable(reason) => {
                    notes.push(format!("browser escalation skipped: {reason}"));
                }
            }
        }

        let Some(doc) = extracted else {
            let joined_notes = notes.join("; ");
            let mut msg = format!("web_fetch failed for '{parsed_url}': {joined_notes}");
            if upstream_fetch_attempted {
                let lower_notes = joined_notes.to_ascii_lowercase();
                if lower_notes.contains("url_not_allowed") {
                    msg.push_str(
                        "\nNote: this error is specific to fetching this URL — this host is outside the upstream URL reader's allowed domains (common for raw/CDN/archive hosts). Online web_search and web_fetch for other public hosts ARE available; use web_search to find complete details or a standard repository web view URL (e.g. searching '<project> github <filename>'), then call web_fetch on that page with extract_focus.",
                    );
                } else if lower_notes.contains("url_not_accessible") {
                    msg.push_str(
                        "\nNote: this error is specific to fetching this URL — the target host rejected or failed upstream retrieval (e.g. HTTP 403/404 or parser error). Online web_search and web_fetch for other public hosts ARE available; do NOT retry this host — use web_search to locate an alternate public mirror or repository web page (e.g. searching '<project> github <filename>'), then call web_fetch on that mirror with extract_focus.",
                    );
                } else {
                    msg.push_str(
                        "\nNote: this error is specific to fetching this URL. Online web_search and web_fetch for other public hosts may still succeed; try web_search to locate an alternate mirror or source repository (e.g. '<project> github <filename>') before assuming web lookup is unavailable.",
                    );
                }
            }
            return Ok(ToolOutput::err(msg));
        };

        let snapshot = write_source_snapshot_with_focus(
            &ctx.work_dir,
            ctx.session_id.as_str(),
            parsed_url.as_str(),
            &doc.final_url,
            &doc.title,
            &doc.channel,
            &doc.markdown,
            doc.headings,
            extract_focus,
        )?;

        Ok(format_snapshot_output(
            &snapshot,
            start_line,
            end_line,
            max_chars,
            false,
            &notes,
        ))
    }
}

struct FetchedDocument {
    final_url: String,
    title: String,
    markdown: String,
    headings: Option<Vec<HeadingAnchor>>,
    channel: String,
}

enum BrowserExtractOutcome {
    Document(FetchedDocument),
    HumanActionRequired {
        challenge_url: String,
        tab_id: Option<i64>,
    },
    Unavailable(String),
}

async fn try_browser_extract(
    url: &Url,
    session_id: &str,
    rt: &WebResearchRuntimeConfig,
) -> BrowserExtractOutcome {
    let client = BrowserExtensionClient::from_runtime(rt);
    let req = BrowserTaskRequest {
        session_id: session_id.to_owned(),
        kind: "page_extract".to_owned(),
        query: None,
        engine: None,
        url: Some(url.as_str().to_owned()),
        web_ai_site: None,
        max_results: None,
        timeout_ms: Some(45_000),
    };
    match client.submit_task(&req).await {
        Ok(resp) if resp.status == "human_action_required" => {
            BrowserExtractOutcome::HumanActionRequired {
                challenge_url: resp
                    .challenge_url
                    .unwrap_or_else(|| url.as_str().to_owned()),
                tab_id: resp.tab_id,
            }
        }
        Ok(resp) if resp.status == "ok" => {
            let md = resp.markdown.unwrap_or_default();
            if md.trim().is_empty() {
                BrowserExtractOutcome::Unavailable("browser returned empty markdown".to_owned())
            } else {
                let final_url = resp.final_url.unwrap_or_else(|| url.as_str().to_owned());
                let title = resp.title.unwrap_or_else(|| final_url.clone());
                BrowserExtractOutcome::Document(FetchedDocument {
                    final_url,
                    title,
                    markdown: md,
                    headings: None,
                    channel: "browser_dom".to_owned(),
                })
            }
        }
        Ok(resp) => BrowserExtractOutcome::Unavailable(
            resp.error
                .unwrap_or_else(|| format!("browser status '{}'", resp.status)),
        ),
        Err(err) => BrowserExtractOutcome::Unavailable(err.to_string()),
    }
}

fn parse_http_body(
    final_url: &Url,
    content_type: Option<&str>,
    body_bytes: &[u8],
) -> FetchedDocument {
    let ct_lower = content_type
        .unwrap_or("text/html")
        .split(';')
        .next()
        .unwrap_or("text/html")
        .trim()
        .to_ascii_lowercase();

    let decoded = decode_html_bytes(body_bytes, content_type);

    if ct_lower == "text/markdown" || ct_lower == "text/plain" {
        let title = decoded
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim_start_matches('#').trim().chars().take(120).collect())
            .unwrap_or_else(|| final_url.as_str().to_owned());
        return FetchedDocument {
            final_url: final_url.as_str().to_owned(),
            title,
            markdown: decoded,
            headings: None,
            channel: "local_fetch".to_owned(),
        };
    }

    if ct_lower == "application/json" || ct_lower.ends_with("+json") {
        let pretty = serde_json::from_str::<Value>(&decoded)
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or(decoded);
        let markdown = format!("```json\n{pretty}\n```");
        return FetchedDocument {
            final_url: final_url.as_str().to_owned(),
            title: final_url.as_str().to_owned(),
            markdown,
            headings: None,
            channel: "local_fetch".to_owned(),
        };
    }

    let extracted = html_to_markdown(&decoded, Some(final_url));
    let title = if extracted.title.is_empty() {
        final_url.as_str().to_owned()
    } else {
        extracted.title
    };
    FetchedDocument {
        final_url: final_url.as_str().to_owned(),
        title,
        markdown: extracted.markdown,
        headings: Some(extracted.headings),
        channel: "local_fetch".to_owned(),
    }
}

fn human_action_required_output(challenge_url: &str, tab_id: Option<i64>) -> ToolOutput {
    let msg = format!(
        "Target URL triggered a browser verification challenge or login wall (human_action_required) at {challenge_url}. Do NOT attempt to bypass it automatically; switch to an alternative source or let the user resolve it in the browser."
    );
    let mut out = ToolOutput::ok(msg)
        .with_metadata("status", json!("human_action_required"))
        .with_metadata("challenge_url", json!(challenge_url));
    if let Some(tid) = tab_id {
        out = out.with_metadata("tab_id", json!(tid));
    }
    out
}

fn format_snapshot_output(
    snap: &PersistedSnapshot,
    start_line: usize,
    end_line: Option<usize>,
    max_chars: usize,
    from_cache: bool,
    notes: &[String],
) -> ToolOutput {
    let (window, shown_start, shown_end, total_lines) =
        read_numbered_window(&snap.markdown, start_line, end_line, max_chars);
    let outline = format_heading_outline(&snap.meta.headings, 24);
    let wrapped = wrap_untrusted_source(&snap.meta.final_url, &snap.meta.channel, window.trim_end());

    let mut header = format!(
        "Source ID: {}\nTitle: {}\nFinal URL: {}\nIndependence Key: {}\nChannel: {}{}\nSnapshot: {} ({} lines, showing L{}–L{})",
        snap.meta.source_id,
        snap.meta.title,
        snap.meta.final_url,
        snap.meta.independence_key,
        snap.meta.channel,
        if from_cache { " (cached)" } else { "" },
        snap.markdown_path.display(),
        total_lines,
        shown_start,
        shown_end,
    );
    if shown_end < total_lines {
        header.push_str(&format!(
            "\nPagination: call web_fetch(url={:?}, start_line={}) to read further without re-downloading.",
            snap.meta.final_url,
            shown_end + 1
        ));
    }
    if !notes.is_empty() {
        header.push_str(&format!("\nNotes: {}", notes.join(" | ")));
    }

    let rendered = format!("{header}\n\nHeadings:\n{outline}\n\n{wrapped}");

    ToolOutput::ok(rendered)
        .with_offloaded_path(snap.markdown_path.clone())
        .with_metadata("source_id", json!(snap.meta.source_id))
        .with_metadata("final_url", json!(snap.meta.final_url))
        .with_metadata("independence_key", json!(snap.meta.independence_key))
        .with_metadata("channel", json!(snap.meta.channel))
        .with_metadata("sha256", json!(snap.meta.sha256))
        .with_metadata("line_count", json!(snap.meta.line_count))
        .with_metadata("from_cache", json!(from_cache))
}
