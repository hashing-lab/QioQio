use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use url::Url;

use qioqio_core::{SessionId, SessionStatus};

use crate::backend::PendingHitlItem;
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::OutboundRedactor;

/// Configuration for optional asynchronous HTTP status/HITL webhook notifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookConfig {
    pub url: String,
    pub bearer_token: Option<String>,
    pub timeout: Duration,
}

impl WebhookConfig {
    /// Creates a new webhook target with a 5-second timeout and no bearer token.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            bearer_token: None,
            timeout: Duration::from_secs(5),
        }
    }

    /// Attaches an optional Bearer authorization header for the webhook endpoint.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Overrides the network connect/request timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// Redacted status summary delivered to configured webhook listeners.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookPayload {
    pub event_type: String,
    pub session_id: SessionId,
    pub status: SessionStatus,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_hitl: Option<PendingHitlItem>,
    pub timestamp: DateTime<Utc>,
}

/// Async non-blocking HTTP/1.1 webhook dispatcher backed by [`OutboundRedactor`].
#[derive(Clone)]
pub struct WebhookDispatcher {
    config: WebhookConfig,
    redactor: Arc<dyn OutboundRedactor>,
}

impl WebhookDispatcher {
    /// Creates a dispatcher pairing a webhook target with an outbound redactor.
    pub fn new(config: WebhookConfig, redactor: Arc<dyn OutboundRedactor>) -> Self {
        Self { config, redactor }
    }

    /// Redacts `payload` and delivers it via HTTP/1.1 POST to the configured local/intranet URL.
    pub async fn send(&self, payload: &WebhookPayload) -> DaemonResult<()> {
        let mut val = serde_json::to_value(payload)?;
        self.redactor.redact_value(&mut val);
        let body = serde_json::to_vec(&val)?;

        let parsed = Url::parse(&self.config.url)
            .map_err(|e| DaemonError::InvalidTarget(format!("invalid webhook URL: {e}")))?;
        if parsed.scheme() != "http" {
            return Err(DaemonError::Unsupported(format!(
                "webhook scheme '{}' is unsupported; use local/intranet http://",
                parsed.scheme()
            )));
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| DaemonError::InvalidTarget("webhook URL missing host".to_owned()))?;
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
            let blocked_meta = match ip {
                std::net::IpAddr::V4(v4) => {
                    v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() || v4.is_unspecified()
                }
                std::net::IpAddr::V6(v6) => {
                    v6.is_multicast()
                        || v6.is_unspecified()
                        || v6
                            .to_ipv4_mapped()
                            .is_some_and(|v4| v4.is_link_local() || v4.is_unspecified())
                }
            };
            if blocked_meta {
                return Err(DaemonError::InvalidTarget(format!(
                    "webhook target IP '{ip}' is forbidden (link-local/metadata/multicast)"
                )));
            }
        }
        let port = parsed.port_or_known_default().unwrap_or(80);
        let host_header = match parsed.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        let path = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_owned(),
        };
        let path = if path.is_empty() { "/" } else { &path };

        let timeout = self.config.timeout;
        let addr = format!("{host}:{port}");
        let mut stream = tokio::time::timeout(timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| DaemonError::Timeout(format!("webhook connect timeout to {addr}")))??;

        let mut req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(tok) = &self.config.bearer_token {
            if tok.contains('\r') || tok.contains('\n') {
                return Err(DaemonError::InvalidTarget(
                    "webhook bearer_token must not contain CR/LF characters".to_owned(),
                ));
            }
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        req.push_str("\r\n");

        tokio::time::timeout(timeout, async {
            stream.write_all(req.as_bytes()).await?;
            stream.write_all(&body).await?;
            stream.flush().await?;
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|_| DaemonError::Timeout("webhook write timeout".to_owned()))??;

        let mut reader = BufReader::new(stream).take(4096);
        let mut status_line = String::new();
        tokio::time::timeout(timeout, reader.read_line(&mut status_line))
            .await
            .map_err(|_| DaemonError::Timeout("webhook response timeout".to_owned()))??;

        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if !(200..300).contains(&status_code) {
            return Err(DaemonError::Backend(format!(
                "webhook endpoint returned non-2xx status: '{}'",
                status_line.trim()
            )));
        }

        Ok(())
    }

    /// Fires a non-blocking background webhook delivery, logging any warning instead of blocking.
    pub fn spawn_notify(&self, payload: WebhookPayload) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(err) = this.send(&payload).await {
                tracing::warn!(error = %err, "daemon webhook notification failed");
            }
        });
    }
}
