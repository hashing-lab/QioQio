use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ipnet::IpNet;
use qioqio_core::{CoreError, CoreResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, broadcast, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub use crate::net_proxy_guard::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxyConfig,
};
use crate::net_proxy_guard::{
    DomainRateLimiter, TargetCircuitBreaker, build_forwarded_http_request,
    format_harness_policy_block, normalize_host, parse_http_status_code, sanitize_header_value,
};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const BLOCKED_EVENT_CHANNEL_CAPACITY: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedNetEvent {
    pub target: String,
    pub reason: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopedNetworkPolicy {
    pub allowed_domains: Vec<String>,
    pub allowed_cidrs: Vec<IpNet>,
    /// Monitor-only posture (`guard`): every target is allowed EXCEPT cloud
    /// metadata IPs/hosts, which stay hard-blocked regardless of this flag.
    pub allow_all: bool,
}

#[derive(Debug)]
pub struct ScopedNetProxy {
    port: u16,
    token: String,
    policy: Arc<RwLock<ScopedNetworkPolicy>>,
    once_domains: Arc<RwLock<Vec<String>>>,
    metadata_once: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    metadata_bypass: Arc<RwLock<std::collections::BTreeSet<String>>>,
    blocked_tx: broadcast::Sender<BlockedNetEvent>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
}

struct ProxySharedState {
    policy: Arc<RwLock<ScopedNetworkPolicy>>,
    once_domains: Arc<RwLock<Vec<String>>>,
    /// Cloud-metadata targets approved for one connection (interactive HITL escalation).
    metadata_once: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// Cloud-metadata targets approved for the whole session.
    metadata_bypass: Arc<RwLock<std::collections::BTreeSet<String>>>,
    blocked_tx: broadcast::Sender<BlockedNetEvent>,
    expected_basic: String,
    expected_bearer: String,
    rate_limiter: Arc<DomainRateLimiter>,
    circuit_breaker: Arc<TargetCircuitBreaker>,
    session_header: Option<String>,
    connect_timeout: Duration,
}

impl ScopedNetProxy {
    pub async fn start(policy: ScopedNetworkPolicy) -> CoreResult<Self> {
        Self::start_with_config(policy, ScopedNetProxyConfig::default()).await
    }

    pub async fn start_with_config(
        policy: ScopedNetworkPolicy,
        config: ScopedNetProxyConfig,
    ) -> CoreResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await
            .map_err(|e| CoreError::Sandbox(format!("ScopedNetProxy bind failed: {e}")))?;
        let port = listener.local_addr()?.port();
        let token = Uuid::new_v4().simple().to_string();
        let expected_basic = format!("Basic {}", base64_encode(format!("qioqio:{token}").as_bytes()));
        let expected_bearer = format!("Bearer {token}");
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let policy_lock = Arc::new(RwLock::new(policy));
        let once_domains = Arc::new(RwLock::new(Vec::new()));
        let (blocked_tx, _) = broadcast::channel(BLOCKED_EVENT_CHANNEL_CAPACITY);
        let metadata_bypass = Arc::new(RwLock::new(std::collections::BTreeSet::new()));
        let metadata_once = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let shared = Arc::new(ProxySharedState {
            policy: Arc::clone(&policy_lock),
            once_domains: Arc::clone(&once_domains),
            metadata_once: Arc::clone(&metadata_once),
            metadata_bypass: Arc::clone(&metadata_bypass),
            blocked_tx: blocked_tx.clone(),
            expected_basic,
            expected_bearer,
            rate_limiter: Arc::new(DomainRateLimiter::new(config.qps_limit, config.qps_burst)),
            circuit_breaker: Arc::new(TargetCircuitBreaker::new(
                config.circuit_breaker_threshold,
                config.circuit_breaker_cooldown_ms,
            )),
            session_header: config
                .session_header_value
                .as_deref()
                .and_then(sanitize_header_value),
            connect_timeout: Duration::from_millis(config.connect_timeout_ms),
        });
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => if changed.is_err() || *shutdown_rx.borrow() { break; },
                    accepted = listener.accept() => if let Ok((stream, _)) = accepted {
                        let cfg = Arc::clone(&shared);
                        tokio::spawn(async move { let _ = handle_client(stream, &cfg).await; });
                    }
                }
            }
        });
        Ok(Self {
            port,
            token,
            policy: policy_lock,
            once_domains,
            metadata_once: Arc::clone(&metadata_once),
            metadata_bypass,
            blocked_tx,
            shutdown_tx,
            accept_task,
        })
    }
    pub fn port(&self) -> u16 { self.port }
    pub fn token(&self) -> &str { &self.token }
    pub fn proxy_url(&self) -> String { format!("http://qioqio:{}@127.0.0.1:{}", self.token, self.port) }

    pub async fn add_allowed_domain(&self, domain: &str) {
        let Some(norm) = normalize_domain_entry(domain) else {
            return;
        };
        let mut guard = self.policy.write().await;
        if !guard
            .allowed_domains
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&norm))
        {
            guard.allowed_domains.push(norm);
        }
    }

    pub async fn add_allowed_domain_once(&self, domain: &str) {
        let Some(norm) = normalize_domain_entry(domain) else {
            return;
        };
        let mut guard = self.once_domains.write().await;
        guard.push(norm);
    }
    /// Approves one cloud-metadata target (HITL "Allow once") for a single connection.
    /// `normalize_domain_entry` refuses metadata hosts on purpose, so approvals live in
    /// dedicated bypass sets consulted before the metadata block in `resolve_and_validate_target`.
    pub async fn add_metadata_bypass_once(&self, host: &str) {
        let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            return;
        }
        self.metadata_once
            .lock()
            .ok()
            .map(|mut guard| guard.insert(clean));
    }

    /// Approves a cloud-metadata target for the whole session (HITL "Allow for session").
    pub async fn add_metadata_bypass(&self, host: &str) {
        let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            return;
        }
        self.metadata_bypass.write().await.insert(clean);
    }


    pub fn subscribe_blocked(&self) -> broadcast::Receiver<BlockedNetEvent> {
        self.blocked_tx.subscribe()
    }

    pub fn env_vars(&self) -> BTreeMap<String, String> {
        let url = self.proxy_url();
        let mut map = BTreeMap::from([("NO_PROXY".to_owned(), String::new()), ("no_proxy".to_owned(), String::new())]);
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] { map.insert(k.to_owned(), url.clone()); }
        map
    }
}

impl Drop for ScopedNetProxy {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.accept_task.abort();
    }
}

pub fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_cloud_metadata_v4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || {
                (v6.segments()[0] & 0xffc0) == 0xfe80
                    || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                    || v6 == Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254)
            },
            is_cloud_metadata_v4,
        ),
    }
}

/// Link-local 169.254.0.0/16 (AWS/Azure/GCP/OpenStack metadata) plus the Alibaba Cloud
/// metadata service address `100.100.100.200` (outside the link-local range).
fn is_cloud_metadata_v4(v4: Ipv4Addr) -> bool {
    v4.is_link_local() || v4 == Ipv4Addr::new(100, 100, 100, 200)
}

pub fn is_cloud_metadata_host(host: &str) -> bool {
    let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    matches!(clean.as_str(), "metadata.google.internal" | "metadata.goog" | "instance-data")
        || clean.parse::<IpAddr>().is_ok_and(is_cloud_metadata_ip)
}

pub fn domain_allowed(domain: &str, allowed: &[String]) -> bool {
    let clean = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    !clean.is_empty()
        && allowed.iter().any(|raw| {
            let pat = raw.trim().trim_end_matches('.').to_ascii_lowercase();
            pat.strip_prefix("*.")
                .map_or_else(|| clean == pat, |sfx| clean == sfx || clean.ends_with(&format!(".{sfx}")))
        })
}

pub fn cidr_allowed(ip: IpAddr, allowed: &[IpNet]) -> bool {
    let mapped = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4),
        IpAddr::V4(_) => None,
    };
    allowed.iter().any(|net| net.contains(&ip) || mapped.is_some_and(|v4| net.contains(&v4)))
}

fn normalize_domain_entry(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let host_part = if let Some(rest) = trimmed.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        if let Some(port_part) = after.strip_prefix(':') {
            port_part.parse::<u16>().ok()?;
        } else if !after.is_empty() {
            return None;
        }
        inner
    } else if let Some((h, p)) = trimmed.rsplit_once(':')
        && !h.contains(':')
        && p.parse::<u16>().is_ok()
    {
        h
    } else {
        trimmed
    };
    let norm = host_part
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if norm.is_empty() || is_cloud_metadata_host(&norm) {
        return None;
    }
    Some(norm)
}

async fn consume_once_domain(clean: &str, once_domains: &RwLock<Vec<String>>) -> bool {
    let mut guard = once_domains.write().await;
    if let Some(idx) = guard
        .iter()
        .position(|pat| domain_allowed(clean, std::slice::from_ref(pat)))
    {
        guard.remove(idx);
        true
    } else {
        false
    }
}

/// Peek (without consuming) whether a cloud-metadata target was HITL-approved.
async fn metadata_bypass_peek(
    metadata_once: &std::sync::Mutex<std::collections::BTreeSet<String>>,
    metadata_bypass: &RwLock<std::collections::BTreeSet<String>>,
    clean: &str,
) -> bool {
    let lowered = clean.to_ascii_lowercase();
    if let Ok(guard) = metadata_once.lock()
        && guard.contains(&lowered)
    {
        return true;
    }
    metadata_bypass.read().await.contains(&lowered)
}

/// Consumes a one-shot metadata approval after the target passed every policy check.
fn consume_metadata_once(
    metadata_once: &std::sync::Mutex<std::collections::BTreeSet<String>>,
    clean: &str,
) {
    let lowered = clean.to_ascii_lowercase();
    if let Ok(mut guard) = metadata_once.lock() {
        guard.remove(&lowered);
    }
}

enum TargetResolutionError {
    PolicyDenied(String),
    DnsFailed(String),
}

async fn lookup_host_bounded(
    clean: &str,
    port: u16,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, String> {
    let lookup_fut = tokio::net::lookup_host((clean, port));
    let iter = if timeout.is_zero() {
        lookup_fut
            .await
            .map_err(|e| format!("DNS resolution failed for '{clean}': {e}"))?
    } else {
        tokio::time::timeout(timeout, lookup_fut)
            .await
            .map_err(|_| {
                format!(
                    "DNS resolution timed out for '{clean}' after {}ms",
                    timeout.as_millis()
                )
            })?
            .map_err(|e| format!("DNS resolution failed for '{clean}': {e}"))?
    };
    let addrs: Vec<SocketAddr> = iter.collect();
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for '{clean}'"));
    }
    Ok(addrs)
}

async fn resolve_and_validate_target(
    host: &str,
    port: u16,
    policy: &RwLock<ScopedNetworkPolicy>,
    once_domains: &RwLock<Vec<String>>,
    metadata_once: &std::sync::Mutex<std::collections::BTreeSet<String>>,
    metadata_bypass: &RwLock<std::collections::BTreeSet<String>>,
    resolve_timeout: Duration,
) -> Result<SocketAddr, TargetResolutionError> {
    let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    if clean.is_empty() || port == 0 {
        return Err(TargetResolutionError::PolicyDenied(
            "empty host or invalid port".to_owned(),
        ));
    }
    let metadata_approved =
        metadata_bypass_peek(metadata_once, metadata_bypass, clean).await;
    if metadata_approved {
        // Interactive HITL approved this metadata target; fall through to the policy checks.
    } else if is_cloud_metadata_host(clean) {
        return Err(TargetResolutionError::PolicyDenied(format!(
            "cloud metadata target '{clean}' is blocked"
        )));
    }

    let (allowed_domains, allowed_cidrs, allow_all) = {
        let guard = policy.read().await;
        (
            guard.allowed_domains.clone(),
            guard.allowed_cidrs.clone(),
            guard.allow_all,
        )
    };

    if let Ok(ip) = clean.parse::<IpAddr>() {
        if is_cloud_metadata_ip(ip) && !metadata_approved {
            return Err(TargetResolutionError::PolicyDenied(format!(
                "cloud metadata IP '{ip}' is blocked"
            )));
        }
        if allow_all || cidr_allowed(ip, &allowed_cidrs) || domain_allowed(clean, &allowed_domains)
        {
            if metadata_approved {
                consume_metadata_once(metadata_once, clean);
            }
            return Ok(SocketAddr::new(ip, port));
        }
        if consume_once_domain(clean, once_domains).await {
            return Ok(SocketAddr::new(ip, port));
        }
        if allowed_domains.is_empty() && allowed_cidrs.is_empty() {
            return Err(TargetResolutionError::PolicyDenied(
                "fail-closed: empty allowed_domains and allowed_cidrs".to_owned(),
            ));
        }
        return Err(TargetResolutionError::PolicyDenied(format!(
            "IP '{ip}' is outside allowed_cidrs"
        )));
    }

    if allow_all {
        let addrs = lookup_host_bounded(clean, port, resolve_timeout)
            .await
            .map_err(TargetResolutionError::DnsFailed)?;
        for addr in &addrs {
            if is_cloud_metadata_ip(addr.ip()) && !metadata_approved {
                return Err(TargetResolutionError::PolicyDenied(format!(
                    "resolved metadata IP '{}' blocked",
                    addr.ip()
                )));
            }
        }
        if metadata_approved {
            consume_metadata_once(metadata_once, clean);
        }
        return Ok(addrs[0]);
    }

    let mut matched_once = false;
    let domain_explicitly_allowed =
        !allowed_domains.is_empty() && domain_allowed(clean, &allowed_domains);
    if !domain_explicitly_allowed {
        if !allowed_domains.is_empty() {
            if consume_once_domain(clean, once_domains).await {
                matched_once = true;
            } else {
                return Err(TargetResolutionError::PolicyDenied(format!(
                    "domain '{clean}' is outside allowed_domains"
                )));
            }
        } else if allowed_cidrs.is_empty() {
            if consume_once_domain(clean, once_domains).await {
                matched_once = true;
            } else {
                return Err(TargetResolutionError::PolicyDenied(
                    "fail-closed: empty allowed_domains and allowed_cidrs".to_owned(),
                ));
            }
        }
    }

    let dns_err = |msg: String| {
        if domain_explicitly_allowed && allowed_cidrs.is_empty() {
            TargetResolutionError::DnsFailed(msg)
        } else {
            TargetResolutionError::PolicyDenied(msg)
        }
    };
    let addrs = lookup_host_bounded(clean, port, resolve_timeout)
        .await
        .map_err(dns_err)?;
    for addr in &addrs {
        if is_cloud_metadata_ip(addr.ip()) && !metadata_approved {
            return Err(TargetResolutionError::PolicyDenied(format!(
                "resolved metadata IP '{}' blocked",
                addr.ip()
            )));
        }
    }
    if metadata_approved {
        consume_metadata_once(metadata_once, clean);
    }
    if !matched_once
        && !allowed_cidrs.is_empty()
        && let Some(disallowed) = addrs.iter().find(|a| !cidr_allowed(a.ip(), &allowed_cidrs))
        && !consume_once_domain(clean, once_domains).await
    {
        return Err(TargetResolutionError::PolicyDenied(format!(
            "resolved IP '{}' outside allowed_cidrs",
            disallowed.ip()
        )));
    }
    Ok(addrs[0])
}

async fn handle_client(mut client: TcpStream, cfg: &ProxySharedState) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end = tokio::time::timeout(HEADER_READ_TIMEOUT, async {
        loop {
            let n = client.read(&mut tmp).await?;
            if n == 0 { return Ok::<Option<usize>, std::io::Error>(None); }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") { return Ok(Some(pos + 4)); }
            if buf.len() >= MAX_HEADER_BYTES { return Ok(None); }
        }
    }).await.ok().and_then(Result::ok).flatten();

    let Some(hdr_end) = header_end else { return send_http_err(&mut client, "400 Bad Request", "malformed proxy request").await; };
    let head = String::from_utf8_lossy(&buf[..hdr_end]);
    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else { return send_http_err(&mut client, "400 Bad Request", "missing request line").await; };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return send_http_err(&mut client, "400 Bad Request", "invalid request line").await;
    };
    let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    if !headers.iter().any(|l| l.split_once(':').is_some_and(|(k, v)| {
        k.trim().eq_ignore_ascii_case("proxy-authorization") && (v.trim() == cfg.expected_basic || v.trim() == cfg.expected_bearer)
    })) {
        client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"qioqio\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await?;
        return Ok(());
    }
    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_host_port(target, 443) else { return send_http_err(&mut client, "400 Bad Request", "invalid CONNECT target").await; };
        let addr = match resolve_and_validate_target(&host, port, &cfg.policy, &cfg.once_domains, cfg.metadata_once.as_ref(), &cfg.metadata_bypass, cfg.connect_timeout).await {
            Ok(a) => a,
            Err(TargetResolutionError::PolicyDenied(m)) => return deny_with_policy_block(&mut client, cfg, &host, port, &m).await,
            Err(TargetResolutionError::DnsFailed(m)) => return send_http_err(&mut client, "502 Bad Gateway", &m).await,
        };
        let Some(mut upstream) = enforce_guard_and_connect(&mut client, cfg, &host, port, addr).await? else {
            return Ok(());
        };
        cfg.circuit_breaker.record_success(&normalize_host(&host), port);
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        if hdr_end < buf.len() { upstream.write_all(&buf[hdr_end..]).await?; }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        return Ok(());
    }
    let Some((host, port, origin_path)) = parse_http_proxy_url(target) else { return send_http_err(&mut client, "400 Bad Request", "unsupported proxy URL").await; };
    let addr = match resolve_and_validate_target(&host, port, &cfg.policy, &cfg.once_domains, cfg.metadata_once.as_ref(), &cfg.metadata_bypass, cfg.connect_timeout).await {
        Ok(a) => a,
        Err(TargetResolutionError::PolicyDenied(m)) => return deny_with_policy_block(&mut client, cfg, &host, port, &m).await,
        Err(TargetResolutionError::DnsFailed(m)) => return send_http_err(&mut client, "502 Bad Gateway", &m).await,
    };
    let Some(mut upstream) = enforce_guard_and_connect(&mut client, cfg, &host, port, addr).await? else {
        return Ok(());
    };
    let out_req = build_forwarded_http_request(
        method,
        &origin_path,
        version,
        &headers,
        cfg.session_header.as_deref(),
    );
    upstream.write_all(out_req.as_bytes()).await?;
    if hdr_end < buf.len() { upstream.write_all(&buf[hdr_end..]).await?; }
    forward_plain_http(client, upstream, cfg, &host, port).await
}

async fn deny_with_policy_block(
    client: &mut TcpStream,
    cfg: &ProxySharedState,
    host: &str,
    port: u16,
    detail: &str,
) -> std::io::Result<()> {
    let reason = format_harness_policy_block(detail);
    let _ = cfg.blocked_tx.send(BlockedNetEvent {
        target: format!("{host}:{port}"),
        reason: reason.clone(),
        timestamp: Utc::now(),
    });
    send_http_err(client, "403 Forbidden", &reason).await
}

async fn connect_with_timeout(addr: SocketAddr, timeout: Duration) -> Result<TcpStream, String> {
    if timeout.is_zero() {
        return TcpStream::connect(addr).await.map_err(|e| e.to_string());
    }
    match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err(format!("connect timed out after {}ms", timeout.as_millis())),
    }
}

async fn enforce_guard_and_connect(
    client: &mut TcpStream,
    cfg: &ProxySharedState,
    host: &str,
    port: u16,
    addr: SocketAddr,
) -> std::io::Result<Option<TcpStream>> {
    let norm_host = normalize_host(host);
    if let Err(alert) = cfg.circuit_breaker.check_allowed(&norm_host, port) {
        let _ = cfg.blocked_tx.send(BlockedNetEvent {
            target: format!("{host}:{port}"),
            reason: alert.clone(),
            timestamp: Utc::now(),
        });
        send_http_err(client, "503 Service Unavailable", &alert).await?;
        return Ok(None);
    }
    match cfg.rate_limiter.acquire_wait(&norm_host) {
        Ok(wait) if !wait.is_zero() => {
            tokio::time::sleep(wait).await;
            if let Err(alert) = cfg.circuit_breaker.check_allowed(&norm_host, port) {
                let _ = cfg.blocked_tx.send(BlockedNetEvent {
                    target: format!("{host}:{port}"),
                    reason: alert.clone(),
                    timestamp: Utc::now(),
                });
                send_http_err(client, "503 Service Unavailable", &alert).await?;
                return Ok(None);
            }
        }
        Ok(_) => {}
        Err(retry) => {
            let secs = retry.as_secs().max(1);
            let body = format!("rate limit exceeded for '{norm_host}'; retry after {secs}s");
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: text/plain\r\nRetry-After: {secs}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            client.write_all(resp.as_bytes()).await?;
            return Ok(None);
        }
    }
    match connect_with_timeout(addr, cfg.connect_timeout).await {
        Ok(stream) => Ok(Some(stream)),
        Err(err_msg) => {
            if let Some(alert) = cfg.circuit_breaker.record_failure(&norm_host, port, &err_msg) {
                let _ = cfg.blocked_tx.send(BlockedNetEvent {
                    target: format!("{host}:{port}"),
                    reason: alert,
                    timestamp: Utc::now(),
                });
            }
            send_http_err(client, "502 Bad Gateway", &format!("upstream connect failed: {err_msg}")).await?;
            Ok(None)
        }
    }
}

async fn forward_plain_http(
    client: TcpStream,
    upstream: TcpStream,
    cfg: &ProxySharedState,
    host: &str,
    port: u16,
) -> std::io::Result<()> {
    let norm_host = normalize_host(host);
    let (mut cl_read, mut cl_write) = client.into_split();
    let (mut up_read, mut up_write) = upstream.into_split();
    let c2u = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut cl_read, &mut up_write).await;
        let _ = up_write.shutdown().await;
    });

    let mut status_buf = Vec::with_capacity(256);
    let mut status_checked = false;
    let mut is_502 = false;
    let mut read_err = false;
    let mut tmp_up = [0u8; 4096];
    loop {
        match up_read.read(&mut tmp_up).await {
            Ok(0) => break,
            Ok(n) => {
                if !status_checked {
                    status_buf.extend_from_slice(&tmp_up[..n]);
                    if status_buf.contains(&b'\n') || status_buf.len() >= 256 {
                        is_502 = parse_http_status_code(&status_buf) == Some(502);
                        status_checked = true;
                    }
                }
                if cl_write.write_all(&tmp_up[..n]).await.is_err() {
                    break;
                }
            }
            Err(_) => {
                read_err = true;
                break;
            }
        }
    }
    if !status_checked && !status_buf.is_empty() {
        is_502 = parse_http_status_code(&status_buf) == Some(502);
    }
    if is_502 || (read_err && status_buf.is_empty()) {
        let reason = if is_502 { "upstream HTTP 502" } else { "upstream read error" };
        if let Some(alert) = cfg.circuit_breaker.record_failure(&norm_host, port, reason) {
            let _ = cfg.blocked_tx.send(BlockedNetEvent {
                target: format!("{host}:{port}"),
                reason: alert,
                timestamp: Utc::now(),
            });
        }
    } else if !status_buf.is_empty() {
        cfg.circuit_breaker.record_success(&norm_host, port);
    }
    let _ = cl_write.shutdown().await;
    c2u.abort();
    Ok(())
}

async fn send_http_err(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(resp.as_bytes()).await
}

fn split_host_port(raw: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = raw.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((host.to_owned(), port));
    }
    match raw.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_owned(), p.parse::<u16>().ok()?)),
        _ => Some((raw.to_owned(), default_port)),
    }
}

fn parse_http_proxy_url(raw: &str) -> Option<(String, u16, String)> {
    let rest = raw.strip_prefix("http://").or_else(|| raw.strip_prefix("HTTP://"))?;
    let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    let (host, port) = split_host_port(authority, 80)?;
    Some((host, port, path.to_owned()))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let (b0, b1, b2) = (chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(b2 & 0x3f) as usize] as char } else { '=' });
    }
    out
}
