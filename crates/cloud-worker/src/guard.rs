use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use http::HeaderMap;
use serde_json::Value;

use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::types::{CreateWorkerRequest, EnqueueTaskRequest};

const INTERNAL_TLDS: &[&str] = &[".corp", ".internal", ".lan", ".local", ".home.arpa"];

/// Credential/extraction/spoofing patterns forbidden under the Antigravity anti-abuse redline.
const FORBIDDEN_CREDENTIAL_MARKERS: &[&str] = &[
    "antigravity",
    "state.vscdb",
    "antigravity.db",
    "clientsecret",
    "client_secret",
    "agy_token",
    "agy-token",
    "agy_oauth",
    "agy-oauth",
    "agy acp",
    "agy_acp",
];

fn contains_antigravity_marker(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    for marker in FORBIDDEN_CREDENTIAL_MARKERS {
        if lower.contains(marker) {
            return Some(marker);
        }
    }
    // Check standalone/delimited `agy` token (avoiding false positives inside unrelated words like "strategy").
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token == "agy" {
            return Some("agy");
        }
    }
    None
}

fn is_antigravity_host(host: &str) -> bool {
    host.contains("antigravity") || host.split('.').any(|label| label == "agy")
}

/// Validates a string field against the Antigravity compliance redline.
pub fn check_antigravity_str(field: &str, value: &str) -> CloudWorkerResult<()> {
    if value.is_empty() {
        return Ok(());
    }
    if let Some(marker) = contains_antigravity_marker(value) {
        return Err(CloudWorkerError::AntigravityRedline(format!(
            "{field} violates Antigravity compliance policy (matched '{marker}')"
        )));
    }
    Ok(())
}

/// Recursively validates a JSON value against the Antigravity compliance redline.
pub fn check_antigravity_json(field: &str, value: &Value) -> CloudWorkerResult<()> {
    match value {
        Value::String(s) => check_antigravity_str(field, s),
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                check_antigravity_json(&format!("{field}[{idx}]"), item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                check_antigravity_str(&format!("{field}.{k}(key)"), k)?;
                check_antigravity_json(&format!("{field}.{k}"), v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Checks HTTP headers for Antigravity spoofing/relay headers or credentials.
pub fn check_antigravity_headers(headers: &HeaderMap) -> CloudWorkerResult<()> {
    for (name, val) in headers {
        let name_str = name.as_str();
        check_antigravity_str("header.name", name_str)?;
        if name == http::header::AUTHORIZATION {
            continue;
        }
        if let Ok(val_str) = val.to_str() {
            check_antigravity_str(&format!("header.{name_str}"), val_str)?;
        }
    }
    Ok(())
}

/// Validates a worker wakeup URL (blocking Antigravity, non-HTTP(S), loopback, RFC1918, metadata, internal TLDs).
pub fn check_wakeup_url(raw_url: &str) -> CloudWorkerResult<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(CloudWorkerError::InvalidInput(
            "wakeup URL must be non-empty without control characters".to_owned(),
        ));
    }

    let parsed = url::Url::parse(trimmed).map_err(|e| {
        CloudWorkerError::InvalidInput(format!("invalid wakeup URL '{trimmed}': {e}"))
    })?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(CloudWorkerError::Forbidden(format!(
            "non-HTTP(S) wakeup URL scheme '{scheme}' is blocked"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CloudWorkerError::Forbidden(
            "wakeup URL must not contain embedded credentials".to_owned(),
        ));
    }

    let host = parsed
        .host_str()
        .map(|h| {
            h.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.')
                .to_ascii_lowercase()
        })
        .filter(|h| !h.is_empty())
        .ok_or_else(|| CloudWorkerError::InvalidInput("wakeup URL missing host".to_owned()))?;

    if is_antigravity_host(&host) {
        return Err(CloudWorkerError::AntigravityRedline(format!(
            "wakeup host '{host}' is forbidden by Antigravity policy"
        )));
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "metadata.google.internal"
        || host == "metadata.goog"
        || INTERNAL_TLDS.iter().any(|tld| host.ends_with(tld))
    {
        return Err(CloudWorkerError::Forbidden(format!(
            "internal, loopback, or metadata wakeup host '{host}' is blocked"
        )));
    }

    if let Some(ip) = parse_ip_host(&host)
        && is_hard_blocked_ip(ip)
    {
        return Err(CloudWorkerError::Forbidden(format!(
            "private, loopback, link-local, or metadata wakeup IP '{host}' is blocked"
        )));
    }

    check_antigravity_str("wakeup_url", trimmed)?;
    Ok(host)
}

/// Validates a worker registration request against Antigravity & wakeup URL policies.
pub fn validate_create_worker_request(req: &CreateWorkerRequest) -> CloudWorkerResult<()> {
    check_antigravity_str("worker_id", &req.worker_id)?;
    if let Some(name) = &req.name {
        check_antigravity_str("name", name)?;
    }
    for cap in &req.capabilities {
        check_antigravity_str("capabilities", cap)?;
    }
    if let Some(wakeup) = &req.wakeup_config {
        check_wakeup_url(&wakeup.url)?;
        if let Some(prompt) = &wakeup.prompt {
            check_antigravity_str("wakeup_config.prompt", prompt)?;
        }
        if let Some(sel) = &wakeup.input_selector {
            check_antigravity_str("wakeup_config.input_selector", sel)?;
        }
        if let Some(sel) = &wakeup.submit_selector {
            check_antigravity_str("wakeup_config.submit_selector", sel)?;
        }
    }
    Ok(())
}

/// Validates a task enqueue request against the Antigravity compliance redline.
pub fn validate_enqueue_task_request(req: &EnqueueTaskRequest) -> CloudWorkerResult<()> {
    check_antigravity_str("title", &req.title)?;
    check_antigravity_str("kind", &req.kind)?;
    check_antigravity_str("prompt", &req.prompt)?;
    if let Some(target) = &req.target_worker_id {
        check_antigravity_str("target_worker_id", target)?;
    }
    for tag in &req.required_tags {
        check_antigravity_str("required_tags", tag)?;
    }
    check_antigravity_json("payload", &req.payload)?;
    if let Some(mission) = &req.on_complete_enqueue_mission {
        check_antigravity_str("on_complete_enqueue_mission.title", &mission.title)?;
        check_antigravity_str("on_complete_enqueue_mission.prompt", &mission.prompt)?;
        if let Some(profile) = &mission.scenario_profile {
            check_antigravity_str("on_complete_enqueue_mission.scenario_profile", profile)?;
        }
        if let Some(lock) = &mission.resource_lock {
            check_antigravity_str("on_complete_enqueue_mission.resource_lock", lock)?;
        }
        if let Some(vantage) = &mission.vantage {
            check_antigravity_str("on_complete_enqueue_mission.vantage", vantage)?;
        }
        check_antigravity_json("on_complete_enqueue_mission.metadata", &mission.metadata)?;
    }
    Ok(())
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
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
    let is_this_network = octets[0] == 0;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || is_cgnat
        || is_this_network
        || ip == Ipv4Addr::new(100, 100, 100, 200)
}

fn is_hard_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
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

/// Sanitizes an artifact filename to a strict basename-only identifier, rejecting path
/// traversal (`..`), path separators (`/` or `\`), control characters, and Antigravity markers.
pub fn sanitize_artifact_filename(raw: &str) -> CloudWorkerResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CloudWorkerError::InvalidInput(
            "artifact filename must not be empty".to_owned(),
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(CloudWorkerError::InvalidInput(format!(
            "artifact filename '{trimmed}' must not contain path traversal ('..')"
        )));
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(CloudWorkerError::InvalidInput(format!(
            "artifact filename '{trimmed}' must be a basename without path separators"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CloudWorkerError::InvalidInput(
            "artifact filename must not contain control characters".to_owned(),
        ));
    }
    check_antigravity_str("artifact.filename", trimmed)?;

    let mut clean = String::with_capacity(trimmed.len().min(128));
    for ch in trimmed.chars() {
        if clean.len() >= 128 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            clean.push(ch);
        } else {
            clean.push('_');
        }
    }
    let clean = clean.trim_matches('.').to_owned();
    if clean.is_empty() || clean == "." || clean == ".." {
        return Err(CloudWorkerError::InvalidInput(
            "artifact filename has no valid basename characters".to_owned(),
        ));
    }
    Ok(clean)
}
