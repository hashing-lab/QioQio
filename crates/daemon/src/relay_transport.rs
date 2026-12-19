//! WebSocket client transport supporting both `ws://` and `wss://` (via `tokio-rustls` +
//! native OS root certificates and the `ring` crypto provider, with zero `unsafe` code).

use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use url::Url;

use crate::error::{DaemonError, DaemonResult};

/// Unified async stream supporting plaintext TCP (`ws://`) and Rustls TLS (`wss://`).
pub enum RelayClientStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for RelayClientStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RelayClientStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub type RelayWsClient = WebSocketStream<RelayClientStream>;

static TLS_CLIENT_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

fn shared_tls_client_config() -> DaemonResult<Arc<rustls::ClientConfig>> {
    if let Some(cfg) = TLS_CLIENT_CONFIG.get() {
        return Ok(Arc::clone(cfg));
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err(DaemonError::Protocol(
            "no native OS TLS root certificates found for wss:// connection".to_owned(),
        ));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| DaemonError::Protocol(format!("rustls protocol versions failed: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let arc = Arc::new(config);
    Ok(Arc::clone(TLS_CLIENT_CONFIG.get_or_init(|| arc)))
}

/// Normalizes a user-provided Relay base URL (`https://...`, `http://...`, `wss://...`, `ws://...`)
/// into a WebSocket base URL (`wss://...` or `ws://...`) with no trailing slash.
pub fn normalize_relay_ws_base(raw: &str) -> DaemonResult<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(DaemonError::InvalidTarget("relay URL must not be empty".to_owned()));
    }
    let converted = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_owned()
    } else {
        return Err(DaemonError::InvalidTarget(format!(
            "relay URL must start with https://, http://, wss://, or ws:// (got '{trimmed}')"
        )));
    };
    let parsed = Url::parse(&converted)
        .map_err(|e| DaemonError::InvalidTarget(format!("invalid relay URL '{trimmed}': {e}")))?;
    if parsed.host_str().is_none() {
        return Err(DaemonError::InvalidTarget(
            "relay URL is missing host".to_owned(),
        ));
    }
    Ok(converted)
}

/// Converts a Relay URL into its public HTTPS/HTTP base URL for QR pairing links.
pub fn normalize_relay_http_base(raw: &str) -> DaemonResult<String> {
    let ws = normalize_relay_ws_base(raw)?;
    if let Some(rest) = ws.strip_prefix("wss://") {
        Ok(format!("https://{rest}"))
    } else if let Some(rest) = ws.strip_prefix("ws://") {
        Ok(format!("http://{rest}"))
    } else {
        Ok(ws)
    }
}

/// Connects to a `ws://` or `wss://` WebSocket URL using `tokio-rustls` when TLS is required.
pub async fn connect_ws_auto_tls(ws_url: &str) -> DaemonResult<RelayWsClient> {
    let parsed = Url::parse(ws_url)
        .map_err(|e| DaemonError::InvalidTarget(format!("invalid websocket URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| DaemonError::InvalidTarget("websocket URL missing host".to_owned()))?
        .to_owned();
    let is_tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => {
            return Err(DaemonError::InvalidTarget(format!(
                "unsupported websocket scheme '{other}'"
            )));
        }
    };
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| DaemonError::InvalidTarget("websocket URL missing port".to_owned()))?;
    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|e| DaemonError::Protocol(format!("relay TCP connect ({host}:{port}) failed: {e}")))?;
    let _ = tcp.set_nodelay(true);

    let stream = if is_tls {
        let tls_cfg = shared_tls_client_config()?;
        let connector = TlsConnector::from(tls_cfg);
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| DaemonError::InvalidTarget(format!("invalid TLS SNI host '{host}'")))?;
        let tls_stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| DaemonError::Protocol(format!("relay TLS handshake failed: {e}")))?;
        RelayClientStream::Tls(Box::new(tls_stream))
    } else {
        RelayClientStream::Plain(tcp)
    };

    let req = ws_url
        .into_client_request()
        .map_err(|e| DaemonError::InvalidTarget(format!("invalid websocket request: {e}")))?;
    let (ws, _) = tokio_tungstenite::client_async(req, stream)
        .await
        .map_err(|e| DaemonError::Protocol(format!("relay WS handshake failed: {e}")))?;
    Ok(ws)
}
