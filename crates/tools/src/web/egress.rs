//! Hop-by-hop web egress policy, SSRF/private-IP/cloud-metadata validation,
//! redirect-safe HTTP fetching, and optional `ScopedNetProxy` routing.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use ipnet::IpNet;
use qioqio_sandbox::{
    cidr_allowed, domain_allowed, is_cloud_metadata_host, is_cloud_metadata_ip,
};
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Proxy, StatusCode};
use url::Url;

pub const MAX_URL_CHARS: usize = 8_192;
pub const DEFAULT_MAX_FETCH_BYTES: usize = 10_485_760;
pub const DEFAULT_FETCH_TIMEOUT_SECS: u64 = 20;
pub const DEFAULT_DNS_TIMEOUT_SECS: u64 = 4;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 4;
pub const DEFAULT_MAX_REDIRECTS: usize = 5;
pub const DEFAULT_USER_AGENT: &str = "qioqio-harness-research/1.0";

/// Outbound network egress policy enforced for all web research tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebEgressPolicy {
    /// All outbound HTTP(S) traffic is forbidden.
    Offline,
    /// Only explicitly whitelisted domains and/or CIDRs are permitted (cloud metadata remains hard-blocked).
    ScopedWhitelist {
        allowed_domains: Vec<String>,
        allowed_cidrs: Vec<IpNet>,
    },
    /// Public internet access with SSRF protection: blocks loopback, RFC1918, CGNAT, ULA,
    /// link-local, cloud metadata IPs/hosts, and configured `blocked_domains`.
    /// `allow_loopback_hosts` exists strictly for controlled local/mock endpoints.
    GuardedPublic {
        blocked_domains: Vec<String>,
        allow_loopback_hosts: Vec<String>,
    },
}

impl Default for WebEgressPolicy {
    fn default() -> Self {
        Self::GuardedPublic {
            blocked_domains: Vec::new(),
            allow_loopback_hosts: Vec::new(),
        }
    }
}

/// Configuration options for a guarded HTTP GET operation.
#[derive(Clone, Debug)]
pub struct GuardedHttpOptions {
    pub timeout: Duration,
    pub max_bytes: usize,
    pub max_redirects: usize,
    pub proxy_url: Option<String>,
    pub user_agent: String,
    pub extra_headers: HeaderMap,
}

impl Default for GuardedHttpOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_FETCH_TIMEOUT_SECS),
            max_bytes: DEFAULT_MAX_FETCH_BYTES,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            proxy_url: None,
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            extra_headers: HeaderMap::new(),
        }
    }
}

/// Response returned by [`guarded_http_get`].
#[derive(Clone, Debug)]
pub struct GuardedHttpResponse {
    pub status: StatusCode,
    pub final_url: Url,
    pub content_type: Option<String>,
    pub body_bytes: Vec<u8>,
    pub truncated: bool,
    pub redirect_hops: usize,
}

/// Errors produced by [`validate_url_and_resolve`] or [`guarded_http_get`].
#[derive(Debug, thiserror::Error)]
pub enum EgressHttpError {
    #[error("egress policy blocked '{url}': {reason}")]
    Blocked { url: String, reason: String },
    #[error("invalid URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("too many redirects (exceeded max {max_redirects})")]
    TooManyRedirects { max_redirects: usize },
    #[error("DNS resolution failed for '{host}': {reason}")]
    DnsFailed { host: String, reason: String },
    #[error("HTTP transport error for '{url}': {reason}")]
    Transport { url: String, reason: String },
}

/// Returns `true` if `ip` is loopback, private (RFC1918), CGNAT (`100.64.0.0/10`),
/// IPv6 ULA (`fc00::/7`), link-local, unspecified, multicast, broadcast, or cloud metadata.
pub fn is_private_or_reserved_ip(ip: IpAddr) -> bool {
    if is_cloud_metadata_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => is_private_or_reserved_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_cloud_metadata_ip(IpAddr::V4(mapped))
                    || is_private_or_reserved_v4(mapped);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ipv6_ula(v6)
                || is_ipv6_link_local(v6)
                || is_ipv6_documentation(v6)
        }
    }
}

fn is_private_or_reserved_v4(v4: Ipv4Addr) -> bool {
    let oct = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        // Shared address space / CGNAT: 100.64.0.0/10
        || (oct[0] == 100 && (oct[1] & 0b1100_0000) == 64)
        // Reserved / benchmarking / IETF protocol assignments
        || oct[0] == 0
        || (oct[0] == 198 && (oct[1] == 18 || oct[1] == 19))
        || oct[0] >= 240
}

fn is_ipv6_ula(v6: Ipv6Addr) -> bool {
    // fc00::/7
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_ipv6_link_local(v6: Ipv6Addr) -> bool {
    // fe80::/10
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_ipv6_documentation(v6: Ipv6Addr) -> bool {
    // 2001:db8::/32
    v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8
}

/// Validates syntactic URL constraints (length, http/https scheme, no embedded userinfo,
/// non-empty host) without performing network I/O.
pub fn parse_and_validate_url_syntax(raw: &str) -> Result<Url, EgressHttpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EgressHttpError::InvalidUrl {
            url: raw.to_owned(),
            reason: "URL must not be empty".to_owned(),
        });
    }
    if trimmed.chars().count() > MAX_URL_CHARS {
        return Err(EgressHttpError::InvalidUrl {
            url: trimmed.chars().take(120).collect(),
            reason: format!("URL exceeds maximum length of {MAX_URL_CHARS} characters"),
        });
    }
    let parsed = Url::parse(trimmed).map_err(|err| EgressHttpError::InvalidUrl {
        url: trimmed.to_owned(),
        reason: err.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(EgressHttpError::Blocked {
            url: parsed.to_string(),
            reason: format!("unsupported URL scheme '{}' (only http/https allowed)", parsed.scheme()),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(EgressHttpError::Blocked {
            url: redact_url_userinfo(&parsed),
            reason: "embedded URL credentials (userinfo) are forbidden".to_owned(),
        });
    }
    if parsed.host_str().map(str::trim).is_none_or(str::is_empty) {
        return Err(EgressHttpError::InvalidUrl {
            url: parsed.to_string(),
            reason: "URL is missing a host".to_owned(),
        });
    }
    Ok(parsed)
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn redact_url_userinfo(url: &Url) -> String {
    let mut copy = url.clone();
    let _ = copy.set_username("");
    let _ = copy.set_password(None);
    copy.to_string()
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

tokio::task_local! {
    static APPROVED_EGRESS_URLS: Vec<String>;
}

/// Runs `run` with a task-local one-shot web-egress approval for `url` (granted after the
/// operator explicitly confirmed a High-Risk HITL card for a policy-blocked URL).
pub async fn with_approved_egress_url<F: Future>(url: String, run: F) -> F::Output {
    APPROVED_EGRESS_URLS.scope(vec![url], run).await
}

/// Returns `true` when `key` (URL string or capability token like `"web_search"`) matches
/// an active task-local one-shot HITL egress grant.
pub fn is_egress_key_approved(key: &str) -> bool {
    APPROVED_EGRESS_URLS
        .try_with(|urls| {
            urls.iter().any(|u| {
                if u == key {
                    return true;
                }
                let Ok(approved) = Url::parse(u) else {
                    return false;
                };
                let Ok(candidate) = Url::parse(key) else {
                    return false;
                };
                approved.origin() == candidate.origin()
                    && (approved.path() == "/"
                        || candidate.path() == approved.path()
                        || candidate
                            .path()
                            .starts_with(&format!("{}/", approved.path().trim_end_matches('/'))))
            })
        })
        .unwrap_or(false)
}

/// Returns `true` when `url` matches an active task-local one-shot HITL egress grant.
pub fn is_egress_url_approved(url: &Url) -> bool {
    is_egress_key_approved(url.as_str())
}

/// Validates a URL against static `policy` rules (scheme, userinfo, cloud metadata hosts,
/// blocked/allowed domains, literal private/loopback/reserved IPs) WITHOUT performing local
/// container DNS resolution. Used before server-side URL readers (`deepseek_read_url`) so
/// gateway-only environments without public local DNS still delegate resolution to the provider.
pub fn validate_url_static_policy(url: &Url, policy: &WebEgressPolicy) -> Result<(), EgressHttpError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: format!("unsupported URL scheme '{}'", url.scheme()),
        });
    }
    if is_egress_url_approved(url) {
        return Ok(());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EgressHttpError::Blocked {
            url: redact_url_userinfo(url),
            reason: "embedded URL credentials (userinfo) are forbidden".to_owned(),
        });
    }
    let Some(raw_host) = url.host_str() else {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "missing host".to_owned(),
        });
    };
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "empty host".to_owned(),
        });
    }
    if url.port_or_known_default().is_none() {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "cannot determine port".to_owned(),
        });
    }

    if is_cloud_metadata_host(&host) {
        return Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: format!("cloud metadata host '{host}' is hard-blocked"),
        });
    }

    match policy {
        WebEgressPolicy::Offline => Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: "outbound web access is disabled by offline egress policy".to_owned(),
        }),
        WebEgressPolicy::ScopedWhitelist {
            allowed_domains,
            allowed_cidrs,
        } => {
            if let Ok(ip) = host.parse::<IpAddr>() {
                if is_cloud_metadata_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("cloud metadata IP '{ip}' is hard-blocked"),
                    });
                }
                if cidr_allowed(ip, allowed_cidrs) || domain_allowed(&host, allowed_domains) {
                    return Ok(());
                }
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("IP '{ip}' is outside scoped whitelist"),
                });
            }
            if !allowed_domains.is_empty() && !domain_allowed(&host, allowed_domains) {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("domain '{host}' is outside scoped allowed_domains"),
                });
            }
            if allowed_domains.is_empty() && allowed_cidrs.is_empty() {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: "scoped whitelist has no allowed_domains or allowed_cidrs".to_owned(),
                });
            }
            Ok(())
        }
        WebEgressPolicy::GuardedPublic {
            blocked_domains,
            allow_loopback_hosts,
        } => {
            if domain_allowed(&host, blocked_domains) {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("domain '{host}' is in blocked_domains"),
                });
            }
            let loopback_allowed = domain_allowed(&host, allow_loopback_hosts);
            if let Ok(ip) = host.parse::<IpAddr>() {
                if is_cloud_metadata_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("cloud metadata IP '{ip}' is hard-blocked"),
                    });
                }
                if loopback_allowed && is_loopback_ip(ip) {
                    return Ok(());
                }
                if is_private_or_reserved_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("private/loopback/reserved IP '{ip}' is blocked"),
                    });
                }
                return Ok(());
            }
            if (host == "localhost" || host.ends_with(".localhost")) && !loopback_allowed {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("loopback host '{host}' is blocked"),
                });
            }
            Ok(())
        }
    }
}

/// Validates a URL against `policy` and resolves its DNS addresses, validating every
/// resolved IP address against SSRF, private/reserved ranges, and cloud metadata blocks.
pub async fn validate_url_and_resolve(
    url: &Url,
    policy: &WebEgressPolicy,
) -> Result<Vec<SocketAddr>, EgressHttpError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: format!("unsupported URL scheme '{}'", url.scheme()),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EgressHttpError::Blocked {
            url: redact_url_userinfo(url),
            reason: "embedded URL credentials (userinfo) are forbidden".to_owned(),
        });
    }
    let Some(raw_host) = url.host_str() else {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "missing host".to_owned(),
        });
    };
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "empty host".to_owned(),
        });
    }
    let Some(port) = url.port_or_known_default() else {
        return Err(EgressHttpError::InvalidUrl {
            url: url.to_string(),
            reason: "cannot determine port".to_owned(),
        });
    };

    if is_egress_url_approved(url) {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        return resolve_host_addrs(&host, port).await;
    }

    // Cloud metadata hosts are ALWAYS hard-blocked regardless of policy.
    if is_cloud_metadata_host(&host) {
        return Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: format!("cloud metadata host '{host}' is hard-blocked"),
        });
    }

    match policy {
        WebEgressPolicy::Offline => Err(EgressHttpError::Blocked {
            url: url.to_string(),
            reason: "outbound web access is disabled by offline egress policy".to_owned(),
        }),
        WebEgressPolicy::ScopedWhitelist {
            allowed_domains,
            allowed_cidrs,
        } => {
            if let Ok(ip) = host.parse::<IpAddr>() {
                if is_cloud_metadata_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("cloud metadata IP '{ip}' is hard-blocked"),
                    });
                }
                if cidr_allowed(ip, allowed_cidrs) || domain_allowed(&host, allowed_domains) {
                    return Ok(vec![SocketAddr::new(ip, port)]);
                }
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("IP '{ip}' is outside scoped whitelist"),
                });
            }

            if !allowed_domains.is_empty() && !domain_allowed(&host, allowed_domains) {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("domain '{host}' is outside scoped allowed_domains"),
                });
            }
            if allowed_domains.is_empty() && allowed_cidrs.is_empty() {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: "scoped whitelist has no allowed_domains or allowed_cidrs".to_owned(),
                });
            }

            let addrs = resolve_host_addrs(&host, port).await?;
            for addr in &addrs {
                if is_cloud_metadata_ip(addr.ip()) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("resolved cloud metadata IP '{}' is hard-blocked", addr.ip()),
                    });
                }
                if !allowed_cidrs.is_empty() && !cidr_allowed(addr.ip(), allowed_cidrs) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!(
                            "resolved IP '{}' for '{host}' is outside scoped allowed_cidrs",
                            addr.ip()
                        ),
                    });
                }
            }
            Ok(addrs)
        }
        WebEgressPolicy::GuardedPublic {
            blocked_domains,
            allow_loopback_hosts,
        } => {
            if domain_allowed(&host, blocked_domains) {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("domain '{host}' is in blocked_domains"),
                });
            }
            let loopback_allowed = domain_allowed(&host, allow_loopback_hosts);

            if let Ok(ip) = host.parse::<IpAddr>() {
                if is_cloud_metadata_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("cloud metadata IP '{ip}' is hard-blocked"),
                    });
                }
                if loopback_allowed && is_loopback_ip(ip) {
                    return Ok(vec![SocketAddr::new(ip, port)]);
                }
                if is_private_or_reserved_ip(ip) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("private/loopback/reserved IP '{ip}' is blocked"),
                    });
                }
                return Ok(vec![SocketAddr::new(ip, port)]);
            }

            if (host == "localhost" || host.ends_with(".localhost")) && !loopback_allowed {
                return Err(EgressHttpError::Blocked {
                    url: url.to_string(),
                    reason: format!("loopback host '{host}' is blocked"),
                });
            }

            let addrs = resolve_host_addrs(&host, port).await?;
            for addr in &addrs {
                if is_cloud_metadata_ip(addr.ip()) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!("resolved cloud metadata IP '{}' is hard-blocked", addr.ip()),
                    });
                }
                if loopback_allowed && is_loopback_ip(addr.ip()) {
                    continue;
                }
                if is_private_or_reserved_ip(addr.ip()) {
                    return Err(EgressHttpError::Blocked {
                        url: url.to_string(),
                        reason: format!(
                            "resolved private/loopback/reserved IP '{}' for '{host}' is blocked",
                            addr.ip()
                        ),
                    });
                }
            }
            Ok(addrs)
        }
    }
}

async fn resolve_host_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, EgressHttpError> {
    let lookup = tokio::time::timeout(
        Duration::from_secs(DEFAULT_DNS_TIMEOUT_SECS),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| EgressHttpError::DnsFailed {
        host: host.to_owned(),
        reason: format!(
            "DNS lookup timed out after {DEFAULT_DNS_TIMEOUT_SECS}s (network unreachable or DNS blackholed)"
        ),
    })?;
    let addrs: Vec<SocketAddr> = lookup
        .map_err(|err| EgressHttpError::DnsFailed {
            host: host.to_owned(),
            reason: err.to_string(),
        })?
        .collect();
    if addrs.is_empty() {
        return Err(EgressHttpError::DnsFailed {
            host: host.to_owned(),
            reason: "DNS lookup returned zero addresses".to_owned(),
        });
    }
    Ok(addrs)
}

fn origin_tuple(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().map(normalize_host).unwrap_or_default(),
        url.port_or_known_default(),
    )
}

fn build_hop_client(
    host: &str,
    resolved_addrs: &[SocketAddr],
    opts: &GuardedHttpOptions,
) -> Result<Client, EgressHttpError> {
    let connect_timeout = opts
        .timeout
        .min(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS));
    let mut builder = Client::builder()
        .redirect(RedirectPolicy::none())
        .connect_timeout(connect_timeout)
        .timeout(opts.timeout)
        .user_agent(&opts.user_agent);

    if let Some(proxy_url) = opts.proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = Proxy::all(proxy_url).map_err(|err| EgressHttpError::Transport {
            url: proxy_url.to_owned(),
            reason: format!("invalid proxy URL: {err}"),
        })?;
        builder = builder.proxy(proxy);
    } else {
        builder = builder.no_proxy();
        if host.parse::<IpAddr>().is_err() && !resolved_addrs.is_empty() {
            builder = builder.resolve_to_addrs(host, resolved_addrs);
        }
    }

    builder.build().map_err(|err| EgressHttpError::Transport {
        url: host.to_owned(),
        reason: err.to_string(),
    })
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Performs an HTTP(S) GET with hop-by-hop DNS/IP validation, bounded redirect following,
/// cross-origin `Authorization`/`Cookie` header stripping, and streaming byte cap enforcement.
pub async fn guarded_http_get(
    raw_url: &str,
    policy: &WebEgressPolicy,
    opts: &GuardedHttpOptions,
) -> Result<GuardedHttpResponse, EgressHttpError> {
    let mut current_url = parse_and_validate_url_syntax(raw_url)?;
    let initial_origin = origin_tuple(&current_url);
    let mut active_headers = opts.extra_headers.clone();

    for hop in 0..=opts.max_redirects {
        let addrs = validate_url_and_resolve(&current_url, policy).await?;
        let host = current_url
            .host_str()
            .map(normalize_host)
            .unwrap_or_default();
        let client = build_hop_client(&host, &addrs, opts)?;

        let mut req = client.get(current_url.clone());
        for (name, value) in &active_headers {
            req = req.header(name, value);
        }
        let mut resp = req.send().await.map_err(|err| EgressHttpError::Transport {
            url: current_url.to_string(),
            reason: err.to_string(),
        })?;

        let status = resp.status();
        if is_redirect_status(status)
            && let Some(loc_val) = resp.headers().get(LOCATION)
        {
            if hop == opts.max_redirects {
                return Err(EgressHttpError::TooManyRedirects {
                    max_redirects: opts.max_redirects,
                });
            }
            let loc_str = loc_val.to_str().map_err(|err| EgressHttpError::InvalidUrl {
                url: current_url.to_string(),
                reason: format!("invalid redirect Location header: {err}"),
            })?;
            let next_url =
                current_url
                    .join(loc_str)
                    .map_err(|err| EgressHttpError::InvalidUrl {
                        url: loc_str.to_owned(),
                        reason: format!("malformed redirect Location: {err}"),
                    })?;
            // Validate syntax of redirect target before next hop.
            let next_url = parse_and_validate_url_syntax(next_url.as_str())?;
            if origin_tuple(&next_url) != initial_origin {
                strip_sensitive_cross_origin_headers(&mut active_headers);
            }
            current_url = next_url;
            continue;
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let max_bytes = opts.max_bytes.max(1);
        let mut body_bytes = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = resp.chunk().await.map_err(|err| EgressHttpError::Transport {
            url: current_url.to_string(),
            reason: err.to_string(),
        })? {
            if body_bytes.len().saturating_add(chunk.len()) > max_bytes {
                let remaining = max_bytes.saturating_sub(body_bytes.len());
                body_bytes.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            body_bytes.extend_from_slice(&chunk);
        }

        return Ok(GuardedHttpResponse {
            status,
            final_url: current_url,
            content_type,
            body_bytes,
            truncated,
            redirect_hops: hop,
        });
    }

    Err(EgressHttpError::TooManyRedirects {
        max_redirects: opts.max_redirects,
    })
}

/// Removes `Authorization`, `Cookie`, and `Proxy-Authorization` headers on cross-origin redirects.
pub fn strip_sensitive_cross_origin_headers(headers: &mut HeaderMap) {
    headers.remove(AUTHORIZATION);
    headers.remove(COOKIE);
    headers.remove(reqwest::header::PROXY_AUTHORIZATION);
}

/// Helper to insert an arbitrary header pair safely.
pub fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(k), Ok(v)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        headers.insert(k, v);
    }
}
