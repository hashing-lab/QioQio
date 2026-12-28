//! Agent discovery, capabilities, and browser extension pairing.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::{
    AgentHttpClient, ExtensionPairSession, ExtensionResearchStatusSummary,
    GatewayApprovalsSnapshot, GatewayCapabilitiesSummary,
};

impl AgentHttpClient {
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

    /// Creates or updates a QioQio-owned Skill in `qioqiod` (`POST /api/capabilities/skills/qioqio`).
    pub async fn upsert_qioqio_skill(
        &self,
        slug: &str,
        name: &str,
        description: &str,
        body: &str,
    ) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/capabilities/skills/qioqio";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client.post(&url).json(&serde_json::json!({
                    "slug": slug,
                    "name": name,
                    "description": description,
                    "version": "1.0.0",
                    "body": body,
                    "references": {},
                })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("POST", endpoint, status, started.elapsed().as_millis() as u64, slug);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Deletes a QioQio-owned Skill from `qioqiod` (`DELETE /api/capabilities/skills/qioqio/{slug}`).
    pub async fn delete_qioqio_skill(&self, slug: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/capabilities/skills/qioqio/{slug}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("DELETE", &endpoint, status, started.elapsed().as_millis() as u64, slug);
        if !resp.status().is_success() && status != 404 {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Upserts a QioQio-managed External MCP server record in `qioqiod` (`POST /api/plugins/external-mcp`).
    pub async fn upsert_external_mcp(&self, payload: Value) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/plugins/external-mcp";
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&payload), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("POST", endpoint, status, started.elapsed().as_millis() as u64, "upsert-mcp");
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Deletes an External MCP server record in `qioqiod` (`DELETE /api/plugins/external-mcp/{id}`).
    pub async fn delete_external_mcp(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/plugins/external-mcp/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("DELETE", &endpoint, status, started.elapsed().as_millis() as u64, id);
        if !resp.status().is_success() && status != 404 {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Authorizes, connects, disconnects, or refreshes a Gateway-managed MCP server.
    pub async fn gateway_mcp_action(
        &self,
        server_id: &str,
        action: &str,
        body: Value,
    ) -> Result<GatewayCapabilitiesSummary> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/capabilities/mcp/{server_id}/{action}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(&body), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("POST", &endpoint, status, started.elapsed().as_millis() as u64, action);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body_val: Value = resp.json().await.context("decode mcp action response")?;
        if let Some(snap_val) = body_val.get("snapshot").cloned() {
            return serde_json::from_value(snap_val).context("decode snapshot from mcp action");
        }
        self.fetch_capabilities_snapshot().await
    }

    /// Stores `0600` private MCP env/header secrets in `qioqiod` (`PUT /api/capabilities/mcp/{id}/secrets`).
    pub async fn put_gateway_mcp_secrets(
        &self,
        server_id: &str,
        env: &std::collections::BTreeMap<String, String>,
        headers: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/capabilities/mcp/{server_id}/secrets");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(
                self.client.put(&url).json(&serde_json::json!({
                    "env": env,
                    "headers": headers,
                })),
                &cfg,
            )
            .send()
            .await
            .with_context(|| format!("PUT {url} failed"))?;
        let status = resp.status().as_u16();
        self.push_trace("PUT", &endpoint, status, started.elapsed().as_millis() as u64, server_id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("PUT {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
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

    /// Queries live browser extension research readiness (`GET /api/v1/research/extension-status`).
    pub async fn fetch_research_extension_status(&self) -> Result<ExtensionResearchStatusSummary> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = "/api/v1/research/extension-status";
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
        let snap: ExtensionResearchStatusSummary = resp
            .json()
            .await
            .context("decode ExtensionResearchStatusSummary")?;
        self.push_trace(
            "GET",
            endpoint,
            status,
            elapsed,
            if snap.online { "online" } else { "offline" },
        );
        Ok(snap)
    }
}
