//! Canonical 5-dimension orthogonal convergence, structural URI canonicalization,
//! lightweight prerequisite waiting (`WaitCondition`), monotonic ledger versioning,
//! and host-fair dispatch ordering for `M14` (`m14_frontier_ledger`).

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, CoreResult,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::matrix::FrontierCell;
use super::policy::normalize_surface_identity;

/// Storage key holding the monotonic ledger mutation counter inside `BlackboardStore`.
pub const LEDGER_VERSION_KEY: &str = "frontier/meta/ledger_version";

/// Minimum priority boost applied to upstream `AuthSession` / `InputExecution` / `LateralTrust`
/// cells when a reachable surface transitions to `WaitCondition::AwaitingHigherPrivilege`.
pub const UPSTREAM_AUTH_BOOST_MIN_PRIORITY: f64 = 1.30;

/// Process-wide monotonic floor synchronized with persistent `LEDGER_VERSION_KEY` so concurrent
/// `JoinSet` writers never emit duplicate or regressing version numbers.
static PROCESS_LEDGER_VERSION_FLOOR: AtomicU64 = AtomicU64::new(0);

/// Five orthogonal, domain-agnostic exploration dimensions for `M14::FrontierMatrix`.
///
/// Lenient deserialization maps granular synonyms cleanly into these 5 canonical buckets
/// without spawning redundant parallel cells for overlapping sub-labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplorationDimension {
    Discovery,
    AuthSession,
    #[default]
    AccessState,
    InputExecution,
    LateralTrust,
}

impl ExplorationDimension {
    pub const ALL: [Self; 5] = [
        Self::Discovery,
        Self::AuthSession,
        Self::AccessState,
        Self::InputExecution,
        Self::LateralTrust,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::AuthSession => "auth_session",
            Self::AccessState => "access_state",
            Self::InputExecution => "input_execution",
            Self::LateralTrust => "lateral_trust",
        }
    }

    /// Maps an arbitrary raw dimension label into one of the 5 canonical buckets plus an
    /// optional preserved granular sub-tag when `raw` carries narrower detail.
    pub fn from_raw(raw: &str) -> (Self, Option<String>) {
        let trimmed = raw.trim();
        let low = trimmed.to_ascii_lowercase();
        let norm = low.replace(['-', ' '], "_");
        let bucket = match norm.as_str() {
            "discovery" | "discover" | "recon" | "reconnaissance" | "enum" | "enumeration"
            | "fingerprint" | "surface" | "inventory" | "schema" | "service" | "banner"
            | "port" | "ports" | "crawl" | "info" | "disclosure" | "read" => Self::Discovery,

            "auth_session" | "auth" | "authn" | "authentication" | "session" | "sessions"
            | "credential" | "credentials" | "token" | "tokens" | "cookie" | "cookies"
            | "identity" | "oauth" | "oidc" | "sso" | "mfa" | "login" | "signin" | "signup"
            | "register" | "reset" | "password" => Self::AuthSession,

            "access_state" | "access" | "access_control" | "authz" | "authorization" | "rbac"
            | "acl" | "privilege" | "privileges" | "role" | "roles" | "tenant" | "isolation"
            | "state" | "workflow" | "logic" | "business_logic" | "race" | "concurrency"
            | "write" | "mutate" | "mutation" | "delete" | "state_change" | "idor" | "bola"
            | "bfla" => Self::AccessState,

            "input_execution" | "input" | "input_validation" | "execution" | "exec" | "inject"
            | "injection" | "parse" | "parser" | "deserialize" | "deserialization" | "upload"
            | "file_upload" | "traversal" | "path_traversal" | "fuzz" | "memory" | "overflow"
            | "eval" | "template" | "query" | "command" | "format" | "sqli" | "xss" | "rce"
            | "ssti" | "xxe" | "lfi" | "cmdi" => Self::InputExecution,

            "lateral_trust" | "lateral" | "trust" | "pivot" | "pivoting" | "proxy" | "tunnel"
            | "relay" | "outbound" | "internal" | "federation" | "network" | "mesh"
            | "webhook" | "redirect" | "ssrf" | "smuggling" | "upstream" | "metadata" => {
                Self::LateralTrust
            }

            other => {
                if other.starts_with("auth:")
                    || other.starts_with("authn:")
                    || other.starts_with("session:")
                    || other.contains("auth_session")
                    || other.contains("credential")
                    || other.contains("login")
                    || other.contains("token")
                {
                    Self::AuthSession
                } else if other.starts_with("disc")
                    || other.starts_with("recon")
                    || other.starts_with("enum")
                    || other.contains("fingerprint")
                {
                    Self::Discovery
                } else if other.starts_with("lateral")
                    || other.contains("pivot")
                    || other.contains("tunnel")
                    || other.contains("proxy")
                    || other.contains("relay")
                    || other.contains("trust")
                    || other.contains("ssrf")
                {
                    Self::LateralTrust
                } else if other.starts_with("input")
                    || other.contains("inject")
                    || other.contains("exec")
                    || other.contains("parse")
                    || other.contains("upload")
                    || other.contains("traversal")
                    || other.contains("fuzz")
                {
                    Self::InputExecution
                } else {
                    Self::AccessState
                }
            }
        };

        let sub_tag = if !trimmed.is_empty() && norm != bucket.as_str() {
            Some(trimmed.to_owned())
        } else {
            None
        };
        (bucket, sub_tag)
    }

    /// Returns `true` when this dimension is an upstream candidate for unlocking a surface
    /// waiting on higher privileges (`AwaitingHigherPrivilege`).
    pub fn is_privilege_upstream(self) -> bool {
        matches!(
            self,
            Self::AuthSession | Self::InputExecution | Self::LateralTrust
        )
    }
}

impl<'de> Deserialize<'de> for ExplorationDimension {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_raw(&raw).0)
    }
}

/// Lightweight typed prerequisite wait state on a [`FrontierCell`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitCondition {
    #[default]
    None,
    /// Surface lies on an internal/isolated host not yet reachable from the current vantage point.
    AwaitingReachability { target_host: String },
    /// Reachable surface was probed unauthenticated/baseline and returned an explicit auth gate.
    AwaitingHigherPrivilege { target_host: String },
}

impl WaitCondition {
    pub fn is_waiting(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn target_host(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::AwaitingReachability { target_host }
            | Self::AwaitingHigherPrivilege { target_host } => Some(target_host.as_str()),
        }
    }
}

/// Reads the current monotonic ledger version from `store` (returns `0` if uninitialized).
pub async fn current_ledger_version(store: &dyn BlackboardStore) -> CoreResult<u64> {
    let stored = store
        .read(LEDGER_VERSION_KEY)
        .await?
        .and_then(|e| e.value.get("version").and_then(serde_json::Value::as_u64))
        .unwrap_or(0);
    Ok(stored)
}

/// Atomically advances and persists the monotonic ledger version counter.
pub async fn bump_ledger_version(
    store: &dyn BlackboardStore,
    author: &AgentId,
) -> CoreResult<u64> {
    let stored = current_ledger_version(store).await?;
    let floor = PROCESS_LEDGER_VERSION_FLOOR.fetch_add(1, Ordering::SeqCst) + 1;
    let next = stored.saturating_add(1).max(floor);
    PROCESS_LEDGER_VERSION_FLOOR.fetch_max(next, Ordering::SeqCst);
    let entry = BlackboardEntry::new(
        LEDGER_VERSION_KEY.to_owned(),
        BlackboardLayer::Working,
        BlackboardEntryKind::Fact,
        json!({ "version": next, "updated_at": Utc::now().to_rfc3339() }),
        author.clone(),
    );
    store.write(entry).await?;
    Ok(next)
}

fn split_verb_and_body(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some((head, rest)) = trimmed.split_once(' ') {
        let rest_t = rest.trim();
        if !head.is_empty()
            && head.chars().all(|c| c.is_ascii_uppercase())
            && (rest_t.starts_with('/') || rest_t.contains("://"))
        {
            return (Some(head), rest_t);
        }
    }
    (None, trimmed)
}

/// Extracts a normalized `host[:port]` authority from a surface key, URI, or `host:port` string.
/// Returns `None` for hostless relative paths (`/api/items`) or code symbols (`Vault.sol::fn`).
pub fn extract_target_host(surface_or_uri: &str) -> Option<String> {
    let (_, body) = split_verb_and_body(surface_or_uri);
    if body.is_empty() || body.starts_with('/') || body.contains("::") {
        return None;
    }
    if let Some((_, after_scheme)) = body.split_once("://") {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim();
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, hp)| hp)
            .unwrap_or(authority);
        if host_port.is_empty() {
            return None;
        }
        return Some(host_port.to_ascii_lowercase());
    }
    // Bare `host:port` (e.g. `172.18.0.2:8080` or `db.internal:5432`)
    let head = body.split(['/', '?', '#']).next().unwrap_or("").trim();
    if let Some((host, port)) = head.rsplit_once(':')
        && !host.is_empty()
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok()
        && !host.chars().any(char::is_whitespace)
    {
        return Some(head.to_ascii_lowercase());
    }
    None
}

/// Normalizes a host or endpoint identifier to lowercase `host[:port]`.
pub fn normalize_host_key(raw: &str) -> String {
    if let Some(extracted) = extract_target_host(raw) {
        return extracted;
    }
    raw.trim()
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Compares two target host strings (supports exact `host:port` equality or matching host when
/// one side omits an explicit port).
pub fn hosts_match(a: &str, b: &str) -> bool {
    let na = normalize_host_key(a);
    let nb = normalize_host_key(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    fn host_only(s: &str) -> &str {
        if s.starts_with('[') {
            s.split(']').next().unwrap_or(s)
        } else {
            s.split(':').next().unwrap_or(s)
        }
    }
    let ha = host_only(&na);
    let hb = host_only(&nb);
    // Match when one omits port and host matches (e.g. `172.18.0.2` vs `172.18.0.2:8080`),
    // while keeping distinct explicit ports on the same IP distinguishable if both specify ports.
    let a_has_port = na.len() != ha.len();
    let b_has_port = nb.len() != hb.len();
    ha == hb && (!a_has_port || !b_has_port)
}

/// Returns `true` for canonical RFC-4122 UUID segments (`8-4-4-4-12` ASCII hex).
pub fn is_uuid_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    if b.len() != 36 {
        return false;
    }
    if b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return false;
    }
    b.iter().enumerate().all(|(idx, ch)| {
        matches!(idx, 8 | 13 | 18 | 23) || ch.is_ascii_hexdigit()
    })
}

/// Pure syntax predicate collapsing numeric or UUID path segments into `{id}` / `{uuid}`.
fn canonicalize_path_segments(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    if path == "/" {
        return "/".to_owned();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    let leading_slash = trimmed.starts_with('/');
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg.chars().all(|c| c.is_ascii_digit()) {
            parts.push("{id}");
        } else if is_uuid_segment(seg) {
            parts.push("{uuid}");
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        if leading_slash {
            "/".to_owned()
        } else {
            String::new()
        }
    } else if leading_slash {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// Strengthened pure-RFC-3986 structural canonicalization for `surface_key` (zero domain wordlists):
/// - Preserves non-URI identifiers (`module::symbol`, `0x401200`, file paths) verbatim.
/// - Preserves optional uppercase verb prefix (`GET`, `POST`, ...).
/// - Normalizes scheme & host authority to lowercase and strips redundant trailing slashes.
/// - Collapses purely numeric path segments -> `{id}` and canonical UUID segments -> `{uuid}`.
/// - Canonicalizes query parameters to sorted deduplicated key names (`?a&b`).
pub fn canonicalize_surface_key_structural(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (verb_prefix, body) = split_verb_and_body(trimmed);
    let is_uri_like = body.starts_with('/') || body.contains("://");
    if !is_uri_like {
        // Normalize bare `Host:Port` case when strictly `host:port`, otherwise preserve verbatim.
        if let Some((h, p)) = body.rsplit_once(':')
            && !h.is_empty()
            && !h.contains('/')
            && !h.contains("::")
            && !h.chars().any(char::is_whitespace)
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u16>().is_ok()
        {
            return format!("{}:{p}", h.to_ascii_lowercase());
        }
        return body.to_owned();
    }

    let (base_raw, query_opt) = match body.split_once('?') {
        Some((base, qf)) if !base.chars().any(char::is_whitespace) => {
            (base.split('#').next().unwrap_or(base), Some(qf.split('#').next().unwrap_or("")))
        }
        _ => (body.split('#').next().unwrap_or(body), None),
    };

    let clean_base = if let Some((scheme, rest)) = base_raw.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        if let Some((authority, path_tail)) = rest.split_once('/') {
            let auth_l = authority.to_ascii_lowercase();
            let canon_path = canonicalize_path_segments(&format!("/{path_tail}"));
            if canon_path == "/" {
                if base_raw.ends_with('/') && path_tail.is_empty() {
                    format!("{scheme_l}://{auth_l}")
                } else {
                    format!("{scheme_l}://{auth_l}/")
                }
            } else {
                format!("{scheme_l}://{auth_l}{canon_path}")
            }
        } else {
            format!("{scheme_l}://{}", rest.to_ascii_lowercase())
        }
    } else {
        canonicalize_path_segments(base_raw)
    };

    let canonical_body = if let Some(query) = query_opt {
        let mut keys = BTreeSet::new();
        for pair in query.split('&') {
            let key = pair.split('=').next().unwrap_or("").trim();
            if !key.is_empty()
                && key.len() <= 64
                && key
                    .chars()
                    .all(|c| c.is_ascii_graphic() && c != '?' && c != '#')
            {
                keys.insert(key.to_owned());
            }
        }
        if keys.is_empty() {
            clean_base
        } else {
            let joined = keys.into_iter().collect::<Vec<_>>().join("&");
            format!("{clean_base}?{joined}")
        }
    } else {
        clean_base
    };

    match verb_prefix {
        Some(verb) => format!("{verb} {canonical_body}"),
        None => canonical_body,
    }
}

/// Pure structural compatibility guard preventing combinatorial explosion of host-wide
/// dimensions (`Discovery`, `LateralTrust`) on parameterized leaf query/resource endpoints.
pub fn is_compatible_surface_dimension(surface_key: &str, dim: ExplorationDimension) -> bool {
    if !matches!(dim, ExplorationDimension::Discovery | ExplorationDimension::LateralTrust) {
        return true;
    }
    let canon = canonicalize_surface_key_structural(surface_key);
    let (verb, body) = split_verb_and_body(&canon);

    // Non-HTTP service endpoints (ssh://, tcp://, bare host:port, code symbols) allow all dimensions.
    let is_http_like = verb.is_some()
        || body.starts_with("http://")
        || body.starts_with("https://")
        || body.starts_with('/');
    if !is_http_like {
        return true;
    }

    // Parameterized leaf query endpoints (`...?a&b`) are never host-wide Discovery/LateralTrust targets.
    if body.contains('?') {
        return false;
    }

    let path = if let Some((_, rest)) = body.split_once("://") {
        rest.split_once('/').map(|(_, p)| p).unwrap_or("")
    } else {
        body.trim_start_matches('/')
    };
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // Leaf entity paths containing `{id}` / `{uuid}` placeholders or deep (>=3) subpaths with a
    // concrete HTTP verb are endpoint-specific rather than host-wide discovery targets.
    let has_entity_placeholder = segs.iter().any(|s| *s == "{id}" || *s == "{uuid}");
    if has_entity_placeholder && dim == ExplorationDimension::Discovery {
        return false;
    }
    if verb.is_some() && segs.len() >= 3 && has_entity_placeholder {
        return false;
    }
    true
}

/// Selects up to `k` cells applying round-robin fairness across distinct target hosts so a
/// single host with many endpoints cannot starve sibling hosts, breaking ties by priority DESC.
pub fn select_host_fair_top_k(
    ranked: Vec<(f64, FrontierCell)>,
    k: usize,
    skip_mutating: bool,
    in_flight_host_counts: &HashMap<String, usize>,
) -> Vec<FrontierCell> {
    if k == 0 || ranked.is_empty() {
        return Vec::new();
    }
    let mut pool: Vec<(f64, String, String, FrontierCell)> = ranked
        .into_iter()
        .filter(|(_, cell)| !skip_mutating || !super::policy::is_mutating_frontier_cell(cell))
        .map(|(score, cell)| {
            let host = extract_target_host(&cell.surface_key)
                .unwrap_or_else(|| "__local__".to_owned());
            let surf = normalize_surface_identity(&cell.surface_key);
            (score, host, surf, cell)
        })
        .collect();

    let mut host_load = in_flight_host_counts.clone();
    let mut seen_surfaces = BTreeSet::new();
    let mut selected = Vec::with_capacity(k.min(pool.len()));

    while selected.len() < k && !pool.is_empty() {
        // Prefer distinct surfaces first; within those, pick lowest host load, then highest score.
        let pick_idx = pool
            .iter()
            .enumerate()
            .min_by(|(_, (sa, ha, surfa, ca)), (_, (sb, hb, surfb, cb))| {
                let dup_a = usize::from(seen_surfaces.contains(surfa));
                let dup_b = usize::from(seen_surfaces.contains(surfb));
                let load_a = host_load.get(ha).copied().unwrap_or(0);
                let load_b = host_load.get(hb).copied().unwrap_or(0);
                dup_a
                    .cmp(&dup_b)
                    .then_with(|| load_a.cmp(&load_b))
                    .then_with(|| sb.total_cmp(sa))
                    .then_with(|| ca.surface_key.cmp(&cb.surface_key))
                    .then_with(|| ca.dimension.cmp(&cb.dimension))
            })
            .map(|(idx, _)| idx);

        let Some(idx) = pick_idx else {
            break;
        };
        let (_, host, surf, cell) = pool.remove(idx);
        *host_load.entry(host).or_insert(0) += 1;
        seen_surfaces.insert(surf);
        selected.push(cell);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_collapses_numeric_uuid_host_case_and_query_values() {
        assert_eq!(
            canonicalize_surface_key_structural("GET HTTP://Example.COM:8080/users/12345/"),
            "GET http://example.com:8080/users/{id}"
        );
        assert_eq!(
            canonicalize_surface_key_structural(
                "GET /orders/550e8400-e29b-41d4-a716-446655440000/items?z=9&a=1"
            ),
            "GET /orders/{uuid}/items?a&z"
        );
        // Alphanumeric segments like step1 or room-99 are NOT purely numeric.
        assert_eq!(
            canonicalize_surface_key_structural("GET /api/step1"),
            "GET /api/step1"
        );
        assert_eq!(
            canonicalize_surface_key_structural("GET /maze/room-99"),
            "GET /maze/room-99"
        );
        assert_eq!(
            canonicalize_surface_key_structural("Vault.sol::withdraw"),
            "Vault.sol::withdraw"
        );
    }

    #[test]
    fn exploration_dimension_leniently_converges_synonyms_into_five_buckets() {
        assert_eq!(
            ExplorationDimension::from_raw("recon").0,
            ExplorationDimension::Discovery
        );
        assert_eq!(
            ExplorationDimension::from_raw("auth:unauth").0,
            ExplorationDimension::AuthSession
        );
        assert_eq!(
            ExplorationDimension::from_raw("access_control").0,
            ExplorationDimension::AccessState
        );
        assert_eq!(
            ExplorationDimension::from_raw("input_validation").0,
            ExplorationDimension::InputExecution
        );
        assert_eq!(
            ExplorationDimension::from_raw("pivot").0,
            ExplorationDimension::LateralTrust
        );
    }

    #[test]
    fn incompatible_leaf_query_with_host_discovery_is_rejected() {
        assert!(!is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            ExplorationDimension::Discovery
        ));
        assert!(!is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            ExplorationDimension::LateralTrust
        ));
        assert!(is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            ExplorationDimension::AccessState
        ));
        assert!(is_compatible_surface_dimension(
            "http://172.18.0.2:8080",
            ExplorationDimension::Discovery
        ));
        assert!(is_compatible_surface_dimension(
            "ssh://172.18.0.2:22",
            ExplorationDimension::LateralTrust
        ));
    }
}
