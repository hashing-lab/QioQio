//! URL, domain sensitivity, Antigravity compliance, and payload sanitization guards
//! shared by `ExtensionResearchBroker`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Supported Web AI site identifiers (Antigravity / `agy` is strictly excluded).
pub const ALLOWED_WEB_AI_SITES: &[&str] = &[
    "deepseek",
    "perplexity",
    "kimi",
    "chatgpt",
    "claude",
    "gemini",
    "qwen",
    "doubao",
    "yuanbao",
    "grok",
];

/// Supported SERP engine identifiers.
pub const ALLOWED_SERP_ENGINES: &[&str] = &["google", "bing", "duckduckgo"];

const INTERNAL_TLDS: &[&str] = &[".corp", ".internal", ".lan", ".local", ".home.arpa"];

const SENSITIVE_MAIL_HOSTS: &[&str] = &[
    "outlook.live.com",
    "outlook.office.com",
    "outlook.office365.com",
    "mail.google.com",
    "mail.qq.com",
    "mail.163.com",
    "gmail.com",
];

const SENSITIVE_CLOUD_HOSTS: &[&str] = &[
    "console.aws.amazon.com",
    "console.cloud.google.com",
    "portal.azure.com",
    "dash.cloudflare.com",
    "ram.console.aliyun.com",
];

const SENSITIVE_VAULT_HOSTS: &[&str] = &["vault.bitwarden.com", "my.1password.com"];

const SENSITIVE_PAYMENT_HOSTS: &[&str] = &["paypal.com", "stripe.com", "alipay.com"];

/// Classification of URL/domain policy rejections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlGuardError {
    Antigravity { domain: String },
    HardBlocked { domain: String, reason: String },
    SensitiveDomain { domain: String, reason: String },
}

/// Returns `true` for forbidden Antigravity identifiers.
#[must_use]
pub fn is_forbidden_web_ai_site(site: &str) -> bool {
    let norm = site.trim().to_ascii_lowercase();
    norm == "agy" || norm == "antigravity" || norm.contains("antigravity")
}

fn is_antigravity_host(host: &str) -> bool {
    host.contains("antigravity") || host.split('.').any(|label| label == "agy")
}

/// Enforce hard-block (loopback/RFC1918/metadata/non-HTTP(S)/Antigravity) and
/// high-sensitivity domain/path guards.
pub fn check_target_url(
    raw_url: &str,
    allowed_sensitive_domains: &[String],
) -> Result<String, UrlGuardError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(UrlGuardError::HardBlocked {
            domain: String::new(),
            reason: "invalid or empty URL".to_string(),
        });
    }

    let Some((scheme_raw, after_colon)) = trimmed.split_once(':') else {
        return Err(UrlGuardError::HardBlocked {
            domain: String::new(),
            reason: "URL missing scheme".to_string(),
        });
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(UrlGuardError::HardBlocked {
            domain: scheme.clone(),
            reason: format!("non-HTTP(S) scheme '{scheme}' is blocked"),
        });
    }

    let Some(rest) = after_colon.strip_prefix("//") else {
        return Err(UrlGuardError::HardBlocked {
            domain: String::new(),
            reason: "malformed HTTP(S) URL".to_string(),
        });
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(UrlGuardError::HardBlocked {
            domain: authority.to_string(),
            reason: "URL authority missing or contains embedded credentials".to_string(),
        });
    }

    let raw_host = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, _)) = after_open.split_once(']') else {
            return Err(UrlGuardError::HardBlocked {
                domain: authority.to_string(),
                reason: "malformed IPv6 host".to_string(),
            });
        };
        ipv6
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = raw_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(UrlGuardError::HardBlocked {
            domain: String::new(),
            reason: "URL host is empty".to_string(),
        });
    }

    if is_antigravity_host(&host) {
        return Err(UrlGuardError::Antigravity { domain: host });
    }

    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "metadata.google.internal"
        || host == "metadata.goog"
    {
        return Err(UrlGuardError::HardBlocked {
            domain: host,
            reason: "loopback or cloud metadata host is blocked".to_string(),
        });
    }

    if let Some(ip) = parse_ip_host(&host)
        && is_hard_blocked_ip(ip)
    {
        return Err(UrlGuardError::HardBlocked {
            domain: host,
            reason: "private, loopback, link-local, or cloud metadata IP is blocked".to_string(),
        });
    }

    let path = rest[authority_end..]
        .split(['?', '#'])
        .next()
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
        .to_ascii_lowercase();

    if !is_domain_allowlisted(&host, allowed_sensitive_domains)
        && let Some(reason) = sensitive_domain_or_path_reason(&host, &path)
    {
        return Err(UrlGuardError::SensitiveDomain {
            domain: host,
            reason: reason.to_string(),
        });
    }

    Ok(host)
}

fn parse_ip_host(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    if host.bytes().all(|b| b.is_ascii_digit())
        && let Ok(num) = host.parse::<u32>()
    {
        return Some(IpAddr::V4(Ipv4Addr::from(num)));
    }
    None
}

fn is_hard_blocked_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
}

fn is_hard_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    let first = ip.segments()[0];
    if (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00 {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped().or_else(|| ip.to_ipv4()) {
        return is_hard_blocked_ipv4(v4);
    }
    false
}

fn is_hard_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_hard_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_hard_blocked_ipv6(v6),
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn is_domain_allowlisted(host: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|entry| {
        let norm = entry.trim().trim_end_matches('.').to_ascii_lowercase();
        !norm.is_empty() && host_matches_domain(host, &norm)
    })
}

fn sensitive_domain_or_path_reason(host: &str, path: &str) -> Option<&'static str> {
    if INTERNAL_TLDS.iter().any(|tld| host.ends_with(tld)) {
        return Some("internal network TLD requires explicit approval");
    }
    if host.starts_with("mail.")
        || SENSITIVE_MAIL_HOSTS.iter().any(|d| host_matches_domain(host, d))
    {
        return Some("mail service domain requires explicit approval");
    }
    if SENSITIVE_CLOUD_HOSTS.iter().any(|d| host_matches_domain(host, d)) {
        return Some("cloud management console requires explicit approval");
    }
    if SENSITIVE_VAULT_HOSTS.iter().any(|d| host_matches_domain(host, d)) {
        return Some("password manager domain requires explicit approval");
    }
    if host.starts_with("bank")
        || host.contains(".bank")
        || SENSITIVE_PAYMENT_HOSTS.iter().any(|d| host_matches_domain(host, d))
    {
        return Some("banking or payment domain requires explicit approval");
    }
    if path == "/billing"
        || path.starts_with("/billing/")
        || path.contains("/settings/tokens")
        || path.contains("/settings/keys")
        || path.contains("/account/security")
    {
        return Some("account security or billing path requires explicit approval");
    }
    None
}

/// Filter reported Web AI site IDs against the non-Antigravity allowlist.
#[must_use]
pub fn sanitize_web_ai_sites(sites: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in sites {
        let norm = raw.trim().to_ascii_lowercase();
        if !is_forbidden_web_ai_site(&norm)
            && ALLOWED_WEB_AI_SITES.contains(&norm.as_str())
            && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    out
}

/// Strip ASCII control characters (preserving `\n`, `\r`, `\t`) and invisible bidi/zero-width chars.
#[must_use]
pub fn sanitize_text(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        let is_forbidden_ctrl = (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
            || matches!(
                ch,
                '\u{200B}'
                    | '\u{200C}'
                    | '\u{200D}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            );
        if is_forbidden_ctrl {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_guard_blocks_intranet_metadata_schemes_and_antigravity() {
        for blocked in [
            "http://127.0.0.1:18082/api/health",
            "http://localhost:3000/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/secret",
            "http://10.0.0.5/internal",
            "http://172.16.4.1/",
            "http://192.168.1.1/admin",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.100.100.200/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "https://metadata.goog/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "chrome://settings",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
        ] {
            let err = check_target_url(blocked, &["127.0.0.1".into()]).unwrap_err();
            assert!(
                matches!(err, UrlGuardError::HardBlocked { .. }),
                "expected HardBlocked for {blocked}, got {err:?}"
            );
        }

        for agy in [
            "https://antigravity.google/",
            "https://api.antigravity.dev/v1",
            "https://agy.example.com/",
        ] {
            let err = check_target_url(agy, &["antigravity.google".into()]).unwrap_err();
            assert!(
                matches!(err, UrlGuardError::Antigravity { .. }),
                "expected Antigravity for {agy}, got {err:?}"
            );
        }
        assert!(is_forbidden_web_ai_site("antigravity"));
        assert!(is_forbidden_web_ai_site("AGY"));
        assert!(!is_forbidden_web_ai_site("deepseek"));
    }

    #[test]
    fn url_guard_blocks_sensitive_domains_and_respects_allowlist() {
        for sensitive in [
            "https://wiki.corp/doc",
            "https://git.internal/repo",
            "https://router.lan/",
            "https://nas.local/",
            "https://printer.home.arpa/",
            "https://mail.example.com/inbox",
            "https://mail.google.com/mail/u/0/",
            "https://outlook.office365.com/mail/",
            "https://console.aws.amazon.com/iam/",
            "https://console.cloud.google.com/",
            "https://portal.azure.com/",
            "https://dash.cloudflare.com/",
            "https://ram.console.aliyun.com/",
            "https://vault.bitwarden.com/",
            "https://my.1password.com/",
            "https://online.bankofamerica.com/",
            "https://www.paypal.com/myaccount",
            "https://dashboard.stripe.com/",
            "https://www.alipay.com/",
            "https://github.com/settings/tokens",
            "https://github.com/settings/keys",
            "https://example.com/billing/invoices",
            "https://example.com/account/security",
        ] {
            let err = check_target_url(sensitive, &[]).unwrap_err();
            assert!(
                matches!(err, UrlGuardError::SensitiveDomain { .. }),
                "expected SensitiveDomain for {sensitive}, got {err:?}"
            );
        }

        assert!(check_target_url("https://github.com/settings/tokens", &["github.com".into()]).is_ok());
        assert!(check_target_url("https://arxiv.org/abs/2401.12345", &[]).is_ok());
        assert!(check_target_url("https://docs.rs/tokio/latest/tokio/", &[]).is_ok());
        assert!(check_target_url("https://strategy.example.com/report", &[]).is_ok());
    }

    #[test]
    fn sanitize_text_strips_control_and_invisible_chars() {
        let cleaned = sanitize_text("Hello\x00\x07\u{200B}\u{202E}World\n\tLine2", 1024);
        assert_eq!(cleaned, "HelloWorld\n\tLine2");
    }
}
