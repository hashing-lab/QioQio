//! Loopback-only local HTTP inspector (`qioqio-harness fact ui`).
//!
//! Serves a zero-CDN interactive 5-tab Fact Cloud explorer & curator backed directly
//! by `FactStore` over `tokio::net::TcpListener`, guarded by a per-process random
//! CSRF token (`X-OpenFact-Token`) on all state-mutating `POST /api/action` calls.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use qioqio_facts::{
    AnalysisAspect, CompositeRedactor, DefaultPackRedactor, ExportOptions, FactKind, FactQuery,
    FactStore, OriginRef, PackFormat, RelationKind, ReviseAction, ReviseFactRequest, Visibility,
    export_pack,
};
use qioqio_plugins::m10_safety_guard::Redactor;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::commands::FactUiArgs;

const UI_HTML_TEMPLATE: &str = include_str!("fact_ui.html");
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;

#[derive(Clone)]
struct UiState {
    store: FactStore,
    csrf_token: String,
    fact_limit: usize,
}

pub fn generate_csrf_token() -> String {
    format!(
        "of-{}-{}",
        qioqio_core::SessionId::new(),
        qioqio_core::SessionId::new()
    )
}

pub fn parse_loopback_host(host: &str) -> Result<IpAddr> {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let ip: IpAddr = trimmed
        .parse()
        .with_context(|| format!("invalid bind host '{trimmed}'; expected loopback IP"))?;
    if !ip.is_loopback() {
        bail!(
            "refusing to bind fact ui to non-loopback address '{ip}'; use 127.0.0.1 or ::1"
        );
    }
    Ok(ip)
}

pub async fn exec_fact_ui(store: FactStore, args: FactUiArgs) -> Result<Value> {
    let ip = parse_loopback_host(&args.host)?;
    let addr = SocketAddr::new(ip, args.port);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind fact ui on {addr}"))?;
    let bound = listener.local_addr()?;
    let csrf_token = generate_csrf_token();
    let url = format!("http://{bound}/");

    eprintln!("OpenFact Local UI listening at {url} (loopback only, press Ctrl+C to stop)");

    let cancel = CancellationToken::new();
    let ctrl_c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c.cancel();
        }
    });

    serve_fact_ui_listener(store, listener, csrf_token, args.fact_limit, cancel).await?;
    Ok(json!({ "stopped": true, "url": url }))
}

pub async fn serve_fact_ui_listener(
    store: FactStore,
    listener: TcpListener,
    csrf_token: String,
    fact_limit: usize,
    cancel: CancellationToken,
) -> Result<()> {
    let state = Arc::new(UiState {
        store,
        csrf_token,
        fact_limit: fact_limit.clamp(1, 2000),
    });

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, st).await;
                });
            }
        }
    }
    Ok(())
}

async fn handle_connection(mut stream: TcpStream, state: Arc<UiState>) -> Result<()> {
    let Some(req) = read_http_request(&mut stream).await? else {
        return Ok(());
    };
    let (status, content_type, body) = route_request(&req, &state);
    write_http_response(&mut stream, status, content_type, &body).await
}

struct RawHttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<RawHttpRequest>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            bail!("unexpected EOF while reading HTTP headers");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            bail!("HTTP headers exceed limit");
        }
    };

    let header_str = std::str::from_utf8(&buf[..header_end])?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let target = parts.next().unwrap_or("/").to_owned();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if content_len > MAX_HTTP_BODY_BYTES {
        bail!("HTTP body exceeds limit");
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let need = content_len - body.len();
        body.extend_from_slice(&chunk[..n.min(need)]);
    }
    body.truncate(content_len);

    Ok(Some(RawHttpRequest {
        method,
        target,
        headers,
        body,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

fn json_resp(status: &'static str, val: &Value) -> (&'static str, &'static str, Vec<u8>) {
    (
        status,
        "application/json; charset=utf-8",
        serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec()),
    )
}

fn route_request(req: &RawHttpRequest, state: &UiState) -> (&'static str, &'static str, Vec<u8>) {
    let (path, query_str) = req
        .target
        .split_once('?')
        .unwrap_or((req.target.as_str(), ""));
    let params = parse_query_params(query_str);

    match (req.method.as_str(), path) {
        ("GET", "/" | "/index.html") => {
            let escaped_token = serde_json::to_string(&state.csrf_token)
                .unwrap_or_else(|_| "\"\"".to_owned());
            let html = UI_HTML_TEMPLATE.replace("__OPENFACT_TOKEN_JSON__", &escaped_token);
            ("200 OK", "text/html; charset=utf-8", html.into_bytes())
        }
        ("GET", "/api/snapshot") => {
            let limit = params
                .get("limit")
                .and_then(|v| v.first())
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(state.fact_limit)
                .clamp(1, 2000);
            match state.store.ui_snapshot(limit) {
                Ok(snap) => json_resp("200 OK", &serde_json::to_value(snap).unwrap_or(Value::Null)),
                Err(e) => json_resp("500 Internal Server Error", &json!({ "error": e.to_string() })),
            }
        }
        ("GET", "/api/search") => {
            let get1 = |k: &str| {
                params
                    .get(k)
                    .and_then(|v| v.first())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            };
            let flag = |k: &str| {
                get1(k).is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"))
            };
            let vaults: Vec<String> = params
                .get("vault")
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect();
            let q = FactQuery {
                query: get1("q").unwrap_or_default(),
                vaults,
                subject: get1("subject"),
                component: get1("component"),
                target_version: get1("version"),
                target_environment: get1("environment"),
                surface_prefix: get1("surface_prefix"),
                kind: get1("kind").map(|k| FactKind::parse_open(&k)),
                aspect: get1("aspect").map(|a| AnalysisAspect::parse_str(&a)),
                include_staged: flag("include_staged"),
                include_archived: flag("include_archived"),
                include_refuted: flag("include_refuted"),
                limit: get1("limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(50)
                    .clamp(1, 500),
            };
            match state.store.search(&q) {
                Ok(resp) => json_resp("200 OK", &serde_json::to_value(resp).unwrap_or(Value::Null)),
                Err(e) => json_resp("500 Internal Server Error", &json!({ "error": e.to_string() })),
            }
        }
        ("GET", "/api/graph") => {
            let anchor = params
                .get("anchor")
                .and_then(|v| v.first())
                .cloned()
                .unwrap_or_default();
            if anchor.trim().is_empty() {
                return json_resp(
                    "400 Bad Request",
                    &json!({ "error": "missing required query parameter 'anchor'" }),
                );
            }
            let depth = params
                .get("depth")
                .and_then(|v| v.first())
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(2)
                .clamp(1, 4);
            let vaults: Vec<String> = params
                .get("vault")
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect();
            let rels: Vec<RelationKind> = params
                .get("relation")
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .map(|r| RelationKind::parse_open(&r))
                .collect();
            match state.store.traverse_graph(&anchor, &vaults, depth, &rels) {
                Ok(g) => json_resp("200 OK", &serde_json::to_value(g).unwrap_or(Value::Null)),
                Err(e) => json_resp("500 Internal Server Error", &json!({ "error": e.to_string() })),
            }
        }
        ("GET", p) if p.starts_with("/api/fact/") => {
            let raw_id = &p["/api/fact/".len()..];
            let fact_id = percent_decode(raw_id);
            if fact_id.trim().is_empty() {
                return json_resp("400 Bad Request", &json!({ "error": "empty fact_id" }));
            }
            match state.store.get_detail(&fact_id, true, true) {
                Ok(detail) => {
                    json_resp("200 OK", &serde_json::to_value(detail).unwrap_or(Value::Null))
                }
                Err(e) => json_resp("404 Not Found", &json!({ "error": e.to_string() })),
            }
        }
        ("POST", "/api/action") => handle_post_action(req, state),
        _ => json_resp(
            "404 Not Found",
            &json!({ "error": format!("unknown route {} {}", req.method, path) }),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct UiActionRequest {
    action: String,
    #[serde(default)]
    fact_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    target_vault: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    mark_verified: bool,
    #[serde(default)]
    vaults: Vec<String>,
    #[serde(default)]
    include_internal: bool,
    #[serde(default)]
    include_private: bool,
}

fn handle_post_action(
    req: &RawHttpRequest,
    state: &UiState,
) -> (&'static str, &'static str, Vec<u8>) {
    let provided = req
        .headers
        .get("x-openfact-token")
        .map(String::as_str)
        .unwrap_or_default();
    if provided != state.csrf_token {
        return json_resp(
            "403 Forbidden",
            &json!({ "error": "missing or invalid X-OpenFact-Token CSRF header" }),
        );
    }

    let payload: UiActionRequest = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => {
            return json_resp(
                "400 Bad Request",
                &json!({ "error": format!("invalid JSON payload: {e}") }),
            );
        }
    };

    if payload.action == "export_dry_run" {
        let m10 = Redactor::new(&[]);
        let redactor = CompositeRedactor {
            base: DefaultPackRedactor::strict(),
            extra: move |s: &str| m10.redact_str_sync(s),
        };
        let dummy_out = std::env::temp_dir().join("openfact_ui_dry_run");
        return match export_pack(
            &state.store,
            &dummy_out,
            &ExportOptions {
                vaults: payload.vaults,
                format: PackFormat::Dir,
                since: None,
                include_internal: payload.include_internal,
                include_private: payload.include_private,
                include_staged: false,
                dry_run: true,
                publisher: Some("fact_ui_preview".to_owned()),
                include_summary_md: false,
            },
            &redactor,
        ) {
            Ok(rep) => json_resp("200 OK", &serde_json::to_value(rep).unwrap_or(Value::Null)),
            Err(e) => json_resp("500 Internal Server Error", &json!({ "error": e.to_string() })),
        };
    }

    let Some(fact_id) = payload
        .fact_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        return json_resp(
            "400 Bad Request",
            &json!({ "error": "action requires non-empty 'fact_id'" }),
        );
    };

    let reason = payload
        .reason
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("fact_ui {}", payload.action));

    let act = match payload.action.as_str() {
        "approve_staged" => ReviseAction::ApproveStaged {
            mark_verified: payload.mark_verified,
        },
        "verify" => ReviseAction::Verify { evidence: None },
        "retract" => ReviseAction::Retract,
        "refute" => ReviseAction::Refute { evidence: None },
        "promote" => ReviseAction::Promote {
            target_vault: payload
                .target_vault
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "global".to_owned()),
            visibility: payload.visibility.map(|v| Visibility::parse_str(&v)),
        },
        other => {
            return json_resp(
                "400 Bad Request",
                &json!({ "error": format!("unsupported action '{other}'") }),
            );
        }
    };

    match state.store.revise_fact(ReviseFactRequest {
        fact_id,
        actor: OriginRef::human("fact_ui"),
        reason,
        authorized_write_vault: None,
        action: act,
    }) {
        Ok(outcome) => json_resp(
            "200 OK",
            &serde_json::to_value(outcome).unwrap_or(Value::Null),
        ),
        Err(e) => json_resp("400 Bad Request", &json!({ "error": e.to_string() })),
    }
}

fn parse_query_params(query: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.entry(percent_decode(k))
            .or_default()
            .push(percent_decode(v));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
