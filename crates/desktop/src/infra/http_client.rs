use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        match self {
            Self::Online => "Online (200 OK)",
            Self::Slow => "Slow (1200ms)",
            Self::RateLimited429 => "Rate Limited (429)",
            Self::Offline => "Offline (Err)",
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

/// Minimal provider summary returned by Gateway Control API `GET /api/providers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayProviderSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub has_key: bool,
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
