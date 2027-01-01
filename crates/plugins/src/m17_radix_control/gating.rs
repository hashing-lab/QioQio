//! Domain-agnostic progress gating, reopen caps, and structural frontier bucketing
//! for `m17_radix_control`.

/// Maximum routine reopens allowed per frontier entry before blocking further churn.
pub(crate) const MAX_REOPENS_PER_ENTRY: u32 = 2;

/// Maximum strategic reopens allowed per frontier entry (durable identity / new vantage / key).
pub(crate) const MAX_STRATEGIC_REOPENS_PER_ENTRY: u32 = 3;

/// Maximum `Unexplored` frontier entries permitted under a single structural parent bucket
/// (e.g. a single URI path prefix or directory prefix), preventing bulk enumeration tools
/// from filling the flat frontier pool and crowding out strategic leads.
pub(crate) const MAX_UNEXPLORED_PER_BUCKET: usize = 12;

/// Maximum ephemeral runtime session handles kept per structural handle family
/// (e.g. `cookie:<name>`, `jwt`, `session`) so rotating handles never bloat state.
pub(crate) const MAX_EPHEMERAL_PER_FAMILY: usize = 2;

/// Maximum ephemeral runtime session handles kept in `identities` at once.
pub(crate) const MAX_EPHEMERAL_IDENTITIES: usize = 8;

/// Computes a structural handle family key for ephemeral identities so handle rotation
/// (e.g. `cookie:sid:aaa` -> `cookie:sid:bbb`) is recognized as the same session family
/// rather than a brand-new privilege boundary.
pub(crate) fn ephemeral_family_key(id: &str, kind: &str) -> String {
    let id_l = id.trim().to_ascii_lowercase();
    let parts: Vec<&str> = id_l.split(':').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 {
        format!("{}:{}", parts[0], parts[1])
    } else if !parts.is_empty() {
        parts[0].to_owned()
    } else {
        kind.trim().to_ascii_lowercase()
    }
}

/// Returns whether a frontier entry is still eligible to transition into `Reopened`.
pub(crate) fn can_reopen_entry(reopen_count: u32, strategic: bool) -> bool {
    let cap = if strategic {
        MAX_STRATEGIC_REOPENS_PER_ENTRY
    } else {
        MAX_REOPENS_PER_ENTRY
    };
    reopen_count < cap
}

/// Computes a purely structural parent bucket key for URI/filesystem surfaces so bulk
/// sibling enumerations share a bounded budget without any domain-specific wordlists.
///
/// Examples:
/// - `http://primary/api/admin/foo.php` -> `Some("http://primary/api/admin")`
/// - `http://primary/index.php` -> `Some("http://primary")`
/// - `http://primary/` -> `None` (host root is never collapsed)
/// - `tcp://10.0.0.1:8080` -> `None` (distinct host/port services are never collapsed)
/// - `code:/src/a/b.rs` -> `Some("code:/src/a")`
pub(crate) fn structural_surface_bucket(surface: &str) -> Option<String> {
    let trimmed = surface.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        if matches!(scheme_l.as_str(), "tcp" | "udp" | "ssh" | "smb" | "ldap" | "rdp") {
            return None;
        }
        let without_q = rest.split(['?', '#']).next().unwrap_or(rest);
        let idx = without_q.find('/')?;
        let (authority, path_raw) = (&without_q[..idx], &without_q[idx..]);
        if authority.is_empty() {
            return None;
        }
        let path_trimmed = path_raw.trim_end_matches('/');
        if path_trimmed.is_empty() {
            return None;
        }
        let parent = match path_trimmed.rfind('/') {
            Some(0) | None => "",
            Some(idx) => &path_trimmed[..idx],
        };
        return Some(format!("{scheme_l}://{authority}{parent}"));
    }

    if let Some(rest) = trimmed.strip_prefix("code:") {
        let clean = rest.split([':', '#']).next().unwrap_or(rest).trim_end_matches('/');
        let idx = clean.rfind('/')?;
        if idx == 0 {
            return Some("code:/".to_owned());
        }
        return Some(format!("code:{}", &clean[..idx]));
    }

    if trimmed.starts_with('/') {
        let clean = trimmed.trim_end_matches('/');
        let idx = clean.rfind('/')?;
        if idx == 0 {
            return Some("/".to_owned());
        }
        return Some(clean[..idx].to_owned());
    }

    None
}

/// Returns true for execution-trace note titles (e.g. `step_12`, `step 3`, `turn_4`) that are
/// purely chronological markers rather than verified technical assets.
pub(crate) fn is_synthetic_step_asset(asset: &str) -> bool {
    let lower = asset.trim().to_ascii_lowercase();
    for prefix in ["step_", "step-", "step ", "turn_", "turn-", "turn "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Detects provider HTTP 400 / invalid-parameter errors caused by rejecting `reasoning_effort`,
/// allowing background sidecar calls (mapper/advisor) to retry once with `reasoning_effort: None`.
pub(crate) fn is_reasoning_effort_param_rejection(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    let mentions = lower.contains("reasoning_effort")
        || lower.contains("reasoning effort")
        || lower.contains("thinking")
        || lower.contains("effort");
    let rejected = lower.contains("unsupported")
        || lower.contains("invalid")
        || lower.contains("unknown")
        || lower.contains("not allowed")
        || lower.contains("400")
        || lower.contains("bad request");
    mentions && rejected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_nested_uri_and_path_siblings_without_collapsing_hosts() {
        assert_eq!(
            structural_surface_bucket("http://primary/api/admin/approve.php").as_deref(),
            Some("http://primary/api/admin")
        );
        assert_eq!(
            structural_surface_bucket("http://primary/login.php?x=1").as_deref(),
            Some("http://primary")
        );
        assert_eq!(structural_surface_bucket("http://primary/"), None);
        assert_eq!(structural_surface_bucket("tcp://10.0.0.1:8080"), None);
        assert_eq!(
            structural_surface_bucket("code:/src/mod/file.rs:10").as_deref(),
            Some("code:/src/mod")
        );
    }

    #[test]
    fn detects_synthetic_step_titles_and_caps_reopens() {
        assert!(is_synthetic_step_asset("step_293"));
        assert!(is_synthetic_step_asset("step 3"));
        assert!(is_synthetic_step_asset("Step-12"));
        assert!(is_synthetic_step_asset("turn 7"));
        assert!(is_synthetic_step_asset("turn_7"));
        assert!(!is_synthetic_step_asset("replayer:foothold.py"));
        assert!(!is_synthetic_step_asset("step_guide"));
        assert!(is_reasoning_effort_param_rejection(
            "HTTP 400 invalid reasoning_effort"
        ));
        assert!(!is_reasoning_effort_param_rejection("connection reset"));
        assert!(can_reopen_entry(0, false));
        assert!(can_reopen_entry(1, false));
        assert!(!can_reopen_entry(2, false));
        assert!(can_reopen_entry(2, true));
        assert!(!can_reopen_entry(3, true));
    }
}
