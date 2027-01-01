//! Stateless Zero-Knowledge E2EE WebSocket Relay (`qioqio-relay`) and encrypted peer bridge.
//!
//! Supports:
//! - Optional single-port static PWA shell hosting (`GET /`, `/app.js`, `/e2ee.js`,
//!   `/manifest.webmanifest`, `/sw.js`, `/api/relay/health`) with zero user data or secrets.
//! - Relay v2 multi-device unicast routing (`/relay/v2/<host_id>?role=host|client`) with
//!   `SHA-256(host_secret)` host ownership lock, bounded per-peer queues, and ping keepalive.
//! - Legacy Relay v1 (`/relay/<room_id>?role=host|client`) retained for backwards compatibility.
//!
//! Security property:
//! - The Relay forwards opaque JSON frames (`E2eeEnvelope` / public-key handshake) without ever
//!   possessing X25519 private keys, bootstrap secrets, device tokens, or AES-256-GCM keys.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, watch};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::e2ee::{E2eeChannel, E2eeEnvelope, E2eeRole};
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{MAX_FRAME_BYTES, constant_time_eq};
use crate::relay_transport::{RelayWsClient, connect_ws_auto_tls};
use crate::remote_hub::static_web::{
    resolve_web_dist_dir, serve_static_asset_or_404, write_http_json,
};
use crate::remote_protocol::sha256_hex;
use crate::turn_creds::{IceServerConfig, TurnRestConfig};

const RELAY_CHANNEL_CAPACITY: usize = 256;

/// Configuration for [`RelayServer`].
#[derive(Clone, Debug)]
pub struct RelayServerConfig {
    /// Serve the static PWA/SPA companion shell on plain HTTP `GET`/`HEAD` requests.
    pub serve_pwa: bool,
    /// Optional runtime static SPA bundle directory (`--web-dist` / `$QIOQIO_WEB_DIST`).
    pub web_dist_dir: Option<PathBuf>,
    /// Maximum concurrent Relay v2 rooms.
    pub max_rooms: usize,
    /// Maximum concurrent client peers per host room.
    pub max_clients_per_room: usize,
    /// Periodic WebSocket ping interval for NAT/mobile keepalive.
    pub ping_interval: Duration,
    /// Optional ephemeral `coturn` TURN REST configuration for WebRTC NAT hole-punching.
    pub turn_config: Option<TurnRestConfig>,
}

impl Default for RelayServerConfig {
    fn default() -> Self {
        Self {
            serve_pwa: true,
            web_dist_dir: None,
            max_rooms: 512,
            max_clients_per_room: 16,
            ping_interval: Duration::from_secs(25),
            turn_config: None,
        }
    }
}

impl RelayServerConfig {
    fn mint_ice_servers(&self, peer_tag: &str) -> Vec<IceServerConfig> {
        self.turn_config
            .as_ref()
            .map(|cfg| cfg.mint_ice_servers(peer_tag))
            .unwrap_or_default()
    }
}

/// Wire framing on `/relay/v2/<host_id>` (Relay inspects only `relay` + `peer_id`; `payload` is opaque).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "relay", rename_all = "snake_case")]
pub enum RelayV2Wire {
    /// Opaque payload routed between host and one specific client `peer_id`.
    Forward {
        #[serde(default)]
        peer_id: String,
        payload: Value,
    },
    /// Host -> Relay: force-disconnect one client `peer_id` (e.g., on device revocation).
    Kick { peer_id: String },
    /// Relay -> Host: a client peer connected to this host's room.
    PeerJoined {
        peer_id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ice_servers: Vec<IceServerConfig>,
    },
    /// Relay -> Host: a client peer disconnected from this host's room.
    PeerLeft { peer_id: String },
    /// Relay -> Client: the target host is online and ready for E2EE handshake.
    HostOnline {
        host_id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ice_servers: Vec<IceServerConfig>,
    },
    /// Relay -> Client: the target host is currently disconnected.
    HostOffline { host_id: String },
    /// Relay -> Peer: framing or routing error notice.
    Error { code: String, message: String },
}

#[derive(Default)]
struct RelayRoomV1 {
    host: Option<mpsc::Sender<String>>,
    clients: Vec<(u64, mpsc::Sender<String>)>,
}

struct ClientSlotV2 {
    conn_id: u64,
    tx: mpsc::Sender<String>,
    kick_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct RelayRoomV2 {
    host_secret_sha256: Option<String>,
    host_conn_id: u64,
    host: Option<mpsc::Sender<String>>,
    clients: HashMap<String, ClientSlotV2>,
}

#[derive(Default)]
struct RelayRegistry {
    v1_rooms: HashMap<String, RelayRoomV1>,
    v2_rooms: HashMap<String, RelayRoomV2>,
}

/// Stateless zero-knowledge WebSocket Relay (v1 + v2 unicast + optional static PWA shell).
pub struct RelayServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: RelayServerConfig,
    registry: Arc<Mutex<RelayRegistry>>,
    next_conn_id: Arc<std::sync::atomic::AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
}

impl RelayServer {
    pub async fn bind(addr: SocketAddr) -> DaemonResult<Self> {
        Self::bind_with_config(addr, RelayServerConfig::default()).await
    }

    pub async fn bind_with_config(addr: SocketAddr, config: RelayServerConfig) -> DaemonResult<Self> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            listener,
            local_addr,
            config,
            registry: Arc::new(Mutex::new(RelayRegistry::default())),
            next_conn_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            shutdown_tx,
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn shutdown_handle(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    /// Runs the zero-knowledge relay + optional static PWA HTTP server until shutdown.
    pub async fn serve(self) -> DaemonResult<()> {
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let resolved_web_dist = Arc::new(resolve_web_dist_dir(self.config.web_dist_dir.as_deref()));
        let cfg = Arc::new(self.config);
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted?;
                    let registry = Arc::clone(&self.registry);
                    let next_id = Arc::clone(&self.next_conn_id);
                    let cfg_clone = Arc::clone(&cfg);
                    let dist_clone = Arc::clone(&resolved_web_dist);
                    tokio::spawn(async move {
                        let _ = handle_incoming_tcp(registry, next_id, cfg_clone, dist_clone, stream).await;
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

async fn handle_incoming_tcp(
    registry: Arc<Mutex<RelayRegistry>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    config: Arc<RelayServerConfig>,
    resolved_web_dist: Arc<Option<PathBuf>>,
    stream: TcpStream,
) -> DaemonResult<()> {
    let mut peek_buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut peek_buf))
        .await
        .map_err(|_| DaemonError::Timeout("relay peek timed out".to_owned()))??;
    if n == 0 {
        return Ok(());
    }
    let preview = String::from_utf8_lossy(&peek_buf[..n]);
    let is_ws = preview.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("upgrade:") && lower.contains("websocket")
    });
    if is_ws {
        handle_relay_ws(registry, next_id, config, stream).await
    } else {
        handle_relay_http(registry, config, resolved_web_dist, stream).await
    }
}

async fn handle_relay_http(
    registry: Arc<Mutex<RelayRegistry>>,
    config: Arc<RelayServerConfig>,
    resolved_web_dist: Arc<Option<PathBuf>>,
    mut stream: TcpStream,
) -> DaemonResult<()> {
    let mut reader = BufReader::new(&mut stream).take(16 * 1024);
    let mut req_line = String::new();
    let head_res = tokio::time::timeout(Duration::from_secs(10), async {
        if reader.read_line(&mut req_line).await? == 0 {
            return Ok(false);
        }
        let mut header_lines = 0usize;
        loop {
            header_lines += 1;
            if header_lines > 64 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "too many HTTP headers",
                ));
            }
            let mut h = String::new();
            let bytes = reader.read_line(&mut h).await?;
            if bytes == 0 || h == "\r\n" || h == "\n" {
                break;
            }
        }
        Ok::<bool, std::io::Error>(true)
    })
    .await;
    let sock = reader.into_inner().into_inner();
    match head_res {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Ok(()),
        Ok(Err(_)) => return write_http_json(sock, 431, r#"{"error":"headers_too_large"}"#).await,
        Err(_) => return Ok(()),
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http_json(sock, 400, r#"{"error":"bad_request"}"#).await;
    }
    let method = parts[0];
    let path = parts[1].split('?').next().unwrap_or(parts[1]);
    if method != "GET" && method != "HEAD" {
        return write_http_json(sock, 405, r#"{"error":"method_not_allowed"}"#).await;
    }

    if path == "/api/relay/health" {
        let guard = registry.lock().await;
        let active_hosts = guard.v2_rooms.values().filter(|r| r.host.is_some()).count();
        let active_clients: usize = guard.v2_rooms.values().map(|r| r.clients.len()).sum();
        let payload = serde_json::json!({
            "ok": true,
            "mode": "relay",
            "protocol": "relay-v2",
            "serve_pwa": config.serve_pwa,
            "turn_enabled": config.turn_config.is_some(),
            "active_hosts": active_hosts,
            "active_clients": active_clients,
        });
        return write_http_json(sock, 200, &payload.to_string()).await;
    }

    serve_static_asset_or_404(
        sock,
        method,
        path,
        config.serve_pwa,
        resolved_web_dist.as_deref(),
    )
    .await
}

fn relay_err(status: StatusCode, msg: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| {
            tokio_tungstenite::tungstenite::http::Response::new(Some(msg.to_owned()))
        })
}

fn valid_id(raw: &str, max_len: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_len
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

enum ParsedRoute {
    V1 {
        room_id: String,
        role: E2eeRole,
    },
    V2Host {
        host_id: String,
        host_secret_sha256: String,
    },
    V2Client {
        host_id: String,
        peer_id: String,
    },
}

#[allow(clippy::result_large_err)]
async fn handle_relay_ws(
    registry: Arc<Mutex<RelayRegistry>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    config: Arc<RelayServerConfig>,
    stream: TcpStream,
) -> DaemonResult<()> {
    let route_slot = Arc::new(std::sync::Mutex::new(None::<ParsedRoute>));
    let route_cb = Arc::clone(&route_slot);

    let ws = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let path = req.uri().path();
        let query = req.uri().query().unwrap_or("");
        let parsed = if let Some(host_id) = path.strip_prefix("/relay/v2/") {
            if !valid_id(host_id, 128) {
                return Err(relay_err(StatusCode::BAD_REQUEST, "invalid host_id"));
            }
            match query_param(query, "role").unwrap_or("") {
                "host" => {
                    let secret = query_param(query, "host_secret").unwrap_or("");
                    if secret.len() < 16 || secret.len() > 256 {
                        return Err(relay_err(
                            StatusCode::UNAUTHORIZED,
                            "host_secret required (16..=256 chars)",
                        ));
                    }
                    ParsedRoute::V2Host {
                        host_id: host_id.to_owned(),
                        host_secret_sha256: sha256_hex(secret.as_bytes()),
                    }
                }
                "client" => {
                    let peer_id = query_param(query, "peer_id").unwrap_or("");
                    if !valid_id(peer_id, 64) {
                        return Err(relay_err(StatusCode::BAD_REQUEST, "valid peer_id required"));
                    }
                    ParsedRoute::V2Client {
                        host_id: host_id.to_owned(),
                        peer_id: peer_id.to_owned(),
                    }
                }
                _ => return Err(relay_err(StatusCode::BAD_REQUEST, "missing role=host|client")),
            }
        } else if let Some(room_id) = path.strip_prefix("/relay/") {
            if !valid_id(room_id, 128) {
                return Err(relay_err(StatusCode::BAD_REQUEST, "invalid room_id"));
            }
            let role = match query_param(query, "role").unwrap_or("") {
                "host" => E2eeRole::Host,
                "client" => E2eeRole::Client,
                _ => return Err(relay_err(StatusCode::BAD_REQUEST, "missing role=host|client")),
            };
            ParsedRoute::V1 {
                room_id: room_id.to_owned(),
                role,
            }
        } else {
            return Err(relay_err(
                StatusCode::NOT_FOUND,
                "expected /relay/v2/<host_id> or /relay/<room_id>",
            ));
        };
        if let Ok(mut guard) = route_cb.lock() {
            *guard = Some(parsed);
        }
        Ok(resp)
    })
    .await
    .map_err(|e| DaemonError::Protocol(format!("relay handshake failed: {e}")))?;

    let Some(route) = route_slot.lock().ok().and_then(|mut g| g.take()) else {
        return Ok(());
    };
    let conn_id = next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    match route {
        ParsedRoute::V1 { room_id, role } => {
            serve_v1_socket(registry, config.max_rooms, conn_id, room_id, role, ws).await
        }
        ParsedRoute::V2Host {
            host_id,
            host_secret_sha256,
        } => {
            serve_v2_host(registry, config, conn_id, host_id, host_secret_sha256, ws).await
        }
        ParsedRoute::V2Client { host_id, peer_id } => {
            serve_v2_client(registry, config, conn_id, host_id, peer_id, ws).await
        }
    }
}

async fn serve_v1_socket(
    registry: Arc<Mutex<RelayRegistry>>,
    max_rooms: usize,
    conn_id: u64,
    room_id: String,
    role: E2eeRole,
    ws: tokio_tungstenite::WebSocketStream<TcpStream>,
) -> DaemonResult<()> {
    let (tx, mut rx) = mpsc::channel::<String>(RELAY_CHANNEL_CAPACITY);
    let capacity_exceeded = {
        let mut guard = registry.lock().await;
        if !guard.v1_rooms.contains_key(&room_id) && guard.v1_rooms.len() >= max_rooms {
            true
        } else {
            let room = guard.v1_rooms.entry(room_id.clone()).or_default();
            match role {
                E2eeRole::Host => room.host = Some(tx),
                E2eeRole::Client => room.clients.push((conn_id, tx)),
            }
            false
        }
    };
    if capacity_exceeded {
        let mut ws = ws;
        let _ = ws.close(None).await;
        return Ok(());
    }

    let (mut sink, mut stream) = ws.split();
    let writer_task = tokio::spawn(async move {
        while let Some(payload) = rx.recv().await {
            if sink.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(text) => {
                if text.len() > MAX_FRAME_BYTES {
                    break;
                }
                if serde_json::from_str::<E2eeEnvelope>(text.as_str()).is_err() {
                    continue;
                }
                let guard = registry.lock().await;
                if let Some(room) = guard.v1_rooms.get(&room_id) {
                    match role {
                        E2eeRole::Host => {
                            for (_, c_tx) in &room.clients {
                                let _ = c_tx.try_send(text.to_string());
                            }
                        }
                        E2eeRole::Client => {
                            if let Some(h_tx) = &room.host {
                                let _ = h_tx.try_send(text.to_string());
                            }
                        }
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();
    let mut guard = registry.lock().await;
    if let Some(room) = guard.v1_rooms.get_mut(&room_id) {
        match role {
            E2eeRole::Host => room.host = None,
            E2eeRole::Client => room.clients.retain(|(id, _)| *id != conn_id),
        }
        if room.host.is_none() && room.clients.is_empty() {
            guard.v1_rooms.remove(&room_id);
        }
    }
    Ok(())
}

async fn serve_v2_host(
    registry: Arc<Mutex<RelayRegistry>>,
    config: Arc<RelayServerConfig>,
    conn_id: u64,
    host_id: String,
    host_secret_sha256: String,
    ws: tokio_tungstenite::WebSocketStream<TcpStream>,
) -> DaemonResult<()> {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<String>(RELAY_CHANNEL_CAPACITY);

    let existing_peers: Vec<String>;
    {
        let mut guard = registry.lock().await;
        if !guard.v2_rooms.contains_key(&host_id) && guard.v2_rooms.len() >= config.max_rooms {
            let err = serde_json::to_string(&RelayV2Wire::Error {
                code: "capacity_exceeded".to_owned(),
                message: "relay room limit reached".to_owned(),
            })?;
            let _ = sink.send(Message::Text(err.into())).await;
            let _ = sink.close().await;
            return Ok(());
        }
        let room = guard.v2_rooms.entry(host_id.clone()).or_default();
        if let Some(ref bound_hash) = room.host_secret_sha256
            && !constant_time_eq(bound_hash.as_bytes(), host_secret_sha256.as_bytes())
        {
            let err = serde_json::to_string(&RelayV2Wire::Error {
                code: "host_secret_mismatch".to_owned(),
                message: "another host owns this host_id".to_owned(),
            })?;
            let _ = sink.send(Message::Text(err.into())).await;
            let _ = sink.close().await;
            return Ok(());
        }
        room.host_secret_sha256 = Some(host_secret_sha256);
        room.host_conn_id = conn_id;
        room.host = Some(tx.clone());
        for (client_pid, slot) in &room.clients {
            if let Ok(online_msg) = serde_json::to_string(&RelayV2Wire::HostOnline {
                host_id: host_id.clone(),
                ice_servers: config.mint_ice_servers(client_pid),
            }) {
                let _ = slot.tx.try_send(online_msg);
            }
        }
        existing_peers = room.clients.keys().cloned().collect();
    }

    for peer_id in existing_peers {
        if let Ok(joined) = serde_json::to_string(&RelayV2Wire::PeerJoined {
            ice_servers: config.mint_ice_servers(&format!("host-{peer_id}")),
            peer_id,
        }) {
            let _ = tx.try_send(joined);
        }
    }

    let ping_interval = config.ping_interval;
    let writer_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(ping_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                maybe = rx.recv() => {
                    let Some(payload) = maybe else { break };
                    if sink.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(text) => {
                if text.len() > MAX_FRAME_BYTES {
                    break;
                }
                let Ok(wire) = serde_json::from_str::<RelayV2Wire>(text.as_str()) else {
                    continue;
                };
                match wire {
                    RelayV2Wire::Forward { peer_id, payload } => {
                        let out = serde_json::to_string(&RelayV2Wire::Forward {
                            peer_id: peer_id.clone(),
                            payload,
                        })?;
                        let guard = registry.lock().await;
                        if let Some(room) = guard.v2_rooms.get(&host_id)
                            && let Some(slot) = room.clients.get(&peer_id)
                        {
                            let _ = slot.tx.try_send(out);
                        }
                    }
                    RelayV2Wire::Kick { peer_id } => {
                        let mut guard = registry.lock().await;
                        if let Some(room) = guard.v2_rooms.get_mut(&host_id)
                            && let Some(slot) = room.clients.remove(&peer_id)
                        {
                            let _ = slot.kick_tx.send(true);
                        }
                    }
                    _ => {}
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();
    let mut guard = registry.lock().await;
    if let Some(room) = guard.v2_rooms.get_mut(&host_id)
        && room.host_conn_id == conn_id
    {
        room.host = None;
        if let Ok(offline) = serde_json::to_string(&RelayV2Wire::HostOffline {
            host_id: host_id.clone(),
        }) {
            for slot in room.clients.values() {
                let _ = slot.tx.try_send(offline.clone());
            }
        }
        if room.clients.is_empty() {
            guard.v2_rooms.remove(&host_id);
        }
    }
    Ok(())
}

async fn serve_v2_client(
    registry: Arc<Mutex<RelayRegistry>>,
    config: Arc<RelayServerConfig>,
    conn_id: u64,
    host_id: String,
    peer_id: String,
    ws: tokio_tungstenite::WebSocketStream<TcpStream>,
) -> DaemonResult<()> {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<String>(RELAY_CHANNEL_CAPACITY);
    let (kick_tx, mut kick_rx) = watch::channel(false);

    let host_is_online: bool;
    {
        let mut guard = registry.lock().await;
        if !guard.v2_rooms.contains_key(&host_id) && guard.v2_rooms.len() >= config.max_rooms {
            let err = serde_json::to_string(&RelayV2Wire::Error {
                code: "capacity_exceeded".to_owned(),
                message: "relay room limit reached".to_owned(),
            })?;
            let _ = sink.send(Message::Text(err.into())).await;
            let _ = sink.close().await;
            return Ok(());
        }
        let room = guard.v2_rooms.entry(host_id.clone()).or_default();
        if room.clients.len() >= config.max_clients_per_room && !room.clients.contains_key(&peer_id) {
            let err = serde_json::to_string(&RelayV2Wire::Error {
                code: "room_full".to_owned(),
                message: "too many concurrent devices on this host".to_owned(),
            })?;
            let _ = sink.send(Message::Text(err.into())).await;
            let _ = sink.close().await;
            return Ok(());
        }
        if let Some(prev) = room.clients.insert(
            peer_id.clone(),
            ClientSlotV2 {
                conn_id,
                tx: tx.clone(),
                kick_tx,
            },
        ) {
            let _ = prev.kick_tx.send(true);
        }
        host_is_online = room.host.is_some();
        if let Some(ref h_tx) = room.host
            && let Ok(joined) = serde_json::to_string(&RelayV2Wire::PeerJoined {
                ice_servers: config.mint_ice_servers(&format!("host-{peer_id}")),
                peer_id: peer_id.clone(),
            })
        {
            let _ = h_tx.try_send(joined);
        }
    }

    let initial_notice = if host_is_online {
        RelayV2Wire::HostOnline {
            host_id: host_id.clone(),
            ice_servers: config.mint_ice_servers(&peer_id),
        }
    } else {
        RelayV2Wire::HostOffline {
            host_id: host_id.clone(),
        }
    };
    if let Ok(json) = serde_json::to_string(&initial_notice) {
        let _ = tx.try_send(json);
    }

    let ping_interval = config.ping_interval;
    let mut writer_kick_rx = kick_rx.clone();
    let writer_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(ping_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                changed = writer_kick_rx.changed() => {
                    if changed.is_err() || *writer_kick_rx.borrow() {
                        let _ = sink.close().await;
                        break;
                    }
                }
                maybe = rx.recv() => {
                    let Some(payload) = maybe else { break };
                    if sink.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            changed = kick_rx.changed() => {
                if changed.is_err() || *kick_rx.borrow() {
                    break;
                }
            }
            maybe = stream.next() => {
                let Some(Ok(msg)) = maybe else { break };
                match msg {
                    Message::Text(text) => {
                        if text.len() > MAX_FRAME_BYTES {
                            break;
                        }
                        let Ok(RelayV2Wire::Forward { payload, .. }) =
                            serde_json::from_str::<RelayV2Wire>(text.as_str())
                        else {
                            continue;
                        };
                        // Enforce authenticated `peer_id` from socket so clients cannot spoof peers.
                        let out = serde_json::to_string(&RelayV2Wire::Forward {
                            peer_id: peer_id.clone(),
                            payload,
                        })?;
                        let guard = registry.lock().await;
                        if let Some(room) = guard.v2_rooms.get(&host_id) {
                            if let Some(ref h_tx) = room.host {
                                let _ = h_tx.try_send(out);
                            } else if let Ok(off) = serde_json::to_string(&RelayV2Wire::HostOffline {
                                host_id: host_id.clone(),
                            }) {
                                let _ = tx.try_send(off);
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    writer_task.abort();
    let mut guard = registry.lock().await;
    if let Some(room) = guard.v2_rooms.get_mut(&host_id) {
        let is_current = room
            .clients
            .get(&peer_id)
            .is_some_and(|slot| slot.conn_id == conn_id);
        if is_current {
            room.clients.remove(&peer_id);
            if let Some(ref h_tx) = room.host
                && let Ok(left) = serde_json::to_string(&RelayV2Wire::PeerLeft {
                    peer_id: peer_id.clone(),
                })
            {
                let _ = h_tx.try_send(left);
            }
        }
        if room.host.is_none() && room.clients.is_empty() {
            guard.v2_rooms.remove(&host_id);
        }
    }
    Ok(())
}

/// End-to-end encrypted Relay peer wrapping a WebSocket connection (`ws://` or `wss://`) + [`E2eeChannel`].
pub struct E2eeRelayPeer {
    ws: RelayWsClient,
    channel: E2eeChannel,
}

impl E2eeRelayPeer {
    /// Connects to `ws(s)://<relay>/relay/<room_id>?role=host|client` using a derived [`E2eeChannel`].
    pub async fn connect(
        relay_base_ws: &str,
        room_id: &str,
        role: E2eeRole,
        channel: E2eeChannel,
    ) -> DaemonResult<Self> {
        let role_str = match role {
            E2eeRole::Host => "host",
            E2eeRole::Client => "client",
        };
        let url = format!(
            "{}/relay/{}?role={role_str}",
            relay_base_ws.trim_end_matches('/'),
            room_id
        );
        let ws = connect_ws_auto_tls(&url).await?;
        Ok(Self { ws, channel })
    }

    /// Encrypts `plaintext` with AES-256-GCM and transmits only ciphertext to the Relay.
    pub async fn send_encrypted(&mut self, plaintext: &[u8]) -> DaemonResult<()> {
        let env = self.channel.encrypt(plaintext)?;
        let json = serde_json::to_string(&env)?;
        self.ws
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| DaemonError::Protocol(format!("relay send failed: {e}")))?;
        Ok(())
    }

    /// Receives an opaque [`E2eeEnvelope`] from the Relay and decrypts/authenticates it locally.
    pub async fn recv_decrypted(&mut self) -> DaemonResult<Option<Vec<u8>>> {
        while let Some(item) = self.ws.next().await {
            let msg = item.map_err(|e| DaemonError::Protocol(format!("relay read failed: {e}")))?;
            match msg {
                Message::Text(text) => {
                    let env: E2eeEnvelope = serde_json::from_str(text.as_str())?;
                    return Ok(Some(self.channel.decrypt(&env)?));
                }
                Message::Close(_) => return Ok(None),
                _ => continue,
            }
        }
        Ok(None)
    }

    pub async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }
}
