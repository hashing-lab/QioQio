//! HTTP REST API routes and static PWA/SPA delegation for `RemoteHubServer`.

use std::sync::Arc;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpStream;

use crate::error::DaemonResult;

use super::RemoteHubState;
use super::pairing::{DeviceRole, WS_TICKET_TTL_MS};
use super::static_web::{serve_static_asset_or_404, write_http_json};

#[derive(Deserialize)]
struct ClaimRequest {
    #[serde(default)]
    pair_id: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    requested_role: DeviceRole,
}

pub(super) async fn handle_http_request(
    state: Arc<RemoteHubState>,
    mut stream: TcpStream,
) -> DaemonResult<()> {
    let mut reader = BufReader::new(&mut stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http_json(reader.into_inner(), 400, r#"{"error":"bad_request"}"#).await;
    }
    let method = parts[0];
    let target = parts[1];
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut content_len: usize = 0;
    let mut auth_bearer: Option<String> = None;
    let mut origin: Option<String> = None;
    let mut host_header: Option<String> = None;
    loop {
        let mut hline = String::new();
        let bytes = reader.read_line(&mut hline).await?;
        if bytes == 0 || hline == "\r\n" || hline == "\n" {
            break;
        }
        if let Some((k, v)) = hline.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim();
            match kl.as_str() {
                "content-length" => {
                    content_len = vt.parse().unwrap_or(0).min(256 * 1024);
                }
                "authorization" => {
                    if let Some(tok) = vt
                        .strip_prefix("Bearer ")
                        .or_else(|| vt.strip_prefix("bearer "))
                    {
                        auth_bearer = Some(tok.trim().to_owned());
                    }
                }
                "origin" => {
                    origin = Some(vt.to_owned());
                }
                "host" => {
                    host_header = Some(vt.to_owned());
                }
                _ => {}
            }
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }
    let sock = reader.into_inner();

    match (method, path) {
        ("GET", "/api/remote/health") => {
            let sessions = state.list_all_sessions().await.len();
            let threads = match state.workspace_bridge() {
                Some(b) => b.list_threads().await.len(),
                None => 0,
            };
            let devices = state.pairing.list_devices().len();
            let host_name = std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "QioQio Desktop".to_owned());
            let payload = serde_json::json!({
                "ok": true,
                "mode": "direct",
                "host_name": host_name,
                "protocol_version": crate::protocol::PROTOCOL_VERSION,
                "sessions": sessions,
                "threads": threads,
                "has_workspace_bridge": state.workspace_bridge().is_some(),
                "paired_devices": devices,
            });
            write_http_json(sock, 200, &payload.to_string()).await
        }
        ("POST", "/api/remote/pair/claim") => {
            let Ok(req) = serde_json::from_slice::<ClaimRequest>(&body) else {
                return write_http_json(sock, 400, r#"{"error":"invalid_json"}"#).await;
            };
            let lookup = if !req.pair_id.trim().is_empty() {
                req.pair_id.trim()
            } else {
                req.code.trim()
            };
            match state.pairing.claim_pairing_by_code_or_id(
                lookup,
                req.device_name,
                req.requested_role,
            ) {
                Ok((resolved_pair_id, poll_secret, confirm_code)) => {
                    let payload = serde_json::json!({
                        "pair_id": resolved_pair_id,
                        "poll_secret": poll_secret,
                        "confirm_code": confirm_code,
                    });
                    write_http_json(sock, 200, &payload.to_string()).await
                }
                Err(err) => {
                    let status = if matches!(err, crate::error::DaemonError::RateLimited(_)) {
                        429
                    } else {
                        400
                    };
                    let payload = serde_json::json!({ "error": err.to_string() });
                    write_http_json(sock, status, &payload.to_string()).await
                }
            }
        }
        ("GET", "/api/remote/pair/poll") => {
            let pair_id = extract_query_param(query, "pair_id").unwrap_or_default();
            let poll_secret = extract_query_param(query, "poll_secret").unwrap_or_default();
            let outcome = state.pairing.poll_pairing(&pair_id, &poll_secret);
            let payload = serde_json::to_string(&outcome)?;
            write_http_json(sock, 200, &payload).await
        }
        ("POST", "/api/remote/ws-ticket") => {
            if !state.is_origin_allowed(origin.as_deref(), host_header.as_deref()) {
                return write_http_json(sock, 403, r#"{"error":"forbidden_origin"}"#).await;
            }
            let Some(bearer) = auth_bearer.as_deref() else {
                return write_http_json(sock, 401, r#"{"error":"missing_bearer_token"}"#).await;
            };
            match state.pairing.mint_ws_ticket(bearer) {
                Ok((ticket, dev)) => {
                    let payload = serde_json::json!({
                        "ticket": ticket,
                        "expires_in_secs": WS_TICKET_TTL_MS / 1000,
                        "device_id": dev.device_id,
                        "role": dev.role,
                    });
                    write_http_json(sock, 200, &payload.to_string()).await
                }
                Err(_) => write_http_json(sock, 401, r#"{"error":"unauthorized"}"#).await,
            }
        }
        ("GET", "/api/remote/sessions") => {
            let Some(bearer) = auth_bearer.as_deref() else {
                return write_http_json(sock, 401, r#"{"error":"missing_bearer_token"}"#).await;
            };
            if state.pairing.verify_device_token(bearer).is_none() {
                return write_http_json(sock, 401, r#"{"error":"unauthorized"}"#).await;
            }
            let sessions = state.list_all_sessions().await;
            let payload = serde_json::json!({ "sessions": sessions });
            write_http_json(sock, 200, &payload.to_string()).await
        }
        ("GET" | "HEAD", _) if !path.starts_with("/api/") => {
            serve_static_asset_or_404(
                sock,
                method,
                path,
                state.config.serve_pwa,
                state.resolved_web_dist(),
            )
            .await
        }
        _ => write_http_json(sock, 404, r#"{"error":"not_found"}"#).await,
    }
}

pub(super) fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}
