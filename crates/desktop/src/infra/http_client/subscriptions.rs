//! Subscription accounts and authentication lifecycle.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::AgentHttpClient;

impl AgentHttpClient {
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
}
