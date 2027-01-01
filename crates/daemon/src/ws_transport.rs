use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_hdr_async, connect_async};

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    MAX_FRAME_BYTES, OutboundRedactor, constant_time_eq, decode_client_frame,
    encode_server_frame_inline,
};
use crate::server::{DaemonSessionHost, FrameReader, FrameWriter, serve_frame_session};

/// Minimum required length for high-entropy Bearer tokens on non-loopback WebSocket listeners.
pub const MIN_REMOTE_TOKEN_LEN: usize = 32;

/// Minimum distinct character count for high-entropy Bearer tokens on non-loopback listeners.
pub const MIN_REMOTE_TOKEN_UNIQUE_CHARS: usize = 8;

/// Configuration for the authenticated WebSocket daemon transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsServerConfig {
    pub bind_addr: SocketAddr,
    pub auth_token: Option<String>,
    pub max_failed_handshakes: u32,
    pub rate_limit_window: Duration,
    pub max_frame_bytes: usize,
}

impl WsServerConfig {
    /// Creates a loopback WebSocket server configuration (`127.0.0.1:<port>`).
    pub fn loopback(port: u16, auth_token: Option<String>) -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            auth_token,
            max_failed_handshakes: 5,
            rate_limit_window: Duration::from_secs(60),
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    /// Creates a remote/non-loopback WebSocket server configuration requiring a >=32-char token.
    pub fn remote(bind_addr: SocketAddr, auth_token: impl Into<String>) -> Self {
        Self {
            bind_addr,
            auth_token: Some(auth_token.into()),
            max_failed_handshakes: 5,
            rate_limit_window: Duration::from_secs(60),
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }
}

/// Fail-Closed security validator for WebSocket listener binding.
///
/// Any non-loopback bind address (`0.0.0.0`, LAN IP, Tailscale IP, etc.) MUST configure a Bearer
/// token of at least 32 characters with at least 8 distinct characters; otherwise startup fails.
pub fn validate_ws_bind_security(config: &WsServerConfig) -> DaemonResult<()> {
    if let Some(token) = &config.auth_token
        && (token.trim().is_empty() || token.trim() != token.as_str())
    {
        return Err(DaemonError::InsecureConfig(
            "WebSocket auth token must not be empty or whitespace-padded".to_owned(),
        ));
    }

    if !config.bind_addr.ip().is_loopback() {
        let token = config.auth_token.as_deref().ok_or_else(|| {
            DaemonError::InsecureConfig(format!(
                "refusing to bind non-loopback WebSocket '{}' without a high-entropy Bearer token (>= {MIN_REMOTE_TOKEN_LEN} chars)",
                config.bind_addr
            ))
        })?;

        if token.len() < MIN_REMOTE_TOKEN_LEN {
            return Err(DaemonError::InsecureConfig(format!(
                "refusing to bind non-loopback WebSocket '{}': auth token length {} is below required {MIN_REMOTE_TOKEN_LEN} characters",
                config.bind_addr,
                token.len()
            )));
        }

        let unique_chars: HashSet<char> = token.chars().collect();
        if unique_chars.len() < MIN_REMOTE_TOKEN_UNIQUE_CHARS {
            return Err(DaemonError::InsecureConfig(format!(
                "refusing to bind non-loopback WebSocket '{}': auth token entropy too low ({} unique chars, need >= {MIN_REMOTE_TOKEN_UNIQUE_CHARS})",
                config.bind_addr,
                unique_chars.len()
            )));
        }
    }

    Ok(())
}

struct HandshakeRateLimiter {
    max_failures: u32,
    window: Duration,
    failures: StdMutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl HandshakeRateLimiter {
    fn new(max_failures: u32, window: Duration) -> Self {
        Self {
            max_failures: max_failures.max(1),
            window,
            failures: StdMutex::new(HashMap::new()),
        }
    }

    fn is_blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let Ok(mut guard) = self.failures.lock() else {
            return true;
        };
        let Some(queue) = guard.get_mut(&ip) else {
            return false;
        };
        while let Some(front) = queue.front() {
            if now.duration_since(*front) >= self.window {
                queue.pop_front();
            } else {
                break;
            }
        }
        queue.len() >= self.max_failures as usize
    }

    fn record_failure(&self, ip: IpAddr, now: Instant) {
        if let Ok(mut guard) = self.failures.lock() {
            let queue = guard.entry(ip).or_default();
            while let Some(front) = queue.front() {
                if now.duration_since(*front) >= self.window {
                    queue.pop_front();
                } else {
                    break;
                }
            }
            queue.push_back(now);
        }
    }
}

/// WebSocket reader adapter decoding UTF-8 JSON text messages into [`crate::protocol::ClientFrame`].
pub struct WsFrameReader {
    stream: SplitStream<WebSocketStream<TcpStream>>,
    max_bytes: usize,
}

#[async_trait]
impl FrameReader for WsFrameReader {
    async fn recv_frame(&mut self) -> DaemonResult<Option<crate::protocol::ClientFrame>> {
        while let Some(item) = self.stream.next().await {
            let msg = item.map_err(|e| DaemonError::Protocol(format!("websocket read: {e}")))?;
            match msg {
                Message::Text(text) => {
                    if text.len() > self.max_bytes {
                        return Err(DaemonError::Protocol(format!(
                            "WebSocket frame exceeds max size of {} bytes",
                            self.max_bytes
                        )));
                    }
                    return Ok(Some(decode_client_frame(text.as_str())?));
                }
                Message::Close(_) => return Ok(None),
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Binary(_) => {
                    return Err(DaemonError::Protocol(
                        "binary WebSocket frames are unsupported; send UTF-8 NDJSON text"
                            .to_owned(),
                    ));
                }
                Message::Frame(_) => continue,
            }
        }
        Ok(None)
    }
}

/// WebSocket writer adapter sending redacted compact JSON text frames.
pub struct WsFrameWriter {
    sink: SplitSink<WebSocketStream<TcpStream>, Message>,
}

#[async_trait]
impl FrameWriter for WsFrameWriter {
    async fn send_frame(
        &mut self,
        frame: &crate::protocol::ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()> {
        let json = encode_server_frame_inline(frame, redactor)?;
        self.sink
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| DaemonError::Protocol(format!("websocket write: {e}")))?;
        Ok(())
    }
}

/// Bound WebSocket daemon listener enforcing Bearer authentication and failed-handshake rate limits.
pub struct WsServerListener {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: WsServerConfig,
    rate_limiter: Arc<HandshakeRateLimiter>,
}

impl WsServerListener {
    /// Validates Fail-Closed security rules and binds the TCP listener for WebSocket upgrades.
    pub async fn bind(config: WsServerConfig) -> DaemonResult<Self> {
        validate_ws_bind_security(&config)?;
        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let rate_limiter = Arc::new(HandshakeRateLimiter::new(
            config.max_failed_handshakes,
            config.rate_limit_window,
        ));
        Ok(Self {
            listener,
            local_addr,
            config,
            rate_limiter,
        })
    }

    /// Returns the actual bound socket address (useful when binding port `0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serves WebSocket clients until `host` triggers shutdown.
    pub async fn serve(self, host: Arc<DaemonSessionHost>) -> DaemonResult<()> {
        let mut shutdown_rx = host.subscribe_shutdown();
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    let conn_host = Arc::clone(&host);
                    let expected_token = self.config.auth_token.clone();
                    let rate_limiter = Arc::clone(&self.rate_limiter);
                    let max_bytes = self.config.max_frame_bytes;
                    tokio::spawn(async move {
                        if let Err(err) = handle_ws_connection(
                            conn_host,
                            stream,
                            peer_addr,
                            expected_token,
                            rate_limiter,
                            max_bytes,
                        )
                        .await
                        {
                            tracing::debug!(peer = %peer_addr, error = %err, "websocket client closed");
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

fn error_response(status: StatusCode, msg: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| tokio_tungstenite::tungstenite::http::Response::new(Some(msg.to_owned())))
}

#[allow(clippy::result_large_err)]
async fn handle_ws_connection(
    host: Arc<DaemonSessionHost>,
    stream: TcpStream,
    peer_addr: SocketAddr,
    expected_token: Option<String>,
    rate_limiter: Arc<HandshakeRateLimiter>,
    max_bytes: usize,
) -> DaemonResult<()> {
    let peer_ip = peer_addr.ip();
    let ws_stream = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let now = Instant::now();
        if rate_limiter.is_blocked(peer_ip, now) {
            return Err(error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed handshakes",
            ));
        }

        if let Some(expected) = expected_token.as_deref() {
            let provided = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
            match provided {
                Some(tok) if constant_time_eq(expected.as_bytes(), tok.as_bytes()) => {}
                _ => {
                    rate_limiter.record_failure(peer_ip, now);
                    return Err(error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid or missing bearer token",
                    ));
                }
            }
        } else if let Some(origin) = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            // Block cross-site browser pages from opening an unauthenticated loopback WebSocket (CSWSH).
            let lower = origin.trim().to_ascii_lowercase();
            let is_loopback_origin = lower.starts_with("http://127.0.0.1")
                || lower.starts_with("http://localhost")
                || lower.starts_with("http://[::1]")
                || lower.starts_with("https://127.0.0.1")
                || lower.starts_with("https://localhost");
            if !is_loopback_origin {
                return Err(error_response(
                    StatusCode::FORBIDDEN,
                    "cross-origin unauthenticated websocket rejected",
                ));
            }
        }

        Ok(resp)
    })
    .await
    .map_err(|e| DaemonError::Unauthorized(format!("websocket handshake rejected: {e}")))?;

    let (sink, stream) = ws_stream.split();
    let reader = WsFrameReader { stream, max_bytes };
    let writer = WsFrameWriter { sink };
    serve_frame_session(host, reader, writer).await
}

/// Connects a WebSocket client to a daemon `ws://` or `wss://` URL with optional Bearer token.
pub async fn connect_ws(
    url: &str,
    bearer_token: Option<&str>,
) -> DaemonResult<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let mut request = url
        .into_client_request()
        .map_err(|e| DaemonError::InvalidTarget(format!("invalid websocket URL '{url}': {e}")))?;

    if let Some(token) = bearer_token {
        let header_val = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| DaemonError::InvalidTarget(format!("invalid bearer token header: {e}")))?;
        request.headers_mut().insert(header::AUTHORIZATION, header_val);
    }

    match connect_async(request).await {
        Ok((ws, _)) => Ok(ws),
        Err(WsError::Http(resp)) if resp.status() == StatusCode::UNAUTHORIZED => {
            Err(DaemonError::Unauthorized(
                "websocket server rejected bearer token (401)".to_owned(),
            ))
        }
        Err(WsError::Http(resp)) if resp.status() == StatusCode::TOO_MANY_REQUESTS => {
            Err(DaemonError::RateLimited(
                "websocket handshake rate-limited (429)".to_owned(),
            ))
        }
        Err(err) => Err(DaemonError::Protocol(format!("websocket connect failed: {err}"))),
    }
}
