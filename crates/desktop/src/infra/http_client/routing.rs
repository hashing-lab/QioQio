//! Routing rules, endpoint configuration, and upstream bypass controls.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::AgentHttpClient;

impl AgentHttpClient {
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
}
