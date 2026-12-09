//! Live and direct provider health and model discovery.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::ping_protocol::{has_versioned_tail, scrub_ping_secret};
use super::{
    AgentHttpClient, ProviderPingResult, build_ping_request_spec, is_loopback_http_url,
    parse_ping_response,
};

impl AgentHttpClient {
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
}
