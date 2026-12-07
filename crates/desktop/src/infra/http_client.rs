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

impl AgentHttpClient {
    pub fn new(base_latency_ms: u64) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(format!("qioqio-desktop/{}", env!("CARGO_PKG_VERSION")))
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
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(4))
            .build()?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
