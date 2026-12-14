//! Passive HTTP/HTML dehydration, route discovery, and anti-labyrinth decoy filtering
//! for `M13` (`enable_http_dom_strip`).
//!
//! Responsibilities:
//! - Strip repetitive `<head>` metadata, inline `<svg>`, `<style>`, and large bundled
//!   `<script>` blocks while keeping status code, key security/navigation headers,
//!   `<form>` actions, extracted API routes, and core business text.
//! - Automatically extract routes/URLs and upsert them into `M04::FrontierMatrix`.
//! - Anti-Labyrinth: paths that appear ONLY inside HTML comments, `<head>` non-rendering
//!   links (`alternate`/`next`/`prev`/`prefetch`/`canonical`), or hidden DOM nodes
//!   (`display:none`, `visibility:hidden`, `hidden`) with ZERO references in visible body
//!   or scripts are annotated `[LOW_TRUST_DECOY_CANDIDATE]` and pushed to `DECOY_FLOOR (0.05)`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use qioqio_core::{AgentId, BlackboardStore, CoreResult, fnv1a_hex};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::m14_frontier_ledger::dimensions::WaitCondition;
use crate::m14_frontier_ledger::matrix::{
    DECOY_FLOOR, DEFAULT_PRIORITY, FrontierMatrix, FrontierTrust, derive_path_prefix,
};
use crate::m14_frontier_ledger::policy::PriorityTier;

pub const LOW_TRUST_DECOY_TAG: &str = "[LOW_TRUST_DECOY_CANDIDATE]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceSourceKind {
    HeaderLocation,
    FormAction,
    AnchorHref,
    ScriptApiRoute,
    HtmlComment,
    HeadAlternateLink,
    HiddenDomNode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredSurface {
    pub surface_key: String,
    pub raw_path: String,
    pub dimensions: Vec<String>,
    pub is_decoy_candidate: bool,
    pub source_kind: SurfaceSourceKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpHtmlDehydration {
    pub dehydrated_text: String,
    pub status_code: Option<u16>,
    pub key_headers: Vec<(String, String)>,
    pub discovered_surfaces: Vec<DiscoveredSurface>,
    pub skeleton_hash: String,
    pub request_path_prefix: Option<String>,
    pub request_origin: Option<String>,
}

const KEY_HEADER_NAMES: &[&str] = &[
    "content-type",
    "location",
    "set-cookie",
    "www-authenticate",
    "server",
    "x-powered-by",
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "content-security-policy",
    "x-frame-options",
    "x-ratelimit-remaining",
];

fn re_status_line() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^HTTP/\d(?:\.\d)?\s+(\d{3})\b").expect("status re"))
}

fn re_svg() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<svg\b[^>]*>.*?</svg>").expect("svg re"))
}

fn re_style() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("style re"))
}

fn re_script() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<script\b([^>]*)>(.*?)</script>").expect("script re"))
}

fn re_comment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--(.*?)-->").expect("comment re"))
}

fn re_head() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<head\b[^>]*>(.*?)</head>").expect("head re"))
}

fn re_title() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").expect("title re"))
}

fn re_link_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<link\b([^>]*)>").expect("link re"))
}

fn re_hidden_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<([a-z0-9]+)\b[^>]*(?:style\s*=\s*["'][^"']*(?:display\s*:\s*none|visibility\s*:\s*hidden)[^"']*["']|\bhidden(?:\s*=\s*["']?[^"'\s>]+["']?)?)[^>]*>(.*?)</[a-z0-9]+>"#,
        )
        .expect("hidden block re")
    })
}

fn re_form_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<form\b([^>]*)>(.*?)</form>").expect("form re"))
}

fn re_anchor_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>").expect("anchor re"))
}

fn re_input_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)<(?:input|select|textarea)\b[^>]*\bname\s*=\s*["']([^"']+)["']"#)
            .expect("input re")
    })
}

fn re_attr_href() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\bhref\s*=\s*["']([^"']+)["']"#).expect("href re"))
}

fn re_attr_action() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\baction\s*=\s*["']([^"']+)["']"#).expect("action re"))
}

fn re_attr_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\bmethod\s*=\s*["']([^"']+)["']"#).expect("method re"))
}

fn re_attr_rel() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\brel\s*=\s*["']([^"']+)["']"#).expect("rel re"))
}

fn re_attr_src() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\bsrc\s*=\s*["']([^"']+)["']"#).expect("src re"))
}

fn re_script_api() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"["'](/(?:api|v[0-9]+|graphql|admin|auth|internal|rpc|upload|export|users?)[A-Za-z0-9_./:?=&%-]*)["']"#)
            .expect("script api re")
    })
}

fn re_fetch_call() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:fetch|axios\.(?:get|post|put|delete|patch))\s*\(\s*["'](/[A-Za-z0-9_./:?=&%-]+)["']"#)
            .expect("fetch re")
    })
}

fn re_path_in_text() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:https?://[^\s<>'"]+|/[a-z0-9][a-z0-9_./?&=%-]*)"#).expect("path re")
    })
}

fn re_html_tags() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<(/?[a-z][a-z0-9]*)\b[^>]*>").expect("tag re"))
}

fn re_command_url() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"https?://[^\s'"]+"#).expect("cmd url re"))
}

fn looks_like_html_body(body: &str) -> bool {
    let trimmed = body.trim_start();
    if trimmed.is_empty() || !trimmed.starts_with('<') {
        return false;
    }
    let lower = trimmed.chars().take(1024).collect::<String>().to_ascii_lowercase();
    if lower.starts_with("<?xml") || lower.starts_with("<?php") {
        return false;
    }
    lower.contains("<!doctype html")
        || lower.contains("<html")
        || (lower.contains("<head") && lower.contains("<body"))
        || lower.contains("<form ")
        || lower.contains("<svg")
}

/// Returns `true` when `raw` looks like an HTTP HTML response (or header-only redirect)
/// or standalone HTML document, while explicitly leaving XML/JSON/plain-text API responses
/// and mixed multi-command shell stdout untouched.
pub fn looks_like_http_or_html(raw: &str) -> bool {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return false;
    }
    if re_status_line().is_match(trimmed) {
        let split_pos = trimmed
            .find("\r\n\r\n")
            .map(|i| (i, 4))
            .or_else(|| trimmed.find("\n\n").map(|i| (i, 2)));
        let (header_block, body) = match split_pos {
            Some((idx, sep)) => (&trimmed[..idx], &trimmed[idx + sep..]),
            None => (trimmed, ""),
        };
        let mut content_type: Option<String> = None;
        let mut has_location = false;
        for line in header_block.lines().skip(1) {
            if let Some((name, val)) = line.split_once(':') {
                let n = name.trim().to_ascii_lowercase();
                if n == "content-type" {
                    content_type = Some(val.trim().to_ascii_lowercase());
                } else if n == "location" {
                    has_location = true;
                }
            }
        }
        if let Some(ct) = content_type {
            if ct.contains("html") || ct.contains("xhtml") {
                return true;
            }
            // Non-HTML MIME types (application/xml, application/json, text/plain, ...) must
            // NEVER be HTML-stripped, except header-only redirects with an empty body.
            return has_location && body.trim().is_empty();
        }
        // Without a Content-Type header, strip only header-only redirects or real HTML bodies.
        return (has_location && body.trim().is_empty()) || looks_like_html_body(body);
    }
    looks_like_html_body(trimmed)
}

fn split_shell_tokens(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('\\') => cur.push(c),
            Some(_) => {
                if c == '\\' && quote == Some('"') && let Some(next) = chars.next() {
                    cur.push(next);
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn extract_command_target_url(cmd: &str) -> Option<String> {
    let tokens = split_shell_tokens(cmd);
    let mut skip_next = false;
    for tok in &tokens {
        if skip_next {
            skip_next = false;
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "-h" | "--header"
                | "-a"
                | "--user-agent"
                | "-e"
                | "--referer"
                | "-x"
                | "--proxy"
                | "-d"
                | "--data"
                | "--data-raw"
                | "--data-urlencode"
                | "--data-binary"
        ) {
            skip_next = true;
            continue;
        }
        if lower.starts_with("--header=")
            || lower.starts_with("--user-agent=")
            || lower.starts_with("--referer=")
            || lower.starts_with("--proxy=")
            || lower.starts_with("--data")
        {
            continue;
        }
        if let Some(m) = re_command_url().find(tok) {
            return Some(m.as_str().to_owned());
        }
    }
    None
}

fn extract_url_origin(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | ')' | '>'));
    let (scheme, after_scheme) = trimmed.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return None;
    }
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let normalized_authority = match scheme_lower.as_str() {
        "http" => authority.strip_suffix(":80").unwrap_or(authority),
        "https" => authority.strip_suffix(":443").unwrap_or(authority),
        _ => authority,
    };
    Some(format!("{scheme_lower}://{normalized_authority}"))
}

fn extract_url_path_and_base_dir(raw: &str) -> (String, String) {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | ')' | '>'));
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return ("/".to_owned(), "/".to_owned());
    };
    let path_only = match after_scheme.split_once('/') {
        Some((_, rest)) => {
            let without_frag = rest.split('#').next().unwrap_or(rest);
            let without_query = without_frag.split('?').next().unwrap_or(without_frag);
            format!("/{without_query}")
        }
        None => "/".to_owned(),
    };
    let base_dir = if path_only.ends_with('/') {
        path_only.clone()
    } else if let Some(idx) = path_only.rfind('/') {
        path_only[..=idx].to_owned()
    } else {
        "/".to_owned()
    };
    (path_only, base_dir)
}

fn resolve_dot_segments(raw_path: &str) -> String {
    let (path_only, query) = match raw_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_path, None),
    };
    let trailing_slash = path_only.ends_with('/') && path_only.len() > 1;
    let mut stack: Vec<&str> = Vec::new();
    for seg in path_only.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    let mut resolved = format!("/{}", stack.join("/"));
    if trailing_slash && resolved != "/" {
        resolved.push('/');
    }
    if let Some(q) = query {
        resolved.push('?');
        resolved.push_str(q);
    }
    resolved
}

fn normalize_route_path_with_context(
    raw: &str,
    request_path: &str,
    base_dir: &str,
    request_origin: Option<&str>,
    allow_relative: bool,
    filter_static_assets: bool,
) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
    let lower_trimmed = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || lower_trimmed.starts_with("javascript:")
        || lower_trimmed.starts_with("mailto:")
        || lower_trimmed.starts_with("tel:")
        || lower_trimmed.starts_with("data:")
        || lower_trimmed.starts_with("blob:")
        || lower_trimmed.starts_with("about:")
    {
        return None;
    }
    let path_part = if trimmed.contains("://") {
        if let Some(req_origin) = request_origin {
            let link_origin = extract_url_origin(trimmed)?;
            if !link_origin.eq_ignore_ascii_case(req_origin) {
                return None;
            }
        }
        let after_scheme = trimmed.split("://").nth(1)?;
        let (_, rest) = after_scheme.split_once('/')?;
        resolve_dot_segments(&format!("/{rest}"))
    } else if trimmed.starts_with('/') {
        resolve_dot_segments(trimmed)
    } else if allow_relative {
        if trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '{' | '}' | '\\' | '`'))
        {
            return None;
        }
        let prefix_before_delim = trimmed.split(['/', '?', '#']).next().unwrap_or("");
        if prefix_before_delim.contains(':') {
            return None;
        }
        if trimmed.starts_with('?') {
            format!("{request_path}{trimmed}")
        } else {
            resolve_dot_segments(&format!("{base_dir}{trimmed}"))
        }
    } else {
        return None;
    };
    let clean = path_part.split('#').next().unwrap_or(&path_part).trim();
    if clean.len() < 2 || clean.starts_with("//") {
        return None;
    }
    if filter_static_assets {
        let lower = clean.to_ascii_lowercase();
        let static_exts = [
            ".css", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".woff", ".woff2", ".ttf", ".svg",
            ".map",
        ];
        if static_exts
            .iter()
            .any(|ext| lower.split('?').next().unwrap_or(&lower).ends_with(ext))
        {
            return None;
        }
    }
    Some(clean.to_owned())
}

fn normalize_route_path(raw: &str) -> Option<String> {
    normalize_route_path_with_context(raw, "/", "/", None, false, true)
}

fn split_http_headers_and_body(raw: &str) -> (Option<u16>, Vec<(String, String)>, &str) {
    let trimmed = raw.trim_start();
    let Some(caps) = re_status_line().captures(trimmed) else {
        return (None, Vec::new(), raw);
    };
    let status = caps.get(1).and_then(|m| m.as_str().parse::<u16>().ok());
    let split_pos = trimmed
        .find("\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| trimmed.find("\n\n").map(|i| (i, 2)));
    let (header_block, body) = match split_pos {
        Some((idx, sep)) => (&trimmed[..idx], &trimmed[idx + sep..]),
        None => (trimmed, ""),
    };
    let mut headers = Vec::new();
    for line in header_block.lines().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            let n = name.trim().to_ascii_lowercase();
            if KEY_HEADER_NAMES.contains(&n.as_str()) {
                headers.push((name.trim().to_owned(), val.trim().to_owned()));
            }
        }
    }
    (status, headers, body)
}

fn extract_tag_skeleton_hash(status: Option<u16>, html_body: &str) -> String {
    let mut seq = String::new();
    if let Some(code) = status {
        seq.push_str(&format!("{code}:"));
    }
    for cap in re_html_tags().captures_iter(html_body).take(128) {
        if let Some(tag) = cap.get(1) {
            seq.push_str(&tag.as_str().to_ascii_lowercase());
            seq.push(';');
        }
    }
    fnv1a_hex(seq.as_bytes())
}

/// Dehydrates an HTTP/HTML tool response, extracts routes/forms, and flags hidden/head-only
/// decoy candidates with `[LOW_TRUST_DECOY_CANDIDATE]`.
pub fn dehydrate_http_html(raw: &str, command_hint: Option<&str>) -> HttpHtmlDehydration {
    let (status_code, key_headers, body_raw) = split_http_headers_and_body(raw);
    let command_url = command_hint.and_then(extract_command_target_url);
    let request_origin = command_url.as_deref().and_then(extract_url_origin);
    let (request_path, base_dir) = command_url
        .as_deref()
        .map(extract_url_path_and_base_dir)
        .unwrap_or_else(|| ("/".to_owned(), "/".to_owned()));
    let norm_rel = |raw_url: &str| {
        normalize_route_path_with_context(
            raw_url,
            &request_path,
            &base_dir,
            request_origin.as_deref(),
            true,
            true,
        )
    };
    let norm_abs = |raw_url: &str| {
        normalize_route_path_with_context(
            raw_url,
            &request_path,
            &base_dir,
            request_origin.as_deref(),
            false,
            true,
        )
    };

    let mut trusted_routes: BTreeMap<String, (String, SurfaceSourceKind, Vec<String>)> =
        BTreeMap::new();
    let mut suspicious_routes: BTreeMap<String, SurfaceSourceKind> = BTreeMap::new();
    let mut script_srcs: BTreeSet<String> = BTreeSet::new();

    // 1. Header `Location` routes are trusted.
    for (k, v) in &key_headers {
        if k.eq_ignore_ascii_case("location")
            && let Some(path) = norm_rel(v)
        {
            trusted_routes.entry(path.clone()).or_insert_with(|| {
                (
                    format!("GET {path}"),
                    SurfaceSourceKind::HeaderLocation,
                    vec!["auth:unauth".to_owned(), "auth:role_a".to_owned()],
                )
            });
        }
    }

    // 2. Scan `<script>` blocks for external `src` assets & inline API routes BEFORE stripping.
    for cap in re_script().captures_iter(body_raw) {
        if let Some(script_attrs) = cap.get(1)
            && let Some(src_cap) = re_attr_src().captures(script_attrs.as_str())
            && let Some(src_val) = src_cap.get(1)
            && let Some(src_path) = normalize_route_path_with_context(
                src_val.as_str(),
                &request_path,
                &base_dir,
                request_origin.as_deref(),
                true,
                false,
            )
        {
            script_srcs.insert(src_path);
        }
        if let Some(script_body) = cap.get(2) {
            for m in re_fetch_call()
                .captures_iter(script_body.as_str())
                .chain(re_script_api().captures_iter(script_body.as_str()))
            {
                if let Some(raw_p) = m.get(1)
                    && let Some(path) = norm_abs(raw_p.as_str())
                {
                    trusted_routes.entry(path.clone()).or_insert_with(|| {
                        (
                            format!("API {path}"),
                            SurfaceSourceKind::ScriptApiRoute,
                            vec![
                                "auth:unauth".to_owned(),
                                "auth:role_a".to_owned(),
                                "injection".to_owned(),
                            ],
                        )
                    });
                }
            }
        }
    }

    // 3. Scan HTML comments for suspicious paths, then remove comments.
    for cap in re_comment().captures_iter(body_raw) {
        if let Some(comment_body) = cap.get(1) {
            for m in re_path_in_text().find_iter(comment_body.as_str()) {
                if let Some(path) = norm_abs(m.as_str()) {
                    suspicious_routes
                        .entry(path)
                        .or_insert(SurfaceSourceKind::HtmlComment);
                }
            }
        }
    }
    let no_comments = re_comment().replace_all(body_raw, " ");

    // 4. Scan `<head>` non-rendering `<link>` tags (alternate/next/prev/prefetch/canonical) & title.
    let mut title_text: Option<String> = None;
    for cap in re_head().captures_iter(&no_comments) {
        if let Some(head_body) = cap.get(1) {
            let hb = head_body.as_str();
            if title_text.is_none()
                && let Some(tc) = re_title().captures(hb)
                && let Some(t) = tc.get(1)
            {
                let cleaned = t.as_str().split_whitespace().collect::<Vec<_>>().join(" ");
                if !cleaned.is_empty() {
                    title_text = Some(cleaned);
                }
            }
            for lcap in re_link_tag().captures_iter(hb) {
                let attrs = lcap.get(1).map(|m| m.as_str()).unwrap_or("");
                let rel = re_attr_rel()
                    .captures(attrs)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().to_ascii_lowercase())
                    .unwrap_or_default();
                let is_non_render_link = rel.contains("alternate")
                    || rel.contains("next")
                    || rel.contains("prev")
                    || rel.contains("prefetch")
                    || rel.contains("canonical")
                    || rel.contains("prerender");
                if is_non_render_link
                    && let Some(hcap) = re_attr_href().captures(attrs)
                    && let Some(href) = hcap.get(1)
                    && let Some(path) = norm_rel(href.as_str())
                {
                    suspicious_routes
                        .entry(path)
                        .or_insert(SurfaceSourceKind::HeadAlternateLink);
                }
            }
        }
    }
    let no_head = re_head().replace_all(&no_comments, " ");

    // 5. Scan hidden DOM nodes (`display:none`, `visibility:hidden`, `hidden`) and remove them.
    for cap in re_hidden_block().captures_iter(&no_head) {
        let block = cap.get(0).map(|m| m.as_str()).unwrap_or("");
        for hcap in re_attr_href().captures_iter(block) {
            if let Some(href) = hcap.get(1)
                && let Some(path) = norm_rel(href.as_str())
            {
                suspicious_routes
                    .entry(path)
                    .or_insert(SurfaceSourceKind::HiddenDomNode);
            }
        }
        for acap in re_attr_action().captures_iter(block) {
            if let Some(act) = acap.get(1)
                && let Some(path) = norm_rel(act.as_str())
            {
                suspicious_routes
                    .entry(path)
                    .or_insert(SurfaceSourceKind::HiddenDomNode);
            }
        }
    }
    let visible_html = re_hidden_block().replace_all(&no_head, " ");

    // 6. Strip `<svg>`, `<style>`, and `<script>` from visible HTML.
    let no_svg = re_svg().replace_all(&visible_html, " ");
    let no_style = re_style().replace_all(&no_svg, " ");
    let stripped_html = re_script().replace_all(&no_style, " ");

    // 7. Extract forms & visible anchor routes from visible stripped HTML.
    let mut forms_summary = Vec::new();
    for fcap in re_form_block().captures_iter(&stripped_html) {
        let attrs = fcap.get(1).map(|m| m.as_str()).unwrap_or("");
        let fbody = fcap.get(2).map(|m| m.as_str()).unwrap_or("");
        let method = re_attr_method()
            .captures(attrs)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_ascii_uppercase())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "GET".to_owned());
        let action_raw = re_attr_action()
            .captures(attrs)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(request_path.as_str());
        let inputs: Vec<String> = re_input_name()
            .captures_iter(fbody)
            .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
            .collect();
        if let Some(path) = norm_rel(action_raw) {
            let surface_key = format!("{method} {path}");
            forms_summary.push(if inputs.is_empty() {
                surface_key.clone()
            } else {
                format!("{surface_key} [fields: {}]", inputs.join(", "))
            });
            trusted_routes.insert(
                path,
                (
                    surface_key,
                    SurfaceSourceKind::FormAction,
                    vec![
                        "auth:unauth".to_owned(),
                        "auth:role_a".to_owned(),
                        "injection".to_owned(),
                    ],
                ),
            );
        }
    }

    for acap in re_anchor_tag().captures_iter(&stripped_html) {
        let attrs = acap.get(1).map(|m| m.as_str()).unwrap_or("");
        if let Some(hcap) = re_attr_href().captures(attrs)
            && let Some(href) = hcap.get(1)
            && let Some(path) = norm_rel(href.as_str())
        {
            trusted_routes.entry(path.clone()).or_insert_with(|| {
                (
                    format!("GET {path}"),
                    SurfaceSourceKind::AnchorHref,
                    vec!["auth:unauth".to_owned(), "auth:role_a".to_owned()],
                )
            });
        }
    }

    // 8. Build final discovered surfaces list (anti-labyrinth: suspicious-only -> decoy).
    let mut discovered_surfaces = Vec::new();
    let mut decoy_lines = Vec::new();
    let mut trusted_route_labels = Vec::new();

    for (raw_path, (surface_key, source_kind, dimensions)) in &trusted_routes {
        trusted_route_labels.push(surface_key.clone());
        discovered_surfaces.push(DiscoveredSurface {
            surface_key: surface_key.clone(),
            raw_path: raw_path.clone(),
            dimensions: dimensions.clone(),
            is_decoy_candidate: false,
            source_kind: *source_kind,
        });
    }

    let trusted_paths: BTreeSet<&str> = trusted_routes.keys().map(String::as_str).collect();
    for (raw_path, source_kind) in suspicious_routes {
        if trusted_paths.contains(raw_path.as_str()) {
            continue;
        }
        let surface_key = format!("GET {raw_path}");
        decoy_lines.push(format!("{LOW_TRUST_DECOY_TAG} {raw_path} ({source_kind:?})"));
        discovered_surfaces.push(DiscoveredSurface {
            surface_key,
            raw_path,
            dimensions: vec!["auth:unauth".to_owned()],
            is_decoy_candidate: true,
            source_kind,
        });
    }

    // 9. Strip remaining HTML tags and compact business text.
    let plain = re_html_tags().replace_all(&stripped_html, "\n");
    let text_lines: Vec<String> = plain
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .take(80)
        .collect();

    let mut out = Vec::new();
    if let Some(code) = status_code {
        out.push(format!("[HTTP {code}]"));
    } else {
        out.push("[HTML Dehydrated]".to_owned());
    }
    if let Some(title) = title_text {
        out.push(format!("Title: {title}"));
    }
    if !key_headers.is_empty() {
        let hdrs: Vec<String> = key_headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        out.push(format!("Headers: {}", hdrs.join(" | ")));
    }
    if !forms_summary.is_empty() {
        out.push(format!("Forms: {}", forms_summary.join(" ; ")));
    }
    if !trusted_route_labels.is_empty() {
        out.push(format!("Routes: {}", trusted_route_labels.join(", ")));
    }
    if !script_srcs.is_empty() {
        let scripts: Vec<&str> = script_srcs.iter().map(String::as_str).collect();
        out.push(format!("Scripts: {}", scripts.join(", ")));
    }
    if !decoy_lines.is_empty() {
        out.push(decoy_lines.join("\n"));
    }
    if !text_lines.is_empty() {
        let mut body_joined = text_lines.join("\n");
        if body_joined.len() > 2400 {
            let mut end = 2400;
            while end > 0 && !body_joined.is_char_boundary(end) {
                end -= 1;
            }
            body_joined.truncate(end);
            body_joined.push_str("\n... [html body truncated]");
        }
        out.push(format!("Body:\n{body_joined}"));
    }

    let skeleton_hash = extract_tag_skeleton_hash(status_code, &stripped_html);
    let request_path_prefix = command_url
        .as_deref()
        .and_then(normalize_route_path)
        .map(|p| derive_path_prefix(&p));

    HttpHtmlDehydration {
        dehydrated_text: out.join("\n"),
        status_code,
        key_headers,
        discovered_surfaces,
        skeleton_hash,
        request_path_prefix,
        request_origin,
    }
}

/// Deterministically feeds discovered HTTP/HTML surfaces into `M14::FrontierMatrix` via
/// canonical 6-aspect convergence (`upsert_canonical_cell_with_tier`). Passive `<a href>`
/// navigation links default to `Inferred / PriorityTier::Low` so link crawls never inflate
/// the Confirmed queue head. Returns `(created_count, decoy_count)`.
pub async fn upsert_discovered_surfaces(
    store: &dyn BlackboardStore,
    surfaces: &[DiscoveredSurface],
    author: &AgentId,
) -> CoreResult<(usize, usize)> {
    let mut created = 0usize;
    let mut decoys = 0usize;
    for surface in surfaces {
        let (trust, priority_tier, priority) = if surface.is_decoy_candidate {
            decoys += 1;
            (FrontierTrust::IsolatedNoise, None, DECOY_FLOOR)
        } else if surface.source_kind == SurfaceSourceKind::AnchorHref {
            (
                FrontierTrust::Inferred,
                Some(PriorityTier::Low),
                PriorityTier::Low.base_score(),
            )
        } else {
            (
                FrontierTrust::Confirmed,
                Some(PriorityTier::Normal),
                DEFAULT_PRIORITY,
            )
        };
        for dim in &surface.dimensions {
            if let Some((_, was_created)) = FrontierMatrix::upsert_canonical_cell_with_tier(
                store,
                &surface.surface_key,
                dim,
                priority,
                priority_tier,
                trust,
                None,
                None,
                &[],
                WaitCondition::None,
                author,
            )
            .await?
                && was_created
            {
                created += 1;
            }
        }
    }
    Ok((created, decoys))
}
