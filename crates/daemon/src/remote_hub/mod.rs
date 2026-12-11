//! Unified Multi-Session HTTP + Browser WebSocket Remote Hub for Mobile & Browser clients.
//!
//! Serves on a single TCP port (loopback only; use an authenticated encrypted tunnel or reverse proxy for remote clients):
//! - Embedded responsive Web / PWA companion UI (`GET /`, `/app.js`, `/manifest.webmanifest`, `/sw.js`)
//! - QR/code device pairing (`POST /api/remote/pair/claim`, `GET /api/remote/pair/poll`)
//! - Browser-safe short-lived WS ticket exchange (`POST /api/remote/ws-ticket`)
//! - Unified Desktop + CLI session discovery (`GET /api/remote/sessions`)
//! - Authenticated, Origin-validated, RBAC-enforced session WebSocket (`GET /api/remote/sessions/{id}/ws?ticket=...`)
//! - Instant Kill Switch disconnecting all active remote WS connections on `revoke_all_devices()`.

pub mod pairing;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use qioqio_core::SessionId;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::error::{DaemonError, DaemonResult};
use crate::ipc::IpcEndpoint;
use crate::multi_session::{HostedSessionsSnapshot, MultiSessionManager};
use crate::protocol::{
    ClientFrame, DefaultSecretRedactor, MAX_FRAME_BYTES, OutboundRedactor, ServerFrame,
    decode_client_frame, encode_client_frame, encode_server_frame_inline,
};
use crate::remote_ipc::connect_raw_ipc;
use crate::server::{DaemonSessionHost, FrameReader, FrameWriter, serve_frame_session};

pub use pairing::{
    DeviceRole, MAX_PENDING_PAIRINGS, PairChallengeStatus, PairChallengeView, PairPollOutcome,
    PairedDeviceView, REMOTE_PAIRING_TTL_MS, RemotePairingStore, WS_TICKET_TTL_MS,
};

const PWA_INDEX_HTML: &str = include_str!("../../assets/web_pwa/index.html");
const PWA_APP_JS: &str = include_str!("../../assets/web_pwa/app.js");
const PWA_MANIFEST_JSON: &str = include_str!("../../assets/web_pwa/manifest.webmanifest");
const PWA_SW_JS: &str = include_str!("../../assets/web_pwa/sw.js");

/// Configuration for [`RemoteHubServer`].
#[derive(Clone, Debug)]
pub struct RemoteHubConfig {
    pub bind_addr: SocketAddr,
    /// Optional explicit Origin allowlist for browser WebSocket upgrades.
    /// When empty, same-origin (`http://<Host>` / `https://<Host>`) and localhost origins are allowed.
    pub allowed_origins: HashSet<String>,
    /// Optional path to `qioqiod-sessions.json` so standalone CLI `chat --expose` sessions
    /// also appear in `GET /api/remote/sessions` and can be bridged over WebSocket.
    pub session_registry_path: Option<PathBuf>,
    pub serve_pwa: bool,
}

impl RemoteHubConfig {
    #[must_use]
    pub fn loopback(port: u16) -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            allowed_origins: HashSet::new(),
            session_registry_path: None,
            serve_pwa: true,
        }
    }
}

/// Unified session summary returned by `GET /api/remote/sessions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHubSessionView {
    pub session_id: String,
    pub source: String,
    pub status: qioqio_core::SessionStatus,
    pub head_seq: u64,
    pub attached_clients: usize,
    pub pending_hitl_count: usize,
}

/// Shared state backing [`RemoteHubServer`], accessible from Desktop UI, CLI, and `qioqiod`.
pub struct RemoteHubState {
    pub sessions: Arc<MultiSessionManager>,
    pub pairing: Arc<RemotePairingStore>,
    pub redactor: Arc<dyn OutboundRedactor>,
    pub config: RemoteHubConfig,
    revoke_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
}

impl RemoteHubState {
    #[must_use]
    pub fn new(
        sessions: Arc<MultiSessionManager>,
        config: RemoteHubConfig,
        redactor: Option<Arc<dyn OutboundRedactor>>,
    ) -> Arc<Self> {
        let (revoke_tx, _) = watch::channel(0u64);
        let (shutdown_tx, _) = watch::channel(false);
        Arc::new(Self {
            sessions,
            pairing: Arc::new(RemotePairingStore::new()),
            redactor: redactor.unwrap_or_else(|| Arc::new(DefaultSecretRedactor::new())),
            config,
            revoke_tx,
            shutdown_tx,
        })
    }

    /// Emergency Kill Switch: revokes every paired device and immediately disconnects all active
    /// remote WebSocket connections.
    pub fn trigger_kill_switch(&self) -> usize {
        let count = self.pairing.revoke_all_devices();
        let next = self.revoke_tx.borrow().saturating_add(1);
        let _ = self.revoke_tx.send(next);
        count
    }

    /// Revokes one device and signals active sockets to re-check authorization.
    pub fn revoke_device(&self, device_id: &str) -> bool {
        let ok = self.pairing.revoke_device(device_id);
        if ok {
            let next = self.revoke_tx.borrow().saturating_add(1);
            let _ = self.revoke_tx.send(next);
        }
        ok
    }

    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Lists all active in-process `MultiSessionManager` sessions plus external CLI/daemon
    /// sessions published in `qioqiod-sessions.json`.
    pub async fn list_all_sessions(&self) -> Vec<RemoteHubSessionView> {
        let mut by_id: std::collections::BTreeMap<String, RemoteHubSessionView> =
            std::collections::BTreeMap::new();

        for s in self.sessions.list_sessions().await {
            let sid = s.session_id.as_str().to_owned();
            by_id.insert(
                sid.clone(),
                RemoteHubSessionView {
                    session_id: sid,
                    source: "hosted".to_owned(),
                    status: s.status,
                    head_seq: s.head_seq,
                    attached_clients: s.attached_clients,
                    pending_hitl_count: s.pending_hitl_count,
                },
            );
        }

        if let Some(ref reg_path) = self.config.session_registry_path
            && let Ok(snap) = HostedSessionsSnapshot::read_from_path(reg_path)
        {
            for rec in snap.sessions {
                by_id
                    .entry(rec.session_id.clone())
                    .or_insert(RemoteHubSessionView {
                        session_id: rec.session_id,
                        source: "cli_ipc".to_owned(),
                        status: rec.status,
                        head_seq: rec.head_seq,
                        attached_clients: rec.attached_clients,
                        pending_hitl_count: rec.pending_hitl_count,
                    });
            }
        }

        by_id.into_values().collect()
    }

    async fn resolve_session_target(&self, session_id: &str) -> Option<HubSessionTarget> {
        let sid = SessionId::from_string(session_id);
        if let Some(host) = self.sessions.get(&sid).await {
            return Some(HubSessionTarget::InProcess(host));
        }
        if let Some(ref reg_path) = self.config.session_registry_path
            && let Ok(snap) = HostedSessionsSnapshot::read_from_path(reg_path)
            && let Some(rec) = snap.sessions.into_iter().find(|r| r.session_id == session_id)
            && let Some(ipc_target) = rec.ipc_target
        {
            return Some(HubSessionTarget::ExternalIpc(IpcEndpoint::from_target_string(
                &ipc_target,
            )));
        }
        None
    }

    fn is_origin_allowed(&self, origin: Option<&str>, host_header: Option<&str>) -> bool {
        let Some(orig) = origin.map(str::trim).filter(|s| !s.is_empty()) else {
            // Non-browser native clients omit Origin.
            return true;
        };
        if !self.config.allowed_origins.is_empty() {
            return self.config.allowed_origins.contains(orig);
        }
        if let Some(host) = host_header.map(str::trim).filter(|s| !s.is_empty())
            && (orig == format!("http://{host}") || orig == format!("https://{host}"))
        {
            return true;
        }
        orig.starts_with("http://127.0.0.1:")
            || orig.starts_with("http://localhost:")
            || orig.starts_with("https://127.0.0.1:")
            || orig.starts_with("https://localhost:")
    }
}

enum HubSessionTarget {
    InProcess(Arc<DaemonSessionHost>),
    ExternalIpc(IpcEndpoint),
}

/// Bound unified HTTP + Browser WebSocket Remote Hub listener.
pub struct RemoteHubServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    state: Arc<RemoteHubState>,
}

fn require_loopback_bind(addr: SocketAddr) -> DaemonResult<()> {
    if !addr.ip().is_loopback() {
        return Err(DaemonError::InsecureConfig(
            "Remote Hub itself is plaintext and accepts loopback bindings only; use an authenticated TLS proxy or encrypted tunnel for remote access".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn plaintext_hub_requires_loopback_before_binding() {
    for addr in ["127.0.0.1:0", "[::1]:0"] {
        assert!(require_loopback_bind(addr.parse().unwrap()).is_ok());
    }
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        assert!(matches!(
            require_loopback_bind(addr.parse().unwrap()),
            Err(DaemonError::InsecureConfig(_))
        ));
    }
}

impl RemoteHubServer {
    pub async fn bind(state: Arc<RemoteHubState>) -> DaemonResult<Self> {
        require_loopback_bind(state.config.bind_addr)?;
        let listener = TcpListener::bind(state.config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            state,
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn state(&self) -> &Arc<RemoteHubState> {
        &self.state
    }

    pub async fn serve(self) -> DaemonResult<()> {
        let mut shutdown_rx = self.state.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    let st = Arc::clone(&self.state);
                    tokio::spawn(async move {
                        if let Err(err) = handle_connection(st, stream).await {
                            tracing::debug!(peer = %peer_addr, error = %err, "remote hub connection closed");
                        }
                    });
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ClaimRequest {
    pair_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    requested_role: DeviceRole,
}

async fn handle_connection(state: Arc<RemoteHubState>, stream: TcpStream) -> DaemonResult<()> {
    // Peek request headers to decide between WebSocket Upgrade vs standard HTTP REST / PWA.
    let mut peek_buf = vec![0u8; 8192];
    let n = stream.peek(&mut peek_buf).await?;
    if n == 0 {
        return Ok(());
    }
    let header_preview = String::from_utf8_lossy(&peek_buf[..n]);
    let first_line = header_preview.lines().next().unwrap_or("");
    let is_ws_upgrade = header_preview
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("upgrade:") && l.to_ascii_lowercase().contains("websocket"));

    if is_ws_upgrade {
        return handle_browser_ws(state, stream, first_line).await;
    }
    handle_http_request(state, stream).await
}

async fn handle_http_request(state: Arc<RemoteHubState>, mut stream: TcpStream) -> DaemonResult<()> {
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
    loop {
        let mut hline = String::new();
        let bytes = reader.read_line(&mut hline).await?;
        if bytes == 0 || hline == "\r\n" || hline == "\n" {
            break;
        }
        if let Some((k, v)) = hline.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim();
            if kl == "content-length" {
                content_len = vt.parse().unwrap_or(0).min(256 * 1024);
            } else if kl == "authorization"
                && let Some(tok) = vt.strip_prefix("Bearer ").or_else(|| vt.strip_prefix("bearer "))
            {
                auth_bearer = Some(tok.trim().to_owned());
            }
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }
    let sock = reader.into_inner();

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") if state.config.serve_pwa => {
            write_http_static(sock, 200, "text/html; charset=utf-8", PWA_INDEX_HTML).await
        }
        ("GET", "/app.js") if state.config.serve_pwa => {
            write_http_static(sock, 200, "application/javascript; charset=utf-8", PWA_APP_JS).await
        }
        ("GET", "/manifest.webmanifest") if state.config.serve_pwa => {
            write_http_static(
                sock,
                200,
                "application/manifest+json; charset=utf-8",
                PWA_MANIFEST_JSON,
            )
            .await
        }
        ("GET", "/sw.js") if state.config.serve_pwa => {
            write_http_static(sock, 200, "application/javascript; charset=utf-8", PWA_SW_JS).await
        }
        ("GET", "/api/remote/health") => {
            let sessions = state.list_all_sessions().await.len();
            let devices = state.pairing.list_devices().len();
            let payload = serde_json::json!({
                "ok": true,
                "protocol_version": crate::protocol::PROTOCOL_VERSION,
                "sessions": sessions,
                "paired_devices": devices,
            });
            write_http_json(sock, 200, &payload.to_string()).await
        }
        ("POST", "/api/remote/pair/claim") => {
            let Ok(req) = serde_json::from_slice::<ClaimRequest>(&body) else {
                return write_http_json(sock, 400, r#"{"error":"invalid_json"}"#).await;
            };
            match state
                .pairing
                .claim_pairing(&req.pair_id, req.device_name, req.requested_role)
            {
                Ok((poll_secret, confirm_code)) => {
                    let payload = serde_json::json!({
                        "pair_id": req.pair_id,
                        "poll_secret": poll_secret,
                        "confirm_code": confirm_code,
                    });
                    write_http_json(sock, 200, &payload.to_string()).await
                }
                Err(err) => {
                    let payload = serde_json::json!({ "error": err.to_string() });
                    write_http_json(sock, 400, &payload.to_string()).await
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
        _ => write_http_json(sock, 404, r#"{"error":"not_found"}"#).await,
    }
}

fn ws_err_resp(status: StatusCode, msg: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| {
            tokio_tungstenite::tungstenite::http::Response::new(Some(msg.to_owned()))
        })
}

#[allow(clippy::result_large_err)]
async fn handle_browser_ws(
    state: Arc<RemoteHubState>,
    stream: TcpStream,
    _first_line: &str,
) -> DaemonResult<()> {
    let state_cb = Arc::clone(&state);
    let mut auth_info: Option<(String, DeviceRole, String)> = None;
    let auth_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let auth_slot_cb = Arc::clone(&auth_slot);

    let ws_stream = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        if !state_cb.is_origin_allowed(origin, host) {
            return Err(ws_err_resp(StatusCode::FORBIDDEN, "origin not allowed"));
        }

        let uri = req.uri();
        let path = uri.path();
        let query = uri.query().unwrap_or("");
        let Some(rest) = path.strip_prefix("/api/remote/sessions/") else {
            return Err(ws_err_resp(StatusCode::NOT_FOUND, "unknown websocket path"));
        };
        let Some(session_id) = rest.strip_suffix("/ws") else {
            return Err(ws_err_resp(StatusCode::NOT_FOUND, "unknown websocket path"));
        };
        if session_id.is_empty() || session_id.contains('/') {
            return Err(ws_err_resp(StatusCode::BAD_REQUEST, "invalid session id"));
        }

        let Some(ticket) = extract_query_param(query, "ticket") else {
            return Err(ws_err_resp(StatusCode::UNAUTHORIZED, "missing ws ticket"));
        };
        let Some((device_id, role)) = state_cb.pairing.consume_ws_ticket(&ticket) else {
            return Err(ws_err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid, expired, or already-used ws ticket",
            ));
        };
        if let Ok(mut guard) = auth_slot_cb.lock() {
            *guard = Some((device_id, role, session_id.to_owned()));
        }
        Ok(resp)
    })
    .await
    .map_err(|e| DaemonError::Unauthorized(format!("remote hub WS handshake rejected: {e}")))?;

    if let Ok(mut guard) = auth_slot.lock() {
        auth_info = guard.take();
    }
    let Some((device_id, role, session_id)) = auth_info else {
        return Err(DaemonError::Unauthorized("missing ws auth context".to_owned()));
    };

    let Some(target) = state.resolve_session_target(&session_id).await else {
        let (mut sink, _) = ws_stream.split();
        let err_frame = encode_server_frame_inline(
            &ServerFrame::Error {
                code: "session_not_found".to_owned(),
                message: format!("session '{session_id}' not found"),
            },
            state.redactor.as_ref(),
        )?;
        let _ = sink.send(Message::Text(err_frame.into())).await;
        let _ = sink.close().await;
        return Ok(());
    };

    let mut revoke_rx = state.revoke_tx.subscribe();
    let pairing = Arc::clone(&state.pairing);
    let dev_id_check = device_id.clone();

    match target {
        HubSessionTarget::InProcess(host) => {
            let (sink, stream) = ws_stream.split();
            let shared_sink = Arc::new(tokio::sync::Mutex::new(sink));
            let reader = RbacWsFrameReader {
                stream,
                sink: Arc::clone(&shared_sink),
                redactor: Arc::clone(&state.redactor),
                role,
                revoke_rx: revoke_rx.clone(),
                pairing,
                device_id: dev_id_check,
            };
            let writer = RbacWsFrameWriter { sink: shared_sink };
            serve_frame_session(host, reader, writer).await
        }
        HubSessionTarget::ExternalIpc(endpoint) => {
            let ipc = connect_raw_ipc(&endpoint).await?;
            let (ipc_rd, mut ipc_wr) = tokio::io::split(ipc);
            let mut ipc_lines = BufReader::new(ipc_rd).lines();
            let (mut ws_sink, mut ws_stream) = ws_stream.split();
            let redactor = Arc::clone(&state.redactor);

            loop {
                tokio::select! {
                    changed = revoke_rx.changed() => {
                        if changed.is_err() || !is_device_still_active(&pairing, &dev_id_check) {
                            let _ = ws_sink.close().await;
                            break;
                        }
                    }
                    maybe_line = ipc_lines.next_line() => {
                        match maybe_line {
                            Ok(Some(line)) => {
                                let scrubbed = redactor.redact_text(&line);
                                if ws_sink.send(Message::Text(scrubbed.into())).await.is_err() {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                    maybe_msg = ws_stream.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(text))) => {
                                let Ok(frame) = decode_client_frame(text.as_str()) else {
                                    continue;
                                };
                                if let Err(reason) = enforce_client_frame_rbac(&frame, role) {
                                    let err = encode_server_frame_inline(
                                        &ServerFrame::Error {
                                            code: "forbidden".to_owned(),
                                            message: reason,
                                        },
                                        redactor.as_ref(),
                                    )?;
                                    let _ = ws_sink.send(Message::Text(err.into())).await;
                                    continue;
                                }
                                let encoded = encode_client_frame(&frame)?;
                                if ipc_wr.write_all(encoded.as_bytes()).await.is_err()
                                    || ipc_wr.flush().await.is_err()
                                {
                                    break;
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

fn is_device_still_active(pairing: &RemotePairingStore, device_id: &str) -> bool {
    pairing
        .list_devices()
        .iter()
        .any(|d| d.device_id == device_id && !d.revoked)
}

fn enforce_client_frame_rbac(frame: &ClientFrame, role: DeviceRole) -> Result<(), String> {
    match frame {
        ClientFrame::Hello { .. } | ClientFrame::Detach | ClientFrame::Ping { .. } => Ok(()),
        ClientFrame::FollowUp { .. }
        | ClientFrame::Steer { .. }
        | ClientFrame::HitlDecision { .. }
        | ClientFrame::CancelCurrentTurn { .. }
        | ClientFrame::Rewind { .. }
        | ClientFrame::Compact { .. } => {
            if role.can_interact() {
                Ok(())
            } else {
                Err(format!(
                    "device role '{}' is read-only; mutation frames require operator or admin role",
                    role.as_str()
                ))
            }
        }
        ClientFrame::ShutdownDaemon => {
            if role.can_admin() {
                Ok(())
            } else {
                Err(format!(
                    "device role '{}' cannot shut down daemon (admin role required)",
                    role.as_str()
                ))
            }
        }
    }
}

type SharedWsSink =
    Arc<tokio::sync::Mutex<futures::stream::SplitSink<tokio_tungstenite::WebSocketStream<TcpStream>, Message>>>;

struct RbacWsFrameReader {
    stream: futures::stream::SplitStream<tokio_tungstenite::WebSocketStream<TcpStream>>,
    sink: SharedWsSink,
    redactor: Arc<dyn OutboundRedactor>,
    role: DeviceRole,
    revoke_rx: watch::Receiver<u64>,
    pairing: Arc<RemotePairingStore>,
    device_id: String,
}

#[async_trait::async_trait]
impl FrameReader for RbacWsFrameReader {
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>> {
        loop {
            tokio::select! {
                changed = self.revoke_rx.changed() => {
                    if changed.is_err() || !is_device_still_active(&self.pairing, &self.device_id) {
                        let _ = self.sink.lock().await.close().await;
                        return Ok(None);
                    }
                }
                item = self.stream.next() => {
                    let Some(res) = item else { return Ok(None) };
                    let msg = res.map_err(|e| DaemonError::Protocol(format!("remote hub ws read: {e}")))?;
                    match msg {
                        Message::Text(text) => {
                            if text.len() > MAX_FRAME_BYTES {
                                return Err(DaemonError::Protocol("frame exceeds max size".to_owned()));
                            }
                            let frame = decode_client_frame(text.as_str())?;
                            if let Err(reason) = enforce_client_frame_rbac(&frame, self.role) {
                                let err_frame = ServerFrame::Error {
                                    code: "forbidden".to_owned(),
                                    message: reason,
                                };
                                let err_json = encode_server_frame_inline(&err_frame, self.redactor.as_ref())?;
                                let _ = self.sink.lock().await.send(Message::Text(err_json.into())).await;
                                continue;
                            }
                            return Ok(Some(frame));
                        }
                        Message::Close(_) => return Ok(None),
                        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                        Message::Binary(_) => {
                            return Err(DaemonError::Protocol("binary frames unsupported".to_owned()));
                        }
                    }
                }
            }
        }
    }
}

struct RbacWsFrameWriter {
    sink: SharedWsSink,
}

#[async_trait::async_trait]
impl FrameWriter for RbacWsFrameWriter {
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()> {
        let json = encode_server_frame_inline(frame, redactor)?;
        self.sink
            .lock()
            .await
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| DaemonError::Protocol(format!("remote hub ws write: {e}")))?;
        Ok(())
    }
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

async fn write_http_json(stream: &mut TcpStream, status: u16, json_body: &str) -> DaemonResult<()> {
    write_http_static(stream, status, "application/json; charset=utf-8", json_body).await
}

async fn write_http_static(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> DaemonResult<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}
