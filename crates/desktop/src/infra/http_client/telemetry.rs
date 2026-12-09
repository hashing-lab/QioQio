//! Usage reports, request logs, runtime status, and self-diagnostics.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::AgentHttpClient;

impl AgentHttpClient {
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
}
