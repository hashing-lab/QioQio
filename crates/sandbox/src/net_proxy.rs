use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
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
}

#[derive(Debug)]
pub struct ScopedNetProxy {
    port: u16,
    token: String,
    policy: Arc<RwLock<ScopedNetworkPolicy>>,
    once_domains: Arc<RwLock<Vec<String>>>,
    blocked_tx: broadcast::Sender<BlockedNetEvent>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
}

struct ProxySharedState {
    policy: Arc<RwLock<ScopedNetworkPolicy>>,
    once_domains: Arc<RwLock<Vec<String>>>,
    blocked_tx: broadcast::Sender<BlockedNetEvent>,
    expected_basic: String,
    expected_bearer: String,
}

impl ScopedNetProxy {
    pub async fn start(policy: ScopedNetworkPolicy) -> CoreResult<Self> {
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
        let shared = Arc::new(ProxySharedState {
            policy: Arc::clone(&policy_lock),
            once_domains: Arc::clone(&once_domains),
            blocked_tx: blocked_tx.clone(),
            expected_basic,
            expected_bearer,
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
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || (v6.segments()[0] & 0xffc0) == 0xfe80 || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254),
            |mapped| mapped.is_link_local(),
        ),
    }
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

async fn resolve_and_validate_target(
    host: &str,
    port: u16,
    policy: &RwLock<ScopedNetworkPolicy>,
    once_domains: &RwLock<Vec<String>>,
) -> Result<SocketAddr, String> {
    let clean = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    if clean.is_empty() || port == 0 {
        return Err("empty host or invalid port".to_owned());
    }
    if is_cloud_metadata_host(clean) {
        return Err(format!("cloud metadata target '{clean}' is blocked"));
    }

    let (allowed_domains, allowed_cidrs) = {
        let guard = policy.read().await;
        (guard.allowed_domains.clone(), guard.allowed_cidrs.clone())
    };

    if let Ok(ip) = clean.parse::<IpAddr>() {
        if is_cloud_metadata_ip(ip) {
            return Err(format!("cloud metadata IP '{ip}' is blocked"));
        }
        if cidr_allowed(ip, &allowed_cidrs) || domain_allowed(clean, &allowed_domains) {
            return Ok(SocketAddr::new(ip, port));
        }
        if consume_once_domain(clean, once_domains).await {
            return Ok(SocketAddr::new(ip, port));
        }
        if allowed_domains.is_empty() && allowed_cidrs.is_empty() {
            return Err("fail-closed: empty allowed_domains and allowed_cidrs".to_owned());
        }
        return Err(format!("IP '{ip}' is outside allowed_cidrs"));
    }

    let mut matched_once = false;
    let domain_explicitly_allowed =
        !allowed_domains.is_empty() && domain_allowed(clean, &allowed_domains);
    if !domain_explicitly_allowed {
        if !allowed_domains.is_empty() {
            if consume_once_domain(clean, once_domains).await {
                matched_once = true;
            } else {
                return Err(format!("domain '{clean}' is outside allowed_domains"));
            }
        } else if allowed_cidrs.is_empty() {
            if consume_once_domain(clean, once_domains).await {
                matched_once = true;
            } else {
                return Err("fail-closed: empty allowed_domains and allowed_cidrs".to_owned());
            }
        }
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((clean, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{clean}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for '{clean}'"));
    }
    for addr in &addrs {
        if is_cloud_metadata_ip(addr.ip()) {
            return Err(format!("resolved metadata IP '{}' blocked", addr.ip()));
        }
    }
    if !matched_once
        && !allowed_cidrs.is_empty()
        && let Some(disallowed) = addrs.iter().find(|a| !cidr_allowed(a.ip(), &allowed_cidrs))
        && !consume_once_domain(clean, once_domains).await
    {
        return Err(format!("resolved IP '{}' outside allowed_cidrs", disallowed.ip()));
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
        let addr = match resolve_and_validate_target(&host, port, &cfg.policy, &cfg.once_domains).await {
            Ok(a) => a,
            Err(m) => {
                let _ = cfg.blocked_tx.send(BlockedNetEvent {
                    target: format!("{host}:{port}"),
                    reason: m.clone(),
                    timestamp: Utc::now(),
                });
                return send_http_err(&mut client, "403 Forbidden", &m).await;
            }
        };
        let Ok(mut upstream) = TcpStream::connect(addr).await else { return send_http_err(&mut client, "502 Bad Gateway", "upstream connect failed").await; };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        if hdr_end < buf.len() { upstream.write_all(&buf[hdr_end..]).await?; }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        return Ok(());
    }
    let Some((host, port, origin_path)) = parse_http_proxy_url(target) else { return send_http_err(&mut client, "400 Bad Request", "unsupported proxy URL").await; };
    let addr = match resolve_and_validate_target(&host, port, &cfg.policy, &cfg.once_domains).await {
        Ok(a) => a,
        Err(m) => {
            let _ = cfg.blocked_tx.send(BlockedNetEvent {
                target: format!("{host}:{port}"),
                reason: m.clone(),
                timestamp: Utc::now(),
            });
            return send_http_err(&mut client, "403 Forbidden", &m).await;
        }
    };
    let Ok(mut upstream) = TcpStream::connect(addr).await else { return send_http_err(&mut client, "502 Bad Gateway", "upstream connect failed").await; };
    let mut out_req = format!("{method} {origin_path} {version}\r\n");
    for h in headers {
        let name = h.split(':').next().unwrap_or("").trim();
        if !matches!(name.to_ascii_lowercase().as_str(), "proxy-authorization" | "proxy-connection" | "connection") {
            out_req.push_str(h);
            out_req.push_str("\r\n");
        }
    }
    out_req.push_str("Connection: close\r\n\r\n");
    upstream.write_all(out_req.as_bytes()).await?;
    if hdr_end < buf.len() { upstream.write_all(&buf[hdr_end..]).await?; }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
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
