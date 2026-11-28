use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Fixed semantic prefix attached to all harness platform policy denials so models
/// distinguish sandbox guardrails from target WAF/server rejections.
pub const HARNESS_POLICY_BLOCK_PREFIX: &str = "[HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]";

/// Explanatory guardrail note appended right after [`HARNESS_POLICY_BLOCK_PREFIX`].
pub const HARNESS_POLICY_BLOCK_NOTE: &str = "Harness platform guardrail (NOT target WAF/server error). Do not attempt bypass; request operator scope approval if needed.";

const DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS: u64 = 30_000;
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(30);

/// Formats a policy-denial message with the mandatory [`HARNESS_POLICY_BLOCK_PREFIX`]
/// and [`HARNESS_POLICY_BLOCK_NOTE`] header.
pub fn format_harness_policy_block(detail: &str) -> String {
    format!("{HARNESS_POLICY_BLOCK_PREFIX} {HARNESS_POLICY_BLOCK_NOTE} Reason: {detail}")
}

/// Optional hardening configuration for [`crate::ScopedNetProxy::start_with_config`].
#[derive(Clone, Debug, PartialEq)]
pub struct ScopedNetProxyConfig {
    pub qps_limit: Option<f64>,
    pub qps_burst: Option<u32>,
    pub circuit_breaker_threshold: Option<u32>,
    pub circuit_breaker_cooldown_ms: u64,
    pub session_header_value: Option<String>,
    pub connect_timeout_ms: u64,
}

impl Default for ScopedNetProxyConfig {
    fn default() -> Self {
        Self {
            qps_limit: None,
            qps_burst: None,
            circuit_breaker_threshold: None,
            circuit_breaker_cooldown_ms: DEFAULT_CIRCUIT_BREAKER_COOLDOWN_MS,
            session_header_value: None,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
        }
    }
}

impl ScopedNetProxyConfig {
    pub fn with_qps_limit(mut self, qps: f64) -> Self {
        self.qps_limit = Some(qps);
        self
    }

    pub fn with_qps_burst(mut self, burst: u32) -> Self {
        self.qps_burst = Some(burst);
        self
    }

    pub fn with_circuit_breaker(mut self, threshold: u32, cooldown_ms: u64) -> Self {
        self.circuit_breaker_threshold = Some(threshold);
        self.circuit_breaker_cooldown_ms = cooldown_ms;
        self
    }

    pub fn with_session_header(mut self, value: impl Into<String>) -> Self {
        self.session_header_value = Some(value.into());
        self
    }

    pub fn with_connect_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.connect_timeout_ms = timeout_ms;
        self
    }
}

/// Normalizes a target host string for per-domain rate-limiting and circuit breaking.
pub(crate) fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

/// Per-domain token-bucket rate shaper supporting burst allowance and bounded queuing.
pub(crate) struct DomainRateLimiter {
    qps: Option<f64>,
    capacity: f64,
    buckets: Mutex<HashMap<String, BucketState>>,
}

impl DomainRateLimiter {
    pub(crate) fn new(qps_limit: Option<f64>, qps_burst: Option<u32>) -> Self {
        let qps = qps_limit.filter(|q| q.is_finite() && *q > 0.0);
        let capacity = qps.map_or(1.0, |q| {
            let default_burst = q.ceil().clamp(1.0, u32::MAX as f64) as u32;
            qps_burst.unwrap_or(default_burst).max(1) as f64
        });
        Self {
            qps,
            capacity,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Reserves one request token for `host`.
    ///
    /// Returns `Ok(Duration::ZERO)` if immediately available, `Ok(wait)` if the caller
    /// should sleep `wait` before dialing upstream, or `Err(wait)` if the required wait
    /// exceeds the bounded cap and the proxy should respond with `429 Too Many Requests`.
    pub(crate) fn acquire_wait(&self, host: &str) -> Result<Duration, Duration> {
        let Some(qps) = self.qps else {
            return Ok(Duration::ZERO);
        };
        let key = normalize_host(host);
        let now = Instant::now();
        let mut guard = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = guard.entry(key).or_insert_with(|| BucketState {
            tokens: self.capacity,
            last_refill: now,
        });

        let elapsed = now.saturating_duration_since(state.last_refill).as_secs_f64();
        state.tokens = (state.tokens + elapsed * qps).min(self.capacity);
        state.last_refill = now;

        if state.tokens >= 1.0 {
            state.tokens -= 1.0;
            return Ok(Duration::ZERO);
        }

        let deficit = 1.0 - state.tokens;
        let wait_secs = deficit / qps;
        if !wait_secs.is_finite() || wait_secs > MAX_RATE_LIMIT_WAIT.as_secs_f64() {
            let capped = if wait_secs.is_finite() && wait_secs > 0.0 {
                Duration::from_secs_f64(wait_secs.min(3600.0))
            } else {
                MAX_RATE_LIMIT_WAIT
            };
            return Err(capped);
        }

        let wait = Duration::from_secs_f64(wait_secs);
        state.tokens -= 1.0;
        Ok(wait)
    }
}

struct CircuitEntry {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

/// Per-`(host, port)` target health circuit breaker that trips open on consecutive
/// upstream connection failures/timeouts or HTTP `502` responses.
pub(crate) struct TargetCircuitBreaker {
    threshold: Option<u32>,
    cooldown: Duration,
    entries: Mutex<HashMap<(String, u16), CircuitEntry>>,
}

impl TargetCircuitBreaker {
    pub(crate) fn new(threshold: Option<u32>, cooldown_ms: u64) -> Self {
        Self {
            threshold: threshold.filter(|&t| t > 0),
            cooldown: Duration::from_millis(cooldown_ms),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn check_allowed(&self, host: &str, port: u16) -> Result<(), String> {
        let Some(threshold) = self.threshold else {
            return Ok(());
        };
        let key = (normalize_host(host), port);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = guard.get_mut(&key) else {
            return Ok(());
        };
        let Some(until) = entry.open_until else {
            return Ok(());
        };
        let now = Instant::now();
        if now < until {
            let rem_ms = until.saturating_duration_since(now).as_millis().max(1);
            return Err(format!(
                "[HARNESS_CIRCUIT_BREAKER_OPEN] Target {}:{} circuit breaker open ({rem_ms}ms remaining); failing fast to prevent false positives.",
                key.0, key.1
            ));
        }
        // Cooldown expired: allow a half-open probe where one success clears and one failure re-trips.
        entry.open_until = None;
        entry.consecutive_failures = threshold.saturating_sub(1);
        Ok(())
    }

    pub(crate) fn record_success(&self, host: &str, port: u16) {
        if self.threshold.is_none() {
            return;
        }
        let key = (normalize_host(host), port);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&key);
    }

    pub(crate) fn record_failure(&self, host: &str, port: u16, reason: &str) -> Option<String> {
        let threshold = self.threshold?;
        let key = (normalize_host(host), port);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(key.clone()).or_insert(CircuitEntry {
            consecutive_failures: 0,
            open_until: None,
        });
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if entry.consecutive_failures >= threshold {
            entry.open_until = Some(Instant::now() + self.cooldown);
            return Some(format!(
                "[HARNESS_CIRCUIT_BREAKER_OPEN] Target {}:{} tripped circuit breaker after {} consecutive failures ({reason}); cooling down for {}ms.",
                key.0,
                key.1,
                entry.consecutive_failures,
                self.cooldown.as_millis()
            ));
        }
        None
    }
}

/// Strips CR, LF, and NUL bytes from a header value to prevent CRLF injection.
pub(crate) fn sanitize_header_value(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Rebuilds an outbound plain HTTP request head, stripping hop-by-hop proxy headers
/// and injecting a single sanitized `X-Harness-Session` header when configured.
pub(crate) fn build_forwarded_http_request(
    method: &str,
    origin_path: &str,
    version: &str,
    headers: &[&str],
    session_header: Option<&str>,
) -> String {
    let mut out_req = format!("{method} {origin_path} {version}\r\n");
    for h in headers {
        let name = h.split(':').next().unwrap_or("").trim();
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "proxy-authorization" | "proxy-connection" | "connection"
        ) || (session_header.is_some() && lower == "x-harness-session")
        {
            continue;
        }
        out_req.push_str(h);
        out_req.push_str("\r\n");
    }
    if let Some(session_val) = session_header {
        out_req.push_str("X-Harness-Session: ");
        out_req.push_str(session_val);
        out_req.push_str("\r\n");
    }
    out_req.push_str("Connection: close\r\n\r\n");
    out_req
}

/// Parses the HTTP status code from the first status line of an upstream response buffer.
pub(crate) fn parse_http_status_code(head: &[u8]) -> Option<u16> {
    let line_end = head
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(head.len());
    let first_line = std::str::from_utf8(&head[..line_end]).ok()?.trim_end_matches('\r');
    let mut parts = first_line.split_whitespace();
    let proto = parts.next()?;
    if !proto.to_ascii_uppercase().starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_rate_limiter_isolates_buckets_per_normalized_host() {
        let limiter = DomainRateLimiter::new(Some(0.02), Some(1));
        assert_eq!(limiter.acquire_wait("Example.COM."), Ok(Duration::ZERO));
        assert!(limiter.acquire_wait("example.com").is_err());
        assert_eq!(limiter.acquire_wait("other.example.com"), Ok(Duration::ZERO));
    }

    #[test]
    fn circuit_breaker_half_open_probe_retrips_on_single_failure() {
        let cb = TargetCircuitBreaker::new(Some(3), 10);
        assert!(cb.record_failure("target.local", 80, "timeout").is_none());
        assert!(cb.record_failure("target.local", 80, "timeout").is_none());
        assert!(cb.record_failure("target.local", 80, "timeout").is_some());
        assert!(cb.check_allowed("target.local", 80).is_err());

        std::thread::sleep(Duration::from_millis(20));
        assert!(cb.check_allowed("target.local", 80).is_ok());
        // Single failure during half-open immediately re-opens breaker.
        assert!(cb.record_failure("target.local", 80, "502").is_some());
        assert!(cb.check_allowed("target.local", 80).is_err());
    }
}
