//! Domain model and URL helpers for decoupled thread-scoped Live Views (`实时视图`).
//!
//! Live Views persist independently from right-dock browser tabs so users can keep
//! multiple named observation endpoints (dashboards, dev previews, metrics pages)
//! accessible in the Summary Panel even after closing or hibernating tabs.

use serde::{Deserialize, Serialize};

use super::ThreadId;
use super::web_viewer::{WebUrlError, normalize_address_bar_input};

pub type LiveViewId = String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveViewSource {
    Agent,
    #[default]
    AutoDiscovered,
    User,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveViewHealth {
    #[default]
    Unknown,
    Checking,
    Online,
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveViewEntry {
    pub id: LiveViewId,
    pub thread_id: ThreadId,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    pub url: String,
    #[serde(default)]
    pub source: LiveViewSource,
    pub position: usize,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(skip)]
    pub health: LiveViewHealth,
    #[serde(skip)]
    pub last_checked_ms: i64,
}

impl LiveViewEntry {
    #[must_use]
    pub fn display_title(&self) -> &str {
        let trimmed = self.title.trim();
        if !trimmed.is_empty() {
            return trimmed;
        }
        let fallback = fallback_label_from_url(&self.url);
        if fallback.is_empty() {
            self.url.as_str()
        } else {
            fallback
        }
    }

    #[must_use]
    pub fn is_fallback_title(&self) -> bool {
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            return true;
        }
        if trimmed == self.url.trim() {
            return true;
        }
        let Ok(parsed) = url::Url::parse(&self.url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        if trimmed.eq_ignore_ascii_case(host) {
            return true;
        }
        if let Some(port) = parsed.port() {
            let host_port = format!("{host}:{port}");
            if trimmed.eq_ignore_ascii_case(&host_port) {
                return true;
            }
        }
        false
    }
}

fn fallback_label_from_url(raw: &str) -> &str {
    let without_scheme = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .unwrap_or(raw);
    without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme)
}

/// Validates a Live View URL against the strict `http://` / `https://` allowlist and
/// normalizes wildcard bind hosts (`0.0.0.0`, `::`, `[::]`) to `127.0.0.1`.
pub fn normalize_live_view_url(raw: &str) -> Result<String, WebUrlError> {
    let mut parsed = normalize_address_bar_input(raw)?;
    if matches!(parsed.host_str(), Some("0.0.0.0" | "::" | "[::]")) {
        let _ = parsed.set_host(Some("127.0.0.1"));
    }
    Ok(parsed.to_string())
}

/// Returns a canonical origin key (`scheme://host:port`) used to deduplicate
/// auto-discovered Live Views for the same local service across subpaths and
/// equivalent loopback hostnames (`localhost`, `127.0.0.1`, `[::1]`, `0.0.0.0`, `[::]`).
#[must_use]
pub fn live_view_origin_key(raw: &str) -> Option<String> {
    let normalized = normalize_live_view_url(raw).ok()?;
    let parsed = url::Url::parse(&normalized).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let canonical_host = if matches!(
        host.as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]" | "0.0.0.0" | "::" | "[::]"
    ) {
        "127.0.0.1"
    } else {
        host.as_str()
    };
    let port = parsed.port_or_known_default()?;
    Some(format!("{}://{}:{}", parsed.scheme(), canonical_host, port))
}

/// Returns `true` when `raw` is an `http://` or `https://` URL pointing at a local
/// loopback or wildcard-bound host.
#[must_use]
pub fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    parsed.host_str().is_some_and(|host| {
        matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1" | "[::1]" | "0.0.0.0" | "::" | "[::]"
        )
    })
}

/// Parses quick-add input accepting either `"URL"` or `"Title | URL"` (including fullwidth `"｜"`).
pub fn parse_user_live_view_input(raw: &str) -> Result<(Option<String>, String), WebUrlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WebUrlError::Empty);
    }
    if let Some((left, right)) = trimmed.split_once('|').or_else(|| trimmed.split_once('｜')) {
        let title = left.trim();
        let url_part = right.trim();
        if !url_part.is_empty() {
            let normalized = normalize_live_view_url(url_part)?;
            let opt_title = (!title.is_empty()).then(|| title.to_owned());
            return Ok((opt_title, normalized));
        }
    }
    let normalized = normalize_live_view_url(trimmed)?;
    Ok((None, normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_wildcard_hosts_and_rejects_forbidden_schemes() {
        assert_eq!(
            normalize_live_view_url("http://0.0.0.0:8788").unwrap(),
            "http://127.0.0.1:8788/"
        );
        assert_eq!(
            normalize_live_view_url("https://[::]:8443/dash").unwrap(),
            "https://127.0.0.1:8443/dash"
        );
        assert_eq!(
            normalize_live_view_url("localhost:5173").unwrap(),
            "http://localhost:5173/"
        );
        assert_eq!(
            live_view_origin_key("http://127.0.0.1:8082/").as_deref(),
            Some("http://127.0.0.1:8082")
        );
        assert_eq!(
            live_view_origin_key("http://localhost:8082/login.php").as_deref(),
            Some("http://127.0.0.1:8082")
        );
        assert_eq!(
            live_view_origin_key("http://0.0.0.0:8082/news.php?id=1").as_deref(),
            Some("http://127.0.0.1:8082")
        );
        assert_eq!(
            live_view_origin_key("http://[::1]:8082/uploads/pwn.txt").as_deref(),
            Some("http://127.0.0.1:8082")
        );
        assert_ne!(
            live_view_origin_key("http://127.0.0.1:8082/"),
            live_view_origin_key("http://127.0.0.1:8788/")
        );
        assert!(matches!(
            normalize_live_view_url("file:///etc/passwd"),
            Err(WebUrlError::ForbiddenScheme(_))
        ));
        assert!(matches!(
            normalize_live_view_url("javascript:alert(1)"),
            Err(WebUrlError::ForbiddenScheme(_))
        ));
    }

    #[test]
    fn detects_loopback_http_urls() {
        assert!(is_loopback_http_url("http://127.0.0.1:8788/"));
        assert!(is_loopback_http_url("https://localhost:3000/app"));
        assert!(is_loopback_http_url("http://[::1]:9000/"));
        assert!(is_loopback_http_url("http://0.0.0.0:8080/"));
        assert!(!is_loopback_http_url("https://example.com/"));
        assert!(!is_loopback_http_url("file:///tmp/a.html"));
    }

    #[test]
    fn parses_plain_and_titled_user_input() {
        assert_eq!(
            parse_user_live_view_input("http://127.0.0.1:8788").unwrap(),
            (None, "http://127.0.0.1:8788/".to_owned())
        );
        assert_eq!(
            parse_user_live_view_input("Live Monitor | http://0.0.0.0:8788/ui").unwrap(),
            (
                Some("Live Monitor".to_owned()),
                "http://127.0.0.1:8788/ui".to_owned()
            )
        );
        assert_eq!(
            parse_user_live_view_input("指标看板｜localhost:3000").unwrap(),
            (
                Some("指标看板".to_owned()),
                "http://localhost:3000/".to_owned()
            )
        );
    }

    #[test]
    fn detects_fallback_titles_accurately() {
        let mut entry = LiveViewEntry {
            id: "lv-1".into(),
            thread_id: "t-1".into(),
            title: "127.0.0.1".into(),
            subtitle: String::new(),
            url: "http://127.0.0.1:8788/".into(),
            source: LiveViewSource::AutoDiscovered,
            position: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
            health: LiveViewHealth::Unknown,
            last_checked_ms: 0,
        };
        assert!(entry.is_fallback_title());
        entry.title = "127.0.0.1:8788".into();
        assert!(entry.is_fallback_title());
        entry.title = "http://127.0.0.1:8788/".into();
        assert!(entry.is_fallback_title());
        entry.title = "Benchmark Dashboard".into();
        assert!(!entry.is_fallback_title());
        assert_eq!(entry.display_title(), "Benchmark Dashboard");
    }
}
