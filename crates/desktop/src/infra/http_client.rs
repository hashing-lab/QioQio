//! Shared HTTP transport for the desktop and its domain-specific gateway clients.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::{Locale, tr};

mod gateway_types;
mod integrations;
mod ping_protocol;
mod provider_probes;
mod providers;
pub(crate) use providers::UnconfirmedModelLimits;
mod routing;
mod schedules;
mod subscriptions;
mod telemetry;

pub use gateway_types::{
    CreateGatewayProviderRequest, ExtensionPairSession, ExtensionResearchStatusSummary,
    GatewayApprovalsSnapshot, GatewayCapabilitiesSummary, GatewayCapabilityApproval,
    GatewayMcpSummary, GatewayProviderSummary, GatewaySkillSummary, UpdateGatewayProviderRequest,
};
pub use ping_protocol::{
    PingRequestSpec, ProviderPingResult, build_ping_request_spec, parse_ping_response,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MockHttpMode {
    #[default]
    Online,
    Slow,
    RateLimited429,
    Offline,
}

impl MockHttpMode {
    pub const ALL: [Self; 4] = [
        Self::Online,
        Self::Slow,
        Self::RateLimited429,
        Self::Offline,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Online => tr(locale, "Online (200 OK)", "在线 (200 OK)"),
            Self::Slow => tr(locale, "Slow (1200ms)", "慢速响应 (1200ms)"),
            Self::RateLimited429 => tr(locale, "Rate Limited (429)", "限流 (429)"),
            Self::Offline => tr(locale, "Offline (Err)", "离线报错"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpTraceEntry {
    pub timestamp: String,
    pub method: String,
    pub endpoint: String,
    pub status: u16,
    pub duration_ms: u64,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResponse {
    pub ok: bool,
    pub status: u16,
    pub latency_ms: u64,
    pub server_version: String,
    pub message: String,
}

/// Live `qioqiod` / Gateway Control API connection settings (`http://127.0.0.1:18082` + Bearer token).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayEndpointConfig {
    pub base_url: String,
    pub bearer_token: Option<String>,
}

impl GatewayEndpointConfig {
    pub fn loopback(port: u16, bearer_token: Option<String>) -> Self {
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            bearer_token,
        }
    }
}

/// Typed Reqwest-backed HTTP client supporting BOTH live `qioqiod` Gateway Control API
/// and deterministic offline mock simulation.
#[derive(Clone)]
pub struct AgentHttpClient {
    client: reqwest::Client,
    gateway: Arc<Mutex<Option<GatewayEndpointConfig>>>,
    mode: Arc<Mutex<MockHttpMode>>,
    base_latency_ms: Arc<Mutex<u64>>,
    traces: Arc<Mutex<Vec<HttpTraceEntry>>>,
}

/// Returns `true` when an HTTP(S) URL targets loopback (`127.0.0.1`, `localhost`, or `[::1]`).
#[must_use]
pub fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

impl AgentHttpClient {
    pub fn new(base_latency_ms: u64) -> Self {
        // Loopback `qioqiod` Control API traffic must bypass system HTTP/SOCKS proxies;
        // otherwise `HTTP_PROXY`/`ALL_PROXY` hijacks `http://127.0.0.1:18082/api/*`.
        let client = reqwest::Client::builder()
            .user_agent(format!("qioqio-desktop/{}", env!("CARGO_PKG_VERSION")))
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            gateway: Arc::new(Mutex::new(None)),
            mode: Arc::new(Mutex::new(MockHttpMode::Online)),
            base_latency_ms: Arc::new(Mutex::new(base_latency_ms)),
            traces: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Configures a live `qioqiod` Gateway Control API endpoint (`None` returns to mock mode).
    pub fn configure_gateway(&self, endpoint: Option<GatewayEndpointConfig>) {
        if let Ok(mut guard) = self.gateway.lock() {
            *guard = endpoint;
        }
    }

    pub fn gateway_config(&self) -> Option<GatewayEndpointConfig> {
        self.gateway.lock().ok().and_then(|g| g.clone())
    }

    /// Pin asynchronous schedule requests to the endpoint they were created for.
    pub(crate) fn for_schedule_endpoint(&self, endpoint: &str) -> Option<Self> {
        let config = self.gateway_config()?;
        if config.base_url.trim_end_matches('/') != endpoint {
            return None;
        }
        let mut client = self.clone();
        client.gateway = Arc::new(Mutex::new(Some(config)));
        Some(client)
    }

    pub fn mode(&self) -> MockHttpMode {
        self.mode.lock().map(|g| *g).unwrap_or(MockHttpMode::Online)
    }

    pub fn set_mode(&self, mode: MockHttpMode) {
        if let Ok(mut guard) = self.mode.lock() {
            *guard = mode;
        }
    }

    pub fn set_base_latency_ms(&self, ms: u64) {
        if let Ok(mut guard) = self.base_latency_ms.lock() {
            *guard = ms;
        }
    }

    pub fn recent_traces(&self) -> Vec<HttpTraceEntry> {
        self.traces
            .lock()
            .map(|g| g.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    fn push_trace(&self, method: &str, endpoint: &str, status: u16, duration_ms: u64, note: &str) {
        if let Ok(mut guard) = self.traces.lock() {
            guard.push(HttpTraceEntry {
                timestamp: Utc::now().format("%H:%M:%S").to_string(),
                method: method.to_string(),
                endpoint: endpoint.to_string(),
                status,
                duration_ms,
                note: note.to_string(),
            });
            if guard.len() > 30 {
                let drop_count = guard.len() - 30;
                guard.drain(0..drop_count);
            }
        }
    }

    fn require_gateway(&self) -> Result<GatewayEndpointConfig> {
        self.gateway_config()
            .ok_or_else(|| anyhow!("no live qioqiod gateway endpoint configured"))
    }

    fn auth_request(&self, builder: reqwest::RequestBuilder, cfg: &GatewayEndpointConfig) -> reqwest::RequestBuilder {
        if let Some(tok) = cfg.bearer_token.as_deref().filter(|t| !t.trim().is_empty()) {
            builder.bearer_auth(tok)
        } else {
            builder
        }
    }

    /// Probes live `GET /api/health` when a Gateway endpoint is configured, or falls back to
    /// deterministic mock transport when offline/unconfigured.
    pub async fn probe_health(&self) -> Result<ProbeResponse> {
        if let Some(cfg) = self.gateway_config() {
            let started = Instant::now();
            let url = format!("{}/api/health", cfg.base_url.trim_end_matches('/'));
            let resp = self
                .client
                .get(&url)
                .send()
                .await
                .with_context(|| format!("GET {url} failed"))?;
            let status = resp.status().as_u16();
            let ok = resp.status().is_success();
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            let elapsed = started.elapsed().as_millis() as u64;
            let service = body
                .get("service")
                .and_then(Value::as_str)
                .unwrap_or("qioqiod");
            let contract_ver = body
                .get("contractVersion")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let server_version = format!("{service} (contract v{contract_ver})");
            let message = if ok {
                format!("Connected to live Gateway Control API ({url})")
            } else {
                format!("Gateway health returned HTTP {status}")
            };
            self.push_trace("GET", "/api/health", status, elapsed, &message);
            return Ok(ProbeResponse {
                ok,
                status,
                latency_ms: elapsed,
                server_version,
                message,
            });
        }

        let started = Instant::now();
        let mode = self.mode();
        let base_ms = self.base_latency_ms.lock().map(|g| *g).unwrap_or(80);
        let delay = match mode {
            MockHttpMode::Online => base_ms.min(200),
            MockHttpMode::Slow => 350,
            MockHttpMode::RateLimited429 => base_ms.min(120),
            MockHttpMode::Offline => 40,
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
        let elapsed = started.elapsed().as_millis() as u64;

        match mode {
            MockHttpMode::Online => {
                self.push_trace("GET", "/v1/health", 200, elapsed, "mock daemon healthy");
                Ok(ProbeResponse {
                    ok: true,
                    status: 200,
                    latency_ms: elapsed,
                    server_version: "qioqio-mock-daemon/0.7.0".to_string(),
                    message: "Connected (mock transport)".to_string(),
                })
            }
            MockHttpMode::Slow => {
                self.push_trace("GET", "/v1/health", 200, elapsed, "high latency warning");
                Ok(ProbeResponse {
                    ok: true,
                    status: 200,
                    latency_ms: elapsed,
                    server_version: "qioqio-mock-daemon/0.7.0".to_string(),
                    message: format!("Connected with elevated latency ({elapsed}ms)"),
                })
            }
            MockHttpMode::RateLimited429 => {
                self.push_trace("GET", "/v1/health", 429, elapsed, "retry-after: 12s");
                Ok(ProbeResponse {
                    ok: false,
                    status: 429,
                    latency_ms: elapsed,
                    server_version: "qioqio-mock-daemon/0.7.0".to_string(),
                    message: "429 Too Many Requests (simulated)".to_string(),
                })
            }
            MockHttpMode::Offline => {
                self.push_trace("GET", "/v1/health", 0, elapsed, "connection refused");
                Err(anyhow!("simulated network offline: connection refused"))
            }
        }
    }

    pub async fn create_mock_pull_request(&self, branch: &str, title: &str) -> Result<String> {
        let started = Instant::now();
        let mode = self.mode();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let elapsed = started.elapsed().as_millis() as u64;
        if mode == MockHttpMode::Offline {
            self.push_trace("POST", "/v1/git/pr", 0, elapsed, "offline");
            return Err(anyhow!("cannot create PR while simulated network is offline"));
        }
        let url = format!("https://github.com/qioqio/harness/pull/149 ({branch})");
        self.push_trace("POST", "/v1/git/pr", 201, elapsed, title);
        Ok(url)
    }
}

#[cfg(test)]
mod tests;
