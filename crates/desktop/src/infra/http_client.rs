use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::{Locale, tr};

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

fn default_true() -> bool {
    true
}

/// Typed provider summary returned by Gateway Control API `GET /api/providers`.
/// Maps directly to canonical `qioqio_contract::api::ProviderConfig` (never carries raw secrets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayProviderSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default, alias = "hasKey")]
    pub key_stored: bool,
    #[serde(default)]
    pub local: Option<bool>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub health: String,
    #[serde(default)]
    pub p50: Option<f64>,
    #[serde(default)]
    pub err_rate: Option<f64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default)]
    pub auth_type: Option<String>,
}

impl GatewayProviderSummary {
    pub fn display_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    pub fn is_local(&self) -> bool {
        self.local.unwrap_or(false)
            || self.base_url.contains("127.0.0.1")
            || self.base_url.contains("localhost")
    }
}

/// Payload for creating a provider via `POST /api/providers` (never carries plaintext API keys).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateGatewayProviderRequest {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
}

/// Payload for updating an existing provider's metadata via `PATCH /api/providers/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateGatewayProviderRequest {
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    pub local: bool,
}

/// Lightweight decoded skill summary from `GET /api/capabilities/snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySkillSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Lightweight decoded MCP server summary from `GET /api/capabilities/snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub command_or_url: String,
    #[serde(default)]
    pub connection_status: String,
    #[serde(default)]
    pub config_enabled: bool,
}

/// Decoded snapshot summary from `GET /api/capabilities/snapshot` & `POST /api/capabilities/scan`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCapabilitiesSummary {
    #[serde(default)]
    pub last_scanned_at: u64,
    #[serde(default)]
    pub skills: Vec<GatewaySkillSummary>,
    #[serde(default)]
    pub mcp_servers: Vec<GatewayMcpSummary>,
}

/// Pending Browser Extension pairing request from `GET /api/extension/pair/pending`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPairSession {
    pub pair_id: String,
    #[serde(default)]
    pub extension_id: String,
    #[serde(default)]
    pub extension_origin: String,
    #[serde(default)]
    pub extension_name: Option<String>,
    #[serde(default)]
    pub browser_hint: Option<String>,
    #[serde(default)]
    pub status: String,
}

/// Summary of a pending/recent Gateway capability approval returned by `GET /api/capabilities/approvals`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCapabilityApproval {
    pub approval_id: String,
    #[serde(default)]
    pub capability_kind: String,
    #[serde(default)]
    pub capability_id: String,
    #[serde(default)]
    pub capability_name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub arguments_summary: String,
    #[serde(default)]
    pub side_effects_hint: String,
    #[serde(default)]
    pub status: String,
}

/// Snapshot returned by `GET /api/capabilities/approvals`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayApprovalsSnapshot {
    #[serde(default)]
    pub pending: Vec<GatewayCapabilityApproval>,
    #[serde(default)]
    pub recent: Vec<GatewayCapabilityApproval>,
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

    /// Lists configured providers from live Gateway Control API (`GET /api/providers`).
    pub async fn list_providers(&self) -> Result<Vec<GatewayProviderSummary>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/providers", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", "/api/providers", status, elapsed, "failed");
            return Err(anyhow!("GET /api/providers returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/providers response")?;
        let providers = body
            .get("providers")
            .cloned()
            .map(serde_json::from_value::<Vec<GatewayProviderSummary>>)
            .transpose()
            .context("decode providers list")?
            .unwrap_or_default();
        self.push_trace(
            "GET",
            "/api/providers",
            status,
            elapsed,
            &format!("{} providers", providers.len()),
        );
        Ok(providers)
    }

    /// Creates a provider entry in live Gateway Control API (`POST /api/providers`).
    pub async fn create_provider(&self, req: &CreateGatewayProviderRequest) -> Result<Value> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/providers", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", "/api/providers", status, elapsed, &req.id);
            return Err(anyhow!("POST /api/providers returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        self.push_trace("POST", "/api/providers", status, elapsed, &req.id);
        Ok(body)
    }

    /// Deletes a provider entry from live Gateway Control API (`DELETE /api/providers/{id}`).
    pub async fn delete_provider(&self, id: &str, force: bool) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let suffix = if force { "?force=true" } else { "" };
        let endpoint = format!("/api/providers/{id}{suffix}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Lists persisted scheduled tasks and recent run records from `qioqiod` (`GET /api/schedules`).
    pub async fn list_schedules(&self) -> Result<qioqio_contract::SchedulesSnapshot> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/schedules", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", "/api/schedules", status, elapsed, "failed");
            return Err(anyhow!("GET /api/schedules returned HTTP {status}: {err_text}"));
        }
        let snap: qioqio_contract::SchedulesSnapshot =
            resp.json().await.context("parse /api/schedules response")?;
        self.push_trace(
            "GET",
            "/api/schedules",
            status,
            elapsed,
            &format!("{} schedules", snap.schedules.len()),
        );
        Ok(snap)
    }

    /// Creates a new scheduled task in `qioqiod` (`POST /api/schedules`).
    pub async fn create_schedule(
        &self,
        req: &qioqio_contract::CreateScheduleRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/schedules", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", "/api/schedules", status, elapsed, "failed");
            return Err(anyhow!("POST /api/schedules returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse POST /api/schedules response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode created schedule")?;
        self.push_trace("POST", "/api/schedules", status, elapsed, &task.id);
        Ok(task)
    }

    /// Partially updates a scheduled task in `qioqiod` (`PATCH /api/schedules/{id}`).
    pub async fn update_schedule(
        &self,
        id: &str,
        req: &qioqio_contract::UpdateScheduleRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.patch(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("PATCH", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse PATCH /api/schedules response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode updated schedule")?;
        self.push_trace("PATCH", &endpoint, status, elapsed, &task.id);
        Ok(task)
    }

    /// Deletes a scheduled task from `qioqiod` (`DELETE /api/schedules/{id}`).
    pub async fn delete_schedule(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Manually triggers a scheduled task in `qioqiod` (`POST /api/schedules/{id}/run`).
    pub async fn run_schedule_now(
        &self,
        id: &str,
    ) -> Result<(qioqio_contract::ScheduledTask, String)> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}/run");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /run response")?;
        let dispatched_by = body
            .get("dispatchedBy")
            .and_then(Value::as_str)
            .unwrap_or("qioqiod")
            .to_owned();
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode triggered schedule")?;
        self.push_trace("POST", &endpoint, status, elapsed, &dispatched_by);
        Ok((task, dispatched_by))
    }

    /// Reports completion of a Desktop-dispatched scheduled run back to `qioqiod`.
    pub async fn report_schedule_run(
        &self,
        id: &str,
        req: &qioqio_contract::ReportScheduleRunRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let endpoint = format!("/api/schedules/{id}/report");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /report response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode reported schedule")?;
        Ok(task)
    }

    /// Sends Desktop client lease heartbeat and claims any due schedules owned by active threads.
    pub async fn claim_client_schedules(
        &self,
        req: &qioqio_contract::ClientLeaseRequest,
    ) -> Result<qioqio_contract::ClientLeaseResponse> {
        let cfg = self.require_gateway()?;
        let url = format!(
            "{}/api/schedules/client-lease",
            cfg.base_url.trim_end_matches('/')
        );
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "POST /api/schedules/client-lease returned HTTP {status}: {err_text}"
            ));
        }
        resp.json()
            .await
            .context("parse /api/schedules/client-lease response")
    }

    /// Queries usage summary from live Gateway Control API (`GET /api/usage?groupBy=model`).
    pub async fn fetch_usage_summary(&self) -> Result<Value> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/usage?groupBy=model";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/usage response")?;
        self.push_trace("GET", endpoint, status, elapsed, "ok");
        Ok(body)
    }

    /// Queries typed usage report from live Gateway Control API (`GET /api/usage?groupBy=model`),
    /// reusing canonical `qioqio_contract::api::UsageReport` without fabricating unknown prices.
    pub async fn fetch_usage_report(&self) -> Result<qioqio_contract::api::UsageReport> {
        let raw = self.fetch_usage_summary().await?;
        serde_json::from_value(raw).context("decode UsageReport from /api/usage")
    }

    /// Queries recent request logs from live Gateway Control API (`GET /api/requests?limit=<limit>`).
    pub async fn fetch_recent_requests(
        &self,
        limit: u32,
    ) -> Result<qioqio_contract::api::RequestsPage> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let bounded = limit.clamp(1, 100);
        let endpoint = format!("/api/requests?limit={bounded}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let page: qioqio_contract::api::RequestsPage = resp
            .json()
            .await
            .context("decode RequestsPage from /api/requests")?;
        self.push_trace(
            "GET",
            &endpoint,
            status,
            elapsed,
            &format!("{} requests", page.requests.len()),
        );
        Ok(page)
    }

    /// Queries live Gateway subsystem health & port status (`GET /api/status`).
    pub async fn fetch_runtime_status(&self) -> Result<qioqio_contract::api::RuntimeStatus> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/status";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: qioqio_contract::api::RuntimeStatus = resp
            .json()
            .await
            .context("decode RuntimeStatus from /api/status")?;
        self.push_trace("GET", endpoint, status, elapsed, "ok");
        Ok(body)
    }

    /// Lists canonical Gateway routing/policy rules (`GET /api/rules`).
    pub async fn list_rules(&self) -> Result<Vec<qioqio_contract::api::Rule>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/rules";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/rules response")?;
        let rules = body
            .get("rules")
            .cloned()
            .map(serde_json::from_value::<Vec<qioqio_contract::api::Rule>>)
            .transpose()
            .context("decode rules list")?
            .unwrap_or_default();
        self.push_trace(
            "GET",
            endpoint,
            status,
            elapsed,
            &format!("{} rules", rules.len()),
        );
        Ok(rules)
    }

    /// Toggles a Gateway routing rule's `enabled` state (`PATCH /api/rules/{id}`).
    pub async fn set_rule_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/rules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client
                    .patch(&url)
                    .json(&serde_json::json!({ "enabled": enabled })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("PATCH", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "PATCH {endpoint} returned HTTP {status}: {err_text}"
            ));
        }
        Ok(())
    }

    /// Lists pending and recent Gateway capability approvals (`GET /api/capabilities/approvals`).
    pub async fn list_capability_approvals(&self) -> Result<GatewayApprovalsSnapshot> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/capabilities/approvals";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let snap: GatewayApprovalsSnapshot = resp
            .json()
            .await
            .context("decode GatewayApprovalsSnapshot")?;
        self.push_trace(
            "GET",
            endpoint,
            status,
            elapsed,
            &format!("{} pending", snap.pending.len()),
        );
        Ok(snap)
    }

    /// Submits a user decision for a pending Gateway capability approval
    /// (`POST /api/capabilities/approvals/{id}/decide`).
    pub async fn decide_capability_approval(
        &self,
        approval_id: &str,
        decision: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/capabilities/approvals/{approval_id}/decide");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client.post(&url).json(&serde_json::json!({
                    "decision": decision,
                    "reason": reason,
                })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", &endpoint, status, elapsed, decision);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "POST {endpoint} returned HTTP {status}: {err_text}"
            ));
        }
        Ok(())
    }

    /// Writes a provider API key into the daemon's OS Keychain (`PUT /api/providers/{id}/key`).
    /// Never echoes or logs the secret key.
    pub async fn put_provider_key(&self, id: &str, key: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}/key");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client
                    .put(&url)
                    .json(&serde_json::json!({ "key": key })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("PUT {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("PUT", &endpoint, status, elapsed, "keychain write");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PUT {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Removes a provider API key from the daemon's OS Keychain (`DELETE /api/providers/{id}/key`).
    pub async fn delete_provider_key(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}/key");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, "keychain delete");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "DELETE {endpoint} returned HTTP {status}: {err_text}"
            ));
        }
        Ok(())
    }

    /// Updates a provider's enabled state (`PATCH /api/providers/{id}`).
    pub async fn set_provider_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client
                    .patch(&url)
                    .json(&serde_json::json!({ "enabled": enabled })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("PATCH", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Updates an existing provider's name, base URL, protocol, and local flag (`PATCH /api/providers/{id}`).
    pub async fn update_provider_metadata(
        &self,
        id: &str,
        req: &UpdateGatewayProviderRequest,
    ) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.patch(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("PATCH", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Merges discovered/configured model IDs onto an existing provider (`PATCH /api/providers/{id}`).
    pub async fn patch_provider_discovered_models(&self, id: &str, models: &[String]) -> Result<()> {
        if models.is_empty() {
            return Ok(());
        }
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let payload = serde_json::json!({ "discoveredModels": models });
        let resp = self
            .auth_request(self.client.patch(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("PATCH", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Directly probes a local OpenAI-compatible server (`{base_url}/models`) to inspect available models.
    pub async fn probe_local_models_url(base_url: &str) -> Result<Vec<String>> {
        let trimmed = base_url.trim().trim_end_matches('/');
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err(anyhow!("URL must start with http:// or https://"));
        }
        let target = if trimmed.ends_with("/v1") || trimmed.ends_with("/models") {
            if trimmed.ends_with("/models") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/models")
            }
        } else {
            format!("{trimmed}/v1/models")
        };
        let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(4));
        if is_loopback_http_url(&target) {
            builder = builder.no_proxy();
        }
        let client = builder.build()?;
        let resp = client
            .get(&target)
            .send()
            .await
            .with_context(|| format!("GET {target} failed"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("GET {target} returned HTTP {}", resp.status()));
        }
        let body: Value = resp.json().await.context("decode /models JSON")?;
        let mut ids = Vec::new();
        if let Some(arr) = body.get("data").and_then(|d| d.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    ids.push(id.to_owned());
                }
            }
        }
        Ok(ids)
    }

    /// Tests live upstream connectivity for a provider (`POST /api/providers/{id}/test`).
    pub async fn test_provider(
        &self,
        id: &str,
        model: Option<&str>,
    ) -> Result<qioqio_contract::api::ProviderTestResult> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}/test");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let body = match model {
            Some(m) if !m.trim().is_empty() => serde_json::json!({ "model": m }),
            _ => serde_json::json!({}),
        };
        let resp = self
            .auth_request(self.client.post(&url).json(&body), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json()
            .await
            .context("decode ProviderTestResult from /api/providers/{id}/test")
    }

    /// Runs a real quota-consuming `ping`/`pong` test via live `qioqiod` (`POST /api/providers/{id}/test`),
    /// keeping stored OS Keychain API keys inside the daemon.
    pub async fn ping_provider_via_gateway(
        &self,
        id: &str,
        base_url: Option<&str>,
        protocol: Option<&str>,
        model: Option<&str>,
    ) -> Result<ProviderPingResult> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}/test");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let mut payload = serde_json::json!({ "mode": "ping" });
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            payload["model"] = serde_json::json!(m);
        }
        if let Some(u) = base_url.map(str::trim).filter(|s| !s.is_empty()) {
            payload["baseUrl"] = serde_json::json!(u);
        }
        if let Some(p) = protocol.map(str::trim).filter(|s| !s.is_empty()) {
            payload["protocol"] = serde_json::json!(p);
        }
        let resp = self
            .auth_request(self.client.post(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let tr: qioqio_contract::api::ProviderTestResult = resp
            .json()
            .await
            .context("decode ProviderTestResult from /api/providers/{id}/test")?;
        Ok(ProviderPingResult {
            ok: tr.ok,
            latency_ms: tr.latency_ms.map(|v| v.round() as u64).unwrap_or(elapsed),
            status_code: tr.status_code.or(if tr.ok { Some(200) } else { None }),
            model: tr
                .tested_model
                .or_else(|| model.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                .unwrap_or_default(),
            reply_preview: tr.reply_preview,
            input_tokens: tr.input_tokens,
            output_tokens: tr.output_tokens,
            endpoint: base_url.unwrap_or(&endpoint).to_owned(),
            error: tr.error,
        })
    }

    /// Directly sends a real minimal quota-consuming `ping`/`pong` inference request to a draft
    /// provider (`base_url` + `protocol` + optional `api_key` + `model`) and returns wall-clock
    /// latency, HTTP status, reply preview, and token usage (never echoing `api_key`).
    pub async fn ping_provider_direct(
        base_url: &str,
        protocol: &str,
        api_key: Option<&str>,
        model: &str,
    ) -> ProviderPingResult {
        let trimmed_url = base_url.trim().trim_end_matches('/');
        if !trimmed_url.starts_with("http://") && !trimmed_url.starts_with("https://") {
            return ProviderPingResult {
                ok: false,
                latency_ms: 0,
                status_code: None,
                model: model.trim().to_owned(),
                reply_preview: None,
                input_tokens: None,
                output_tokens: None,
                endpoint: trimmed_url.to_owned(),
                error: Some("Base URL must start with http:// or https://".to_owned()),
            };
        }
        let secret = api_key.map(str::trim).filter(|s| !s.is_empty());
        let mut builder = reqwest::Client::builder()
            .user_agent(format!("qioqio-desktop/{}", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(25));
        if is_loopback_http_url(trimmed_url) {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(err) => {
                return ProviderPingResult {
                    ok: false,
                    latency_ms: 0,
                    status_code: None,
                    model: model.trim().to_owned(),
                    reply_preview: None,
                    input_tokens: None,
                    output_tokens: None,
                    endpoint: trimmed_url.to_owned(),
                    error: Some(format!("HTTP client error: {err}")),
                };
            }
        };

        let mut chosen_model = model.trim().to_owned();
        if chosen_model.is_empty()
            && let Some(discovered) =
                Self::discover_first_model_for_ping(&client, trimmed_url, protocol, secret).await
        {
            chosen_model = discovered;
        }
        if chosen_model.is_empty() {
            return ProviderPingResult {
                ok: false,
                latency_ms: 0,
                status_code: None,
                model: String::new(),
                reply_preview: None,
                input_tokens: None,
                output_tokens: None,
                endpoint: trimmed_url.to_owned(),
                error: Some("Please specify a test model ID for ping/pong test".to_owned()),
            };
        }

        let spec = build_ping_request_spec(trimmed_url, protocol, secret, &chosen_model);
        let mut req = client.post(&spec.url).json(&spec.body);
        for (k, v) in &spec.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let started = Instant::now();
        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                let elapsed = started.elapsed().as_millis() as u64;
                let raw = format!("{:#}", anyhow::Error::new(err));
                return ProviderPingResult {
                    ok: false,
                    latency_ms: elapsed,
                    status_code: None,
                    model: chosen_model,
                    reply_preview: None,
                    input_tokens: None,
                    output_tokens: None,
                    endpoint: spec.url,
                    error: Some(scrub_ping_secret(&raw, secret)),
                };
            }
        };
        let status = resp.status().as_u16();
        let body_bytes = resp.bytes().await.unwrap_or_default();
        let elapsed = started.elapsed().as_millis() as u64;
        parse_ping_response(
            protocol,
            &spec.url,
            &chosen_model,
            status,
            elapsed,
            &body_bytes,
            secret,
        )
    }

    async fn discover_first_model_for_ping(
        client: &reqwest::Client,
        base_url: &str,
        protocol: &str,
        secret: Option<&str>,
    ) -> Option<String> {
        let base = base_url.trim_end_matches('/');
        let proto = protocol.trim().to_ascii_lowercase();
        let models_url = if base.ends_with("/models") {
            base.to_owned()
        } else if has_versioned_tail(base) || base.ends_with("/openai") {
            format!("{base}/models")
        } else if proto == "gemini" {
            format!("{base}/v1beta/models")
        } else {
            format!("{base}/v1/models")
        };
        let mut req = client.get(&models_url).timeout(Duration::from_secs(5));
        if let Some(key) = secret {
            match proto.as_str() {
                "anthropic" => {
                    req = req
                        .header("x-api-key", key)
                        .header("anthropic-version", "2023-06-01");
                }
                "gemini" if !base.ends_with("/openai") => {
                    req = req.header("x-goog-api-key", key);
                }
                _ => {
                    req = req.bearer_auth(key);
                }
            }
        }
        let resp = req.send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let val: Value = resp.json().await.ok()?;
        if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(id.to_owned());
                }
            }
        }
        if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
            for item in arr {
                let raw = item
                    .get("id")
                    .or_else(|| item.get("name"))
                    .and_then(|v| v.as_str());
                if let Some(id) = raw {
                    let clean = id.strip_prefix("models/").unwrap_or(id).trim();
                    if !clean.is_empty() {
                        return Some(clean.to_owned());
                    }
                }
            }
        }
        None
    }

    /// Discovers upstream models for a provider (`POST /api/providers/{id}/discover-models`).
    pub async fn discover_provider_models(
        &self,
        id: &str,
    ) -> Result<qioqio_contract::api::ProviderTestResult> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/providers/{id}/discover-models");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&serde_json::json!({})), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json()
            .await
            .context("decode ProviderTestResult from discover-models")
    }

    /// Lists connected subscription accounts (`GET /api/subscriptions`).
    pub async fn list_subscriptions(
        &self,
    ) -> Result<Vec<qioqio_contract::api::SubscriptionAccount>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/subscriptions";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/subscriptions")?;
        let list = body
            .get("subscriptions")
            .cloned()
            .map(serde_json::from_value::<Vec<qioqio_contract::api::SubscriptionAccount>>)
            .transpose()
            .context("decode subscriptions")?
            .unwrap_or_default();
        self.push_trace("GET", endpoint, status, elapsed, &format!("{} subs", list.len()));
        Ok(list)
    }

    /// Creates a subscription account metadata record (`POST /api/subscriptions`).
    pub async fn create_subscription(
        &self,
        payload: Value,
    ) -> Result<qioqio_contract::api::SubscriptionAccount> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/subscriptions";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp
            .json()
            .await
            .context("parse created subscription response")?;
        let acc_val = body.get("subscription").cloned().unwrap_or(body);
        let acc: qioqio_contract::api::SubscriptionAccount =
            serde_json::from_value(acc_val).context("decode created SubscriptionAccount")?;
        self.push_trace("POST", endpoint, status, elapsed, &acc.id);
        Ok(acc)
    }

    /// Starts OAuth PKCE or Device Auth flow (`POST /api/subscriptions/{id}/auth/start`).
    pub async fn start_subscription_auth(
        &self,
        id: &str,
    ) -> Result<qioqio_contract::api::DeviceAuthStartResponse> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}/auth/start");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: qioqio_contract::api::DeviceAuthStartResponse = resp
            .json()
            .await
            .context("decode DeviceAuthStartResponse")?;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        Ok(body)
    }

    /// Completes OAuth PKCE / Device Auth (`POST /api/subscriptions/{id}/auth/complete`).
    pub async fn complete_subscription_auth(&self, id: &str, payload: Value) -> Result<Value> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}/auth/complete");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("decode auth/complete response")?;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        Ok(body)
    }

    /// Imports locally scanned OAuth tokens (e.g. `~/.codex/auth.json`, `~/.claude/.credentials.json`)
    /// directly into `qioqiod`'s isolated subscription Keychain (`POST /api/subscriptions/{id}/import-tokens`).
    pub async fn import_subscription_tokens(&self, id: &str, payload: Value) -> Result<Value> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}/import-tokens");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("decode import-tokens response")?;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        Ok(body)
    }

    /// Refreshes a subscription account's OAuth token (`POST /api/subscriptions/{id}/refresh`).
    pub async fn refresh_subscription(
        &self,
        id: &str,
    ) -> Result<qioqio_contract::api::SubscriptionAccount> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}/refresh");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("decode refresh response")?;
        let acc_val = body.get("subscription").cloned().unwrap_or(body);
        let acc: qioqio_contract::api::SubscriptionAccount =
            serde_json::from_value(acc_val).context("decode refreshed SubscriptionAccount")?;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        Ok(acc)
    }

    /// Discovers models available to a subscription account (`POST /api/subscriptions/{id}/models/discover`).
    pub async fn discover_subscription_models(
        &self,
        id: &str,
    ) -> Result<qioqio_contract::api::SubscriptionAccount> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}/models/discover");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("decode models/discover response")?;
        let acc_val = body.get("subscription").cloned().unwrap_or(body);
        let acc: qioqio_contract::api::SubscriptionAccount =
            serde_json::from_value(acc_val).context("decode SubscriptionAccount")?;
        self.push_trace("POST", &endpoint, status, elapsed, id);
        Ok(acc)
    }

    /// Revokes and deletes a subscription account (`DELETE /api/subscriptions/{id}`).
    pub async fn delete_subscription(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/subscriptions/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Lists canonical models in the Gateway catalog (`GET /api/models/catalog`).
    pub async fn list_model_catalog(&self) -> Result<Vec<qioqio_contract::api::Model>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/models/catalog";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/models/catalog")?;
        let list = body
            .get("models")
            .cloned()
            .map(serde_json::from_value::<Vec<qioqio_contract::api::Model>>)
            .transpose()
            .context("decode models catalog")?
            .unwrap_or_default();
        self.push_trace("GET", endpoint, status, elapsed, &format!("{} models", list.len()));
        Ok(list)
    }

    /// Runs live routing policy dry-run (`POST /api/rules/dry-run`).
    pub async fn dry_run_rule(
        &self,
        input: &qioqio_contract::api::DryRunInput,
    ) -> Result<qioqio_contract::api::PolicyDecision> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/rules/dry-run";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(input), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", endpoint, status, elapsed, "dry-run");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json()
            .await
            .context("decode PolicyDecision from /api/rules/dry-run")
    }

    /// Lists discovered external agents (`GET /api/discovery`).
    pub async fn list_discovered_agents(&self) -> Result<Vec<qioqio_contract::api::Agent>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/discovery";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/discovery")?;
        let list = body
            .get("applications")
            .cloned()
            .map(serde_json::from_value::<Vec<qioqio_contract::api::Agent>>)
            .transpose()
            .context("decode discovered agents")?
            .unwrap_or_default();
        self.push_trace("GET", endpoint, status, elapsed, &format!("{} agents", list.len()));
        Ok(list)
    }

    /// Fetches discovered skills and MCP servers (`GET /api/capabilities/snapshot`).
    pub async fn fetch_capabilities_snapshot(&self) -> Result<GatewayCapabilitiesSummary> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/capabilities/snapshot";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("GET", endpoint, status, elapsed, "snapshot");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json()
            .await
            .context("decode GatewayCapabilitiesSummary")
    }

    /// Triggers a live scan of skills & MCP servers (`POST /api/capabilities/scan`).
    pub async fn scan_capabilities(&self) -> Result<GatewayCapabilitiesSummary> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/capabilities/scan";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&serde_json::json!({})), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", endpoint, status, elapsed, "scan");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json()
            .await
            .context("decode GatewayCapabilitiesSummary from scan")
    }

    /// Lists pending Browser Extension pairing requests (`GET /api/extension/pair/pending`).
    pub async fn list_extension_pair_pending(&self) -> Result<Vec<ExtensionPairSession>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/extension/pair/pending";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/extension/pair/pending")?;
        let sessions = body
            .get("sessions")
            .cloned()
            .map(serde_json::from_value::<Vec<ExtensionPairSession>>)
            .transpose()
            .context("decode extension pair sessions")?
            .unwrap_or_default();
        self.push_trace(
            "GET",
            endpoint,
            status,
            elapsed,
            &format!("{} pending", sessions.len()),
        );
        Ok(sessions)
    }

    /// Approves or rejects a pending Browser Extension pairing request.
    pub async fn decide_extension_pair(&self, pair_id: &str, approve: bool) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = if approve {
            "/api/extension/pair/approve"
        } else {
            "/api/extension/pair/reject"
        };
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client
                    .post(&url)
                    .json(&serde_json::json!({ "pairId": pair_id })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", endpoint, status, elapsed, pair_id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Lists registered LLM endpoints (`GET /api/endpoints`).
    pub async fn list_endpoints(&self) -> Result<Vec<qioqio_contract::api::EndpointConfig>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/endpoints";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", endpoint, status, elapsed, "failed");
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /api/endpoints")?;
        let list = body
            .get("endpoints")
            .cloned()
            .map(serde_json::from_value::<Vec<qioqio_contract::api::EndpointConfig>>)
            .transpose()
            .context("decode endpoints")?
            .unwrap_or_default();
        self.push_trace("GET", endpoint, status, elapsed, &format!("{} endpoints", list.len()));
        Ok(list)
    }

    /// Fetches bypass rules snapshot (`GET /api/bypass`).
    pub async fn fetch_bypass(&self) -> Result<qioqio_contract::api::BypassSnapshot> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/bypass";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("GET", endpoint, status, elapsed, "bypass");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("GET {endpoint} returned HTTP {status}: {err_text}"));
        }
        resp.json().await.context("decode BypassSnapshot")
    }

    /// Deletes a routing rule (`DELETE /api/rules/{id}`).
    pub async fn delete_rule(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/rules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, "rule");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Toggles an LLM endpoint's `enabled` state (`PATCH /api/endpoints/{id}`).
    pub async fn set_endpoint_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/endpoints/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client
                    .patch(&url)
                    .json(&serde_json::json!({ "enabled": enabled })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace(
            "PATCH",
            &endpoint,
            status,
            elapsed,
            if enabled { "enabled" } else { "disabled" },
        );
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Deletes a custom LLM endpoint (`DELETE /api/endpoints/{id}`).
    pub async fn delete_endpoint(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/endpoints/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, "endpoint");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Deletes a bypass rule (`DELETE /api/bypass/{id}`).
    pub async fn delete_bypass_rule(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/bypass/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, "bypass");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Runs live `qioqiod` self-diagnostic checks (`POST /api/diagnostics/checks`).
    pub async fn run_diagnostics_checks(
        &self,
    ) -> Result<Vec<qioqio_contract::api::DiagnosticsCheckResult>> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/diagnostics/checks";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&serde_json::json!({})), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", endpoint, status, elapsed, "checks");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: qioqio_contract::api::DiagnosticsCheckResponse = resp
            .json()
            .await
            .context("decode DiagnosticsCheckResponse")?;
        Ok(body.results)
    }

    /// Restores or re-applies system proxy via live `qioqiod` (`POST /api/proxy/restore|retake`).
    pub async fn proxy_action(&self, restore: bool) -> Result<Value> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = if restore {
            "/api/proxy/restore"
        } else {
            "/api/proxy/retake"
        };
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&serde_json::json!({})), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("POST", endpoint, status, elapsed, "proxy");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(resp.json().await.unwrap_or(Value::Null))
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

/// Structured result of a real quota-consuming `ping`/`pong` provider connectivity test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPingResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub status_code: Option<u16>,
    pub model: String,
    pub reply_preview: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub endpoint: String,
    pub error: Option<String>,
}

impl ProviderPingResult {
    /// Formats a concise bilingual feedback line showing latency, HTTP status, model, reply, and token usage.
    pub fn format_feedback(&self, locale: crate::i18n::Locale) -> Result<String, String> {
        let is_zh = locale == crate::i18n::Locale::ZhCn;
        if self.ok {
            let mut parts = vec![
                if is_zh {
                    format!("Ping 成功 · {} ms", self.latency_ms)
                } else {
                    format!("Ping OK · {} ms", self.latency_ms)
                },
            ];
            if let Some(code) = self.status_code {
                parts.push(format!("HTTP {code}"));
            }
            if !self.model.trim().is_empty() {
                parts.push(self.model.trim().to_owned());
            }
            if let Some(ref reply) = self.reply_preview
                && !reply.trim().is_empty()
            {
                parts.push(if is_zh {
                    format!("回复: {}", reply.trim())
                } else {
                    format!("reply: {}", reply.trim())
                });
            }
            if let (Some(i), Some(o)) = (self.input_tokens, self.output_tokens) {
                parts.push(format!("tokens {i}→{o}"));
            }
            Ok(parts.join(" · "))
        } else {
            let mut parts = vec![if is_zh {
                if self.latency_ms > 0 {
                    format!("Ping 失败 · {} ms", self.latency_ms)
                } else {
                    "Ping 失败".to_owned()
                }
            } else if self.latency_ms > 0 {
                format!("Ping failed · {} ms", self.latency_ms)
            } else {
                "Ping failed".to_owned()
            }];
            if let Some(code) = self.status_code {
                parts.push(format!("HTTP {code}"));
            }
            if let Some(ref err) = self.error
                && !err.trim().is_empty()
            {
                parts.push(err.trim().to_owned());
            }
            Err(parts.join(" · "))
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PingRequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

fn has_versioned_tail(base: &str) -> bool {
    let seg = base.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut chars = seg.chars();
    matches!(chars.next(), Some('v' | 'V')) && chars.next().is_some_and(|c| c.is_ascii_digit())
}

fn scrub_ping_secret(raw: &str, secret: Option<&str>) -> String {
    let mut cleaned = raw.to_owned();
    if let Some(s) = secret.map(str::trim).filter(|s| s.len() >= 4) {
        cleaned = cleaned.replace(s, "[REDACTED]");
    }
    cleaned
}

/// Builds the protocol-specific real inference `ping`/`pong` HTTP request specification.
#[must_use]
pub fn build_ping_request_spec(
    base_url: &str,
    protocol: &str,
    secret: Option<&str>,
    model: &str,
) -> PingRequestSpec {
    let base = base_url.trim().trim_end_matches('/');
    let proto = protocol.trim().to_ascii_lowercase();
    let mut headers = Vec::new();
    match proto.as_str() {
        "anthropic" => {
            let url = if base.ends_with("/messages") {
                base.to_owned()
            } else if has_versioned_tail(base) {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            if let Some(k) = secret {
                headers.push(("x-api-key".to_owned(), k.to_owned()));
            }
            headers.push(("anthropic-version".to_owned(), "2023-06-01".to_owned()));
            let body = serde_json::json!({
                "model": model,
                "max_tokens": 16,
                "system": "Reply with exactly: pong",
                "messages": [{ "role": "user", "content": "ping" }]
            });
            PingRequestSpec { url, headers, body }
        }
        "gemini" if !base.ends_with("/openai") => {
            let url = if base.ends_with(":generateContent") {
                base.to_owned()
            } else if base.ends_with("/models") {
                format!("{base}/{model}:generateContent")
            } else if has_versioned_tail(base) {
                format!("{base}/models/{model}:generateContent")
            } else {
                format!("{base}/v1beta/models/{model}:generateContent")
            };
            if let Some(k) = secret {
                headers.push(("x-goog-api-key".to_owned(), k.to_owned()));
            }
            let body = serde_json::json!({
                "contents": [{ "role": "user", "parts": [{ "text": "Reply with exactly: pong" }] }],
                "generationConfig": { "maxOutputTokens": 16, "temperature": 0 }
            });
            PingRequestSpec { url, headers, body }
        }
        _ => {
            let url = if base.ends_with("/chat/completions") {
                base.to_owned()
            } else if has_versioned_tail(base) || base.ends_with("/openai") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            };
            if let Some(k) = secret {
                headers.push(("authorization".to_owned(), format!("Bearer {k}")));
            }
            let body = serde_json::json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": "Reply with exactly: pong" },
                    { "role": "user", "content": "ping" }
                ],
                "max_tokens": 16,
                "temperature": 0,
                "stream": false
            });
            PingRequestSpec { url, headers, body }
        }
    }
}

/// Parses an upstream inference HTTP response from a `ping`/`pong` probe into `ProviderPingResult`.
#[must_use]
pub fn parse_ping_response(
    protocol: &str,
    endpoint: &str,
    requested_model: &str,
    status: u16,
    latency_ms: u64,
    body_bytes: &[u8],
    secret: Option<&str>,
) -> ProviderPingResult {
    let proto = protocol.trim().to_ascii_lowercase();
    if !(200..300).contains(&status) {
        let raw_err = if let Ok(val) = serde_json::from_slice::<Value>(body_bytes) {
            val.get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .or_else(|| val.get("message").and_then(|m| m.as_str()))
                .or_else(|| val.get("msg").and_then(|m| m.as_str()))
                .map(str::to_owned)
                .unwrap_or_else(|| String::from_utf8_lossy(body_bytes).into_owned())
        } else {
            String::from_utf8_lossy(body_bytes).into_owned()
        };
        let clean = scrub_ping_secret(&raw_err, secret)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let truncated = if clean.chars().count() > 160 {
            format!("{}…", clean.chars().take(160).collect::<String>())
        } else {
            clean
        };
        return ProviderPingResult {
            ok: false,
            latency_ms,
            status_code: Some(status),
            model: requested_model.to_owned(),
            reply_preview: None,
            input_tokens: None,
            output_tokens: None,
            endpoint: endpoint.to_owned(),
            error: Some(if truncated.is_empty() {
                format!("upstream returned HTTP {status}")
            } else {
                truncated
            }),
        };
    }

    let parsed = serde_json::from_slice::<Value>(body_bytes).ok();
    let resp_model = parsed
        .as_ref()
        .and_then(|v| v.get("model").or_else(|| v.get("modelVersion")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| requested_model.to_owned());

    let reply_preview = parsed
        .as_ref()
        .and_then(|val| match proto.as_str() {
            "anthropic" => val.get("content").and_then(|c| c.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            "gemini" => val
                .get("candidates")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|cand| cand.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .or_else(|| {
                    val.get("choices")
                        .and_then(|c| c.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("message"))
                        .and_then(|m| m.get("content").and_then(|v| v.as_str()))
                        .map(str::to_owned)
                }),
            _ => val
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| {
                    m.get("content")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| m.get("reasoning_content").and_then(|v| v.as_str()))
                })
                .map(str::to_owned),
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.chars().count() > 48 {
                format!("{}…", s.chars().take(48).collect::<String>())
            } else {
                s
            }
        });

    let (input_tokens, output_tokens) = parsed.as_ref().map_or((None, None), |val| {
        if let Some(u) = val.get("usage") {
            (
                u.get("input_tokens")
                    .or_else(|| u.get("prompt_tokens"))
                    .and_then(Value::as_u64),
                u.get("output_tokens")
                    .or_else(|| u.get("completion_tokens"))
                    .and_then(Value::as_u64),
            )
        } else if let Some(u) = val.get("usageMetadata") {
            (
                u.get("promptTokenCount").and_then(Value::as_u64),
                u.get("candidatesTokenCount").and_then(Value::as_u64),
            )
        } else {
            (None, None)
        }
    });

    ProviderPingResult {
        ok: true,
        latency_ms,
        status_code: Some(status),
        model: resp_model,
        reply_preview,
        input_tokens,
        output_tokens,
        endpoint: endpoint.to_owned(),
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_url_detection_handles_v4_localhost_v6_and_remote() {
        assert!(is_loopback_http_url("http://127.0.0.1:18082/api/providers"));
        assert!(is_loopback_http_url("http://localhost:11434/v1"));
        assert!(is_loopback_http_url("http://[::1]:8000/v1"));
        assert!(!is_loopback_http_url("https://open.bigmodel.cn/api/coding/paas/v4"));
        assert!(!is_loopback_http_url("https://api.anthropic.com"));
    }

    #[test]
    fn ping_request_spec_builds_correct_urls_and_headers_for_all_protocols() {
        let glm = build_ping_request_spec(
            "https://open.bigmodel.cn/api/coding/paas/v4",
            "openai-compat",
            Some("sk-glm-secret"),
            "glm-4.7",
        );
        assert_eq!(
            glm.url,
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"
        );
        assert!(glm.headers.contains(&(
            "authorization".to_owned(),
            "Bearer sk-glm-secret".to_owned()
        )));
        assert_eq!(glm.body["model"], "glm-4.7");

        let ant = build_ping_request_spec(
            "https://api.anthropic.com",
            "anthropic",
            Some("sk-ant-secret"),
            "claude-haiku-4-5",
        );
        assert_eq!(ant.url, "https://api.anthropic.com/v1/messages");
        assert!(ant.headers.contains(&(
            "x-api-key".to_owned(),
            "sk-ant-secret".to_owned()
        )));

        let gem = build_ping_request_spec(
            "https://generativelanguage.googleapis.com",
            "gemini",
            Some("AIza-secret"),
            "gemini-2.5-flash",
        );
        assert_eq!(
            gem.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
        assert!(gem.headers.contains(&(
            "x-goog-api-key".to_owned(),
            "AIza-secret".to_owned()
        )));
    }

    #[test]
    fn ping_response_parser_extracts_pong_usage_and_scrubs_secrets() {
        let ok_json = br#"{"model":"glm-4.7","choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":14,"completion_tokens":2}}"#;
        let res = parse_ping_response(
            "openai-compat",
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            "glm-4.7",
            200,
            245,
            ok_json,
            Some("sk-super-secret"),
        );
        assert!(res.ok);
        assert_eq!(res.latency_ms, 245);
        assert_eq!(res.reply_preview.as_deref(), Some("pong"));
        assert_eq!(res.input_tokens, Some(14));
        assert_eq!(res.output_tokens, Some(2));
        let zh = res.format_feedback(crate::i18n::Locale::ZhCn).unwrap();
        assert!(zh.contains("245 ms") && zh.contains("pong") && zh.contains("14→2"));

        let err_json = br#"{"error":{"message":"invalid key sk-super-secret"}}"#;
        let err_res = parse_ping_response(
            "openai-compat",
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            "glm-4.7",
            401,
            88,
            err_json,
            Some("sk-super-secret"),
        );
        assert!(!err_res.ok);
        let err_msg = err_res.error.as_deref().unwrap_or("");
        assert!(!err_msg.contains("sk-super-secret"));
        assert!(err_msg.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn mock_http_modes_and_trace_recording() {
        let client = AgentHttpClient::new(10);

        let ok = client.probe_health().await.expect("online ok");
        assert!(ok.ok);
        assert_eq!(ok.status, 200);

        client.set_mode(MockHttpMode::RateLimited429);
        let limited = client.probe_health().await.expect("429 response");
        assert!(!limited.ok);
        assert_eq!(limited.status, 429);

        client.set_mode(MockHttpMode::Offline);
        assert!(client.probe_health().await.is_err());

        let traces = client.recent_traces();
        assert_eq!(traces.len(), 3);
        assert_eq!(traces[0].status, 0);
        assert_eq!(traces[1].status, 429);
        assert_eq!(traces[2].status, 200);
    }
}
