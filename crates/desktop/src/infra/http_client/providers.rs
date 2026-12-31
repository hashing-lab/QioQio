//! Configured provider metadata, keys, and the model catalog.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::{
    AgentHttpClient, CreateGatewayProviderRequest, GatewayProviderSummary,
    UpdateGatewayProviderRequest,
};

#[derive(Debug, thiserror::Error)]
#[error("Provider metadata saved, but model limits were not confirmed. Update or restart qioqiod, then edit the provider.")]
pub(crate) struct UnconfirmedModelLimits;

// Older gateways may silently discard unknown fields. Check the canonical
// provider returned by POST/PATCH before reporting success to the editor.
fn verify_model_limits(body: &Value, sent: &qioqio_contract::ProviderModelLimits) -> Result<()> {
    if sent.is_empty() {
        return Ok(());
    }
    let saved: qioqio_contract::ProviderModelLimits = body
        .get("modelLimits")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| UnconfirmedModelLimits)?
        .unwrap_or_default();
    for (model, limits) in sent {
        if saved.get(model).copied().unwrap_or_default() != *limits {
            return Err(UnconfirmedModelLimits.into());
        }
    }
    Ok(())
}

impl AgentHttpClient {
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
        verify_model_limits(&body, &req.model_limits)?;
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
        if !req.model_limits.is_empty() {
            let body: Value = resp.json().await.map_err(|_| UnconfirmedModelLimits)?;
            verify_model_limits(&body, &req.model_limits)?;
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
}
