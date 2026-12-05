use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};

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

/// Typed Reqwest-backed HTTP client with deterministic mock transport for offline UI states.
#[derive(Clone)]
pub struct AgentHttpClient {
    _client: reqwest::Client,
    mode: Arc<Mutex<MockHttpMode>>,
    base_latency_ms: Arc<Mutex<u64>>,
    traces: Arc<Mutex<Vec<HttpTraceEntry>>>,
}

impl AgentHttpClient {
    pub fn new(base_latency_ms: u64) -> Self {
        let client = reqwest::Client::builder()
            .user_agent("qioqio-desktop/0.7.0")
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            _client: client,
            mode: Arc::new(Mutex::new(MockHttpMode::Online)),
            base_latency_ms: Arc::new(Mutex::new(base_latency_ms)),
            traces: Arc::new(Mutex::new(Vec::new())),
        }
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

    pub async fn probe_health(&self) -> Result<ProbeResponse> {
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
