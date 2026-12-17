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

use super::carrier::is_local_locator_scheme;
use super::coalesce::ShortToken;
use super::matrix::FrontierCell;
use super::policy::normalize_surface_identity;

/// Storage key holding the monotonic ledger mutation counter inside `BlackboardStore`.
pub const LEDGER_VERSION_KEY: &str = "frontier/meta/ledger_version";

/// Storage key holding the active [`SurfaceCanonicalizationMode`] for this `BlackboardStore`.
pub const SURFACE_CANONICALIZATION_KEY: &str = "frontier/meta/surface_canonicalization";

/// Surface URI canonicalization strategy for `M14` `FrontierMatrix`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceCanonicalizationMode {
    /// Default structural normalization (collapses numeric/UUID segments to `{id}`/`{uuid}` and
    /// retains sorted query key names only). Keeps existing `cyber*` / `code-audit` behavior 100%
    /// identical.
    #[default]
    EndpointStructural,
    /// Exact document URI normalization (preserves numeric/UUID path segments and canonical sorted
    /// non-tracking `k=v` query pairs while stripping common tracking params and `#fragment`).
    ExactDocumentUri,
}

/// Persists the active [`SurfaceCanonicalizationMode`] onto `store` so all `FrontierMatrix`
/// operations sharing this store apply consistent canonicalization.
pub async fn set_surface_canonicalization_mode(
    store: &dyn BlackboardStore,
    mode: SurfaceCanonicalizationMode,
    author: &AgentId,
) -> CoreResult<()> {
    let entry = BlackboardEntry::new(
        SURFACE_CANONICALIZATION_KEY.to_owned(),
        BlackboardLayer::Working,
        BlackboardEntryKind::Fact,
        json!({ "mode": mode, "updated_at": Utc::now().to_rfc3339() }),
        author.clone(),
    );
    store.write(entry).await?;
    Ok(())
}

/// Reads the persisted [`SurfaceCanonicalizationMode`] from `store`, defaulting to
/// [`SurfaceCanonicalizationMode::EndpointStructural`] when unset.
pub async fn load_surface_canonicalization_mode(
    store: &dyn BlackboardStore,
) -> SurfaceCanonicalizationMode {
    store
        .read(SURFACE_CANONICALIZATION_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|e| e.value.get("mode").cloned())
        .and_then(|v| serde_json::from_value::<SurfaceCanonicalizationMode>(v).ok())
        .unwrap_or_default()
}

/// Minimum priority boost applied to upstream `AuthSession` / `InputExecution` / `LateralTrust`
/// cells when a reachable surface transitions to `WaitCondition::AwaitingHigherPrivilege`.
pub const UPSTREAM_AUTH_BOOST_MIN_PRIORITY: f64 = 1.30;

/// Process-wide monotonic floor synchronized with persistent `LEDGER_VERSION_KEY` so concurrent
/// `JoinSet` writers never emit duplicate or regressing version numbers.
static PROCESS_LEDGER_VERSION_FLOOR: AtomicU64 = AtomicU64::new(0);

/// Six orthogonal, domain-agnostic system analysis aspects for `M14::FrontierMatrix`.
///
/// Covers software auditing, binary/runtime analysis, distributed systems, and security
/// exploration without vertical-domain wordlists. Lenient deserialization preserves backward
/// compatibility with legacy 5-dimension names while retaining granular [`ShortToken`] intent
/// tags losslessly on each cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisAspect {
    #[default]
    StructureAndSurface,
    StateAndIdentity,
    DataflowAndInput,
    ComputationAndTransform,
    RuntimeAndTrace,
    DependencyAndPivot,
}

/// Backward-compatible alias for [`AnalysisAspect`].
pub type ExplorationDimension = AnalysisAspect;

impl AnalysisAspect {
    pub const ALL: [Self; 6] = [
        Self::StructureAndSurface,
        Self::StateAndIdentity,
        Self::DataflowAndInput,
        Self::ComputationAndTransform,
        Self::RuntimeAndTrace,
        Self::DependencyAndPivot,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::StructureAndSurface => "structure_and_surface",
            Self::StateAndIdentity => "state_and_identity",
            Self::DataflowAndInput => "dataflow_and_input",
            Self::ComputationAndTransform => "computation_and_transform",
            Self::RuntimeAndTrace => "runtime_and_trace",
            Self::DependencyAndPivot => "dependency_and_pivot",
        }
    }

    /// Maps an arbitrary raw aspect/dimension label into one of the 6 universal system analysis
    /// aspects plus an optional lossless [`ShortToken`] intent tag when `raw` carries narrower
    /// detail (rejecting whitespace/prose sentences).
    pub fn from_raw(raw: &str) -> (Self, Option<ShortToken>) {
        let trimmed = raw.trim();
        let low = trimmed.to_ascii_lowercase();
        let norm = low.replace(['-', ' '], "_");
        let aspect = match norm.as_str() {
            // 1. Structure & Surface (topology, symbols, interfaces, inventory)
            "structure_and_surface" | "structure" | "surface" | "topology" | "inventory"
            | "schema" | "symbol" | "symbols" | "interface" | "interfaces" | "discovery"
            | "discover" | "enum" | "enumeration" | "fingerprint" | "service" | "banner"
            | "port" | "ports" | "crawl" | "info" | "disclosure" | "read" | "static"
            | "static_sweep" | "strings" | "sections" | "metadata" | "recon"
            | "reconnaissance" => Self::StructureAndSurface,

            // 2. State & Identity (state machines, credentials, identity, access boundaries)
            "state_and_identity" | "state" | "identity" | "auth_session" | "access_state"
            | "auth" | "authn" | "authentication" | "session" | "sessions" | "credential"
            | "credentials" | "token" | "tokens" | "cookie" | "cookies" | "oauth" | "oidc"
            | "sso" | "mfa" | "login" | "signin" | "signup" | "register" | "reset"
            | "password" | "access" | "access_control" | "authz" | "authorization" | "rbac"
            | "acl" | "privilege" | "privileges" | "role" | "roles" | "tenant" | "isolation"
            | "workflow" | "concurrency" | "race" | "write" | "mutate" | "mutation"
            | "delete" | "state_change" => Self::StateAndIdentity,

            // 3. Dataflow & Input (input parsing, serialization, cross-layer dataflow)
            "dataflow_and_input" | "dataflow" | "data_flow" | "input_execution" | "input"
            | "input_validation" | "execution" | "exec" | "inject" | "injection" | "parse"
            | "parser" | "deserialize" | "deserialization" | "serialize" | "serialization"
            | "upload" | "file_upload" | "traversal" | "path_traversal" | "fuzz" | "memory"
            | "overflow" | "eval" | "template" | "query" | "command" | "format" | "boundary"
            | "sanitization" | "taint" => Self::DataflowAndInput,

            // 4. Computation & Transform (algorithms, encoding/decoding, opcodes, rules/logic)
            "computation_and_transform" | "computation" | "compute" | "transform" | "algorithm"
            | "encode" | "decode" | "encoding" | "decoding" | "cipher" | "hash" | "protocol"
            | "opcode" | "opcodes" | "vm_opcodes" | "bytecode" | "control_flow" | "cfg"
            | "logic" | "business_logic" | "rule" | "rules" | "math" | "solver"
            | "constraint" | "constraints" | "decompile" | "disassembly" => {
                Self::ComputationAndTransform
            }

            // 5. Runtime & Trace (dynamic observation, emulation, patching, differential tests)
            "runtime_and_trace" | "runtime" | "trace" | "runtime_trace" | "dynamic" | "emulate"
            | "emulation" | "simulate" | "simulation" | "debug" | "debugger" | "patch"
            | "bytecode_patch" | "profile" | "profiling" | "differential" | "diff"
            | "harness" | "verify" | "verification" | "replay" | "sandbox" | "instrument"
            | "instrumentation" => Self::RuntimeAndTrace,

            // 6. Dependency & Pivot (cross-component dependencies, routing, relays, channels)
            "dependency_and_pivot" | "dependency" | "dependencies" | "pivot" | "pivoting"
            | "lateral_trust" | "lateral" | "trust" | "proxy" | "tunnel" | "relay"
            | "outbound" | "internal" | "federation" | "network" | "mesh" | "webhook"
            | "redirect" | "upstream" | "bridge" | "channel" | "routing" | "route"
            | "forward" | "forwarding" => Self::DependencyAndPivot,

            other => {
                if other.starts_with("auth")
                    || other.starts_with("session")
                    || other.contains("identity")
                    || other.contains("credential")
                    || other.contains("access")
                    || other.contains("privilege")
                    || other.contains("login")
                    || other.contains("token")
                {
                    Self::StateAndIdentity
                } else if other.contains("transform")
                    || other.contains("decode")
                    || other.contains("encode")
                    || other.contains("opcode")
                    || other.contains("bytecode")
                    || other.contains("algorithm")
                    || other.contains("control_flow")
                    || other.contains("logic")
                {
                    Self::ComputationAndTransform
                } else if other.contains("runtime")
                    || other.contains("trace")
                    || other.contains("emulat")
                    || other.contains("simulat")
                    || other.contains("debug")
                    || other.contains("patch")
                    || other.contains("diff")
                {
                    Self::RuntimeAndTrace
                } else if other.starts_with("lateral")
                    || other.contains("pivot")
                    || other.contains("tunnel")
                    || other.contains("proxy")
                    || other.contains("relay")
                    || other.contains("trust")
                    || other.contains("depend")
                    || other.contains("route")
                {
                    Self::DependencyAndPivot
                } else if other.starts_with("input")
                    || other.contains("dataflow")
                    || other.contains("inject")
                    || other.contains("exec")
                    || other.contains("parse")
                    || other.contains("upload")
                    || other.contains("traversal")
                    || other.contains("fuzz")
                {
                    Self::DataflowAndInput
                } else {
                    // Never dump unknown granular labels into StateAndIdentity; route to neutral
                    // StructureAndSurface while preserving the original ShortToken in intent_tags.
                    Self::StructureAndSurface
                }
            }
        };

        let intent_tag = if !trimmed.is_empty() && norm != aspect.as_str() {
            ShortToken::from_trimmed(trimmed)
        } else {
            None
        };
        (aspect, intent_tag)
    }

    /// Returns `true` when this aspect is an upstream candidate for unlocking a surface
    /// waiting on higher privileges (`AwaitingHigherPrivilege`).
    pub fn is_privilege_upstream(self) -> bool {
        matches!(
            self,
            Self::StateAndIdentity | Self::DataflowAndInput | Self::DependencyAndPivot
        )
    }
}

impl<'de> Deserialize<'de> for AnalysisAspect {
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
    /// Surface is bound to a volatile endpoint persisted from a prior run; dispatch is fenced
    /// until live service fingerprint rebinding confirms or updates the endpoint address.
    AwaitingRebind { target_host: String },
    /// Surface's current analysis aspect hit its zero-gain invocation ceiling and is paused until
    /// an orthogonal aspect produces fresh evidence on this carrier.
    AwaitingOrthogonalAspect {
        exhausted_aspect: String,
        zero_delta_invocations: usize,
    },
}

impl WaitCondition {
    pub fn is_waiting(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn target_host(&self) -> Option<&str> {
        match self {
            Self::None | Self::AwaitingOrthogonalAspect { .. } => None,
            Self::AwaitingReachability { target_host }
            | Self::AwaitingHigherPrivilege { target_host }
            | Self::AwaitingRebind { target_host } => Some(target_host.as_str()),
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
    if let Some((scheme, after_scheme)) = body.split_once("://") {
        if is_local_locator_scheme(scheme) {
            return None;
        }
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

/// Pure RFC-3986 default-port stripper (`:80` for `http`, `:443` for `https`).
pub(crate) fn strip_default_port_for_scheme<'a>(scheme_lower: &str, authority: &'a str) -> &'a str {
    match scheme_lower {
        "http" => authority
            .strip_suffix(":80")
            .filter(|h| !h.is_empty() && !h.ends_with(':'))
            .unwrap_or(authority),
        "https" => authority
            .strip_suffix(":443")
            .filter(|h| !h.is_empty() && !h.ends_with(':'))
            .unwrap_or(authority),
        _ => authority,
    }
}

/// Strengthened pure-RFC-3986 structural canonicalization for `surface_key` (zero domain wordlists):
/// - Preserves non-URI identifiers (`module::symbol`, `0x401200`, file paths) verbatim.
/// - Preserves optional uppercase verb prefix (`GET`, `POST`, ...).
/// - Normalizes scheme & host authority to lowercase, strips default ports (`:80`/`http`,
///   `:443`/`https`), and strips redundant trailing slashes.
/// - Collapses purely numeric path segments -> `{id}` and canonical UUID segments -> `{uuid}`.
/// - Canonicalizes query parameters to sorted deduplicated key names (`?a&b`).
pub fn canonicalize_surface_key_structural(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (verb_prefix, raw_body) = split_verb_and_body(trimmed);
    let first_token = raw_body.split_whitespace().next().unwrap_or(raw_body);
    let is_uri_like = first_token.starts_with('/') || first_token.contains("://");
    if !is_uri_like {
        // Normalize bare `Host:Port` case when strictly `host:port`, otherwise preserve verbatim.
        if let Some((h, p)) = raw_body.rsplit_once(':')
            && !h.is_empty()
            && !h.contains('/')
            && !h.contains("::")
            && !h.chars().any(char::is_whitespace)
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u16>().is_ok()
        {
            return format!("{}:{p}", h.to_ascii_lowercase());
        }
        return raw_body.to_owned();
    }
    // RFC-3986 URIs cannot contain unencoded ASCII whitespace; truncate at the first whitespace
    // boundary so trailing parenthetical notes or annotations never fork identical URI surfaces.
    let body = first_token;

    let (base_raw, query_opt) = match body.split_once('?') {
        Some((base, qf)) if !base.chars().any(char::is_whitespace) => {
            (base.split('#').next().unwrap_or(base), Some(qf.split('#').next().unwrap_or("")))
        }
        _ => (body.split('#').next().unwrap_or(body), None),
    };

    let clean_base = if let Some((scheme, rest)) = base_raw.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        if let Some((authority, path_tail)) = rest.split_once('/') {
            let auth_lower = authority.to_ascii_lowercase();
            let auth_l = strip_default_port_for_scheme(&scheme_l, &auth_lower);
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
            let auth_lower = rest.to_ascii_lowercase();
            let auth_l = strip_default_port_for_scheme(&scheme_l, &auth_lower);
            format!("{scheme_l}://{auth_l}")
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

fn is_tracking_query_param(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.starts_with("utm_")
        || matches!(
            low.as_str(),
            "fbclid"
                | "gclid"
                | "dclid"
                | "msclkid"
                | "mc_cid"
                | "mc_eid"
                | "spm"
                | "ref_src"
                | "ref_url"
                | "yclid"
                | "igshid"
                | "si"
        )
}

fn canonicalize_exact_document_path(path: &str) -> String {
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
    let parts: Vec<&str> = trimmed.split('/').filter(|seg| !seg.is_empty()).collect();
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

/// Exact-document URI canonicalization: preserves numeric/UUID path segments (`/abs/2401.12345`,
/// `/issues/42`) and canonical sorted non-tracking query `k=v` pairs while normalizing scheme/host
/// case, stripping default ports (`:80`/`:443`), stripping `#fragment`, and stripping common
/// tracking query parameters (`utm_*`, `fbclid`, `gclid`, `spm`, `ref_src`, etc.).
pub fn canonicalize_surface_key_exact_document_uri(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (verb_prefix, raw_body) = split_verb_and_body(trimmed);
    let first_token = raw_body.split_whitespace().next().unwrap_or(raw_body);
    let is_uri_like = first_token.starts_with('/') || first_token.contains("://");
    if !is_uri_like {
        if let Some((h, p)) = raw_body.rsplit_once(':')
            && !h.is_empty()
            && !h.contains('/')
            && !h.contains("::")
            && !h.chars().any(char::is_whitespace)
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u16>().is_ok()
        {
            return format!("{}:{p}", h.to_ascii_lowercase());
        }
        return raw_body.to_owned();
    }
    let body = first_token;
    let (base_raw, query_opt) = match body.split_once('?') {
        Some((base, qf)) if !base.chars().any(char::is_whitespace) => (
            base.split('#').next().unwrap_or(base),
            Some(qf.split('#').next().unwrap_or("")),
        ),
        _ => (body.split('#').next().unwrap_or(body), None),
    };

    let clean_base = if let Some((scheme, rest)) = base_raw.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        if let Some((authority, path_tail)) = rest.split_once('/') {
            let auth_lower = authority.to_ascii_lowercase();
            let auth_l = strip_default_port_for_scheme(&scheme_l, &auth_lower);
            let canon_path = canonicalize_exact_document_path(&format!("/{path_tail}"));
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
            let auth_lower = rest.to_ascii_lowercase();
            let auth_l = strip_default_port_for_scheme(&scheme_l, &auth_lower);
            format!("{scheme_l}://{auth_l}")
        }
    } else {
        canonicalize_exact_document_path(base_raw)
    };

    let canonical_body = if let Some(query) = query_opt {
        let mut pairs: BTreeSet<(String, Option<String>)> = BTreeSet::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = match pair.split_once('=') {
                Some((k, v)) => (k.trim(), Some(v.trim())),
                None => (pair.trim(), None),
            };
            if raw_k.is_empty()
                || raw_k.len() > 64
                || !raw_k
                    .chars()
                    .all(|c| c.is_ascii_graphic() && c != '?' && c != '#')
                || is_tracking_query_param(raw_k)
            {
                continue;
            }
            let val_clean = raw_v.and_then(|v| {
                (v.len() <= 512 && v.chars().all(|c| c.is_ascii_graphic() && c != '#'))
                    .then(|| v.to_owned())
            });
            pairs.insert((raw_k.to_owned(), val_clean));
        }
        if pairs.is_empty() {
            clean_base
        } else {
            let joined = pairs
                .into_iter()
                .map(|(k, v)| match v {
                    Some(val) => format!("{k}={val}"),
                    None => k,
                })
                .collect::<Vec<_>>()
                .join("&");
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

/// Canonicalizes `surface_key` according to the active [`SurfaceCanonicalizationMode`].
pub fn canonicalize_surface_key_with_mode(
    surface_key: &str,
    mode: SurfaceCanonicalizationMode,
) -> String {
    match mode {
        SurfaceCanonicalizationMode::EndpointStructural => {
            canonicalize_surface_key_structural(surface_key)
        }
        SurfaceCanonicalizationMode::ExactDocumentUri => {
            canonicalize_surface_key_exact_document_uri(surface_key)
        }
    }
}

/// Mode-aware compatibility guard for `(surface_key, dim)`. Under [`SurfaceCanonicalizationMode::ExactDocumentUri`],
/// distinct document URIs with numeric paths or query strings are valid across all aspects.
pub fn is_compatible_surface_dimension_with_mode(
    surface_key: &str,
    dim: AnalysisAspect,
    mode: SurfaceCanonicalizationMode,
) -> bool {
    match mode {
        SurfaceCanonicalizationMode::EndpointStructural => {
            is_compatible_surface_dimension(surface_key, dim)
        }
        SurfaceCanonicalizationMode::ExactDocumentUri => true,
    }
}

/// Pure structural compatibility guard preventing combinatorial explosion of host-wide
/// aspects (`StructureAndSurface`, `DependencyAndPivot`) on parameterized leaf query/resource endpoints.
pub fn is_compatible_surface_dimension(surface_key: &str, dim: AnalysisAspect) -> bool {
    if !matches!(
        dim,
        AnalysisAspect::StructureAndSurface | AnalysisAspect::DependencyAndPivot
    ) {
        return true;
    }
    let canon = canonicalize_surface_key_structural(surface_key);
    let (verb, body) = split_verb_and_body(&canon);

    // Non-HTTP service endpoints (ssh://, tcp://, bare host:port, code symbols) allow all aspects.
    let is_http_like = verb.is_some()
        || body.starts_with("http://")
        || body.starts_with("https://")
        || body.starts_with('/');
    if !is_http_like {
        return true;
    }

    // Parameterized leaf query endpoints (`...?a&b`) are never host-wide Structure/Pivot targets.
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
    if has_entity_placeholder && dim == AnalysisAspect::StructureAndSurface {
        return false;
    }
    if verb.is_some() && segs.len() >= 3 && has_entity_placeholder {
        return false;
    }
    true
}

/// Selects up to `k` cells applying round-robin fairness across distinct target hosts and
/// URI/module prefixes so a single host or isomorphic directory subtree cannot starve sibling
/// candidates, breaking ties by effective priority DESC and deterministic `fnv1a_64` hash.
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
            let host = super::scheduler::cell_host_lock_key(&cell);
            let surf = normalize_surface_identity(&cell.surface_key);
            (score, host, surf, cell)
        })
        .collect();

    let mut host_load = in_flight_host_counts.clone();
    let mut prefix_load: HashMap<(String, String), usize> = HashMap::new();
    let mut seen_surfaces = BTreeSet::new();
    let mut selected = Vec::with_capacity(k.min(pool.len()));

    while selected.len() < k && !pool.is_empty() {
        // Prefer distinct surfaces first; within those, balance host load and per-host prefix load,
        // then highest effective score, breaking ties deterministically via `fnv1a_64`.
        let pick_idx = pool
            .iter()
            .enumerate()
            .min_by(|(_, (sa, ha, surfa, ca)), (_, (sb, hb, surfb, cb))| {
                let tier_a = ca
                    .last_priority_breakdown
                    .as_ref()
                    .map(|b| b.dispatch_tier)
                    .unwrap_or_else(|| super::policy::phase1_dispatch_tier(ca).as_u8());
                let tier_b = cb
                    .last_priority_breakdown
                    .as_ref()
                    .map(|b| b.dispatch_tier)
                    .unwrap_or_else(|| super::policy::phase1_dispatch_tier(cb).as_u8());
                let dup_a = usize::from(seen_surfaces.contains(surfa));
                let dup_b = usize::from(seen_surfaces.contains(surfb));
                let load_a = host_load.get(ha).copied().unwrap_or(0);
                let load_b = host_load.get(hb).copied().unwrap_or(0);
                let pref_a = prefix_load
                    .get(&(ha.clone(), ca.path_prefix.clone()))
                    .copied()
                    .unwrap_or(0);
                let pref_b = prefix_load
                    .get(&(hb.clone(), cb.path_prefix.clone()))
                    .copied()
                    .unwrap_or(0);
                tier_a
                    .cmp(&tier_b)
                    .then_with(|| dup_a.cmp(&dup_b))
                    .then_with(|| load_a.cmp(&load_b))
                    .then_with(|| pref_a.cmp(&pref_b))
                    .then_with(|| sb.total_cmp(sa))
                    .then_with(|| {
                        super::policy::fnv1a_64(&ca.cell_key)
                            .cmp(&super::policy::fnv1a_64(&cb.cell_key))
                    })
            })
            .map(|(idx, _)| idx);

        let Some(idx) = pick_idx else {
            break;
        };
        let (_, host, surf, cell) = pool.remove(idx);
        *host_load.entry(host.clone()).or_insert(0) += 1;
        *prefix_load
            .entry((host, cell.path_prefix.clone()))
            .or_insert(0) += 1;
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
    fn canonicalize_strips_rfc3986_trailing_whitespace_annotations_preserving_non_uris() {
        assert_eq!(
            canonicalize_surface_key_structural("GET /download (validator binary artifact)"),
            "GET /download"
        );
        assert_eq!(
            canonicalize_surface_key_structural("GET /download (alternate description)"),
            "GET /download"
        );
        assert_eq!(
            canonicalize_surface_key_structural(
                "POST http://10.0.0.2:8080/items/42?z=1&a=2 (checked endpoint)"
            ),
            "POST http://10.0.0.2:8080/items/{id}?a&z"
        );
        // Non-URI identifiers with spaces or embedded URLs after prose stay untouched.
        assert_eq!(
            canonicalize_surface_key_structural("note referencing http://10.0.0.2:8080"),
            "note referencing http://10.0.0.2:8080"
        );
        assert_eq!(
            canonicalize_surface_key_structural("module::symbol"),
            "module::symbol"
        );
    }

    #[test]
    fn analysis_aspect_converges_into_six_domain_agnostic_buckets_preserving_intent_tags() {
        let (a1, t1) = AnalysisAspect::from_raw("recon");
        assert_eq!(a1, AnalysisAspect::StructureAndSurface);
        assert_eq!(t1.as_ref().map(ShortToken::as_str), Some("recon"));

        let (a2, t2) = AnalysisAspect::from_raw("auth:unauth");
        assert_eq!(a2, AnalysisAspect::StateAndIdentity);
        assert_eq!(t2.as_ref().map(ShortToken::as_str), Some("auth:unauth"));

        let (a3, _) = AnalysisAspect::from_raw("input_validation");
        assert_eq!(a3, AnalysisAspect::DataflowAndInput);

        let (a4, t4) = AnalysisAspect::from_raw("vm_opcodes");
        assert_eq!(a4, AnalysisAspect::ComputationAndTransform);
        assert_eq!(t4.as_ref().map(ShortToken::as_str), Some("vm_opcodes"));

        let (a5, t5) = AnalysisAspect::from_raw("emulation");
        assert_eq!(a5, AnalysisAspect::RuntimeAndTrace);
        assert_eq!(t5.as_ref().map(ShortToken::as_str), Some("emulation"));

        let (a6, _) = AnalysisAspect::from_raw("pivot");
        assert_eq!(a6, AnalysisAspect::DependencyAndPivot);

        // Unrecognized granular labels never fall into StateAndIdentity.
        let (a7, t7) = AnalysisAspect::from_raw("custom_probe_kind");
        assert_eq!(a7, AnalysisAspect::StructureAndSurface);
        assert_eq!(
            t7.as_ref().map(ShortToken::as_str),
            Some("custom_probe_kind")
        );
    }

    #[test]
    fn incompatible_leaf_query_with_host_discovery_is_rejected() {
        assert!(!is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            AnalysisAspect::StructureAndSurface
        ));
        assert!(!is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            AnalysisAspect::DependencyAndPivot
        ));
        assert!(is_compatible_surface_dimension(
            "GET http://172.18.0.2:8080/api/items/42?sort=asc",
            AnalysisAspect::StateAndIdentity
        ));
        assert!(is_compatible_surface_dimension(
            "http://172.18.0.2:8080",
            AnalysisAspect::StructureAndSurface
        ));
        assert!(is_compatible_surface_dimension(
            "ssh://172.18.0.2:22",
            AnalysisAspect::DependencyAndPivot
        ));
    }

    #[test]
    fn exact_document_uri_preserves_numeric_paths_and_non_tracking_queries_while_structural_collapses()
    {
        let paper_a = "https://arXiv.org:443/abs/2401.12345/?utm_source=twitter&fbclid=xyz#sec2";
        let paper_b = "https://arxiv.org/abs/2401.99999?utm_medium=email#abstract";
        assert_eq!(
            canonicalize_surface_key_with_mode(paper_a, SurfaceCanonicalizationMode::ExactDocumentUri),
            "https://arxiv.org/abs/2401.12345"
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(paper_b, SurfaceCanonicalizationMode::ExactDocumentUri),
            "https://arxiv.org/abs/2401.99999"
        );
        assert_ne!(
            canonicalize_surface_key_with_mode(paper_a, SurfaceCanonicalizationMode::ExactDocumentUri),
            canonicalize_surface_key_with_mode(paper_b, SurfaceCanonicalizationMode::ExactDocumentUri)
        );
        // Structural mode remains 100% unchanged for cyber*/code-audit!
        assert_eq!(
            canonicalize_surface_key_with_mode(
                "https://github.com/org/repo/issues/42",
                SurfaceCanonicalizationMode::EndpointStructural
            ),
            "https://github.com/org/repo/issues/{id}"
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(
                "https://github.com/org/repo/issues/42",
                SurfaceCanonicalizationMode::ExactDocumentUri
            ),
            "https://github.com/org/repo/issues/42"
        );

        let q_rust = "https://example.com/search?b=2&utm_campaign=launch&q=rust&gclid=123&spm=a1";
        let q_rust_reordered = "https://example.com/search?q=rust&ref_src=feed&b=2#top";
        let q_zig = "https://example.com/search?b=2&q=zig";
        assert_eq!(
            canonicalize_surface_key_with_mode(q_rust, SurfaceCanonicalizationMode::ExactDocumentUri),
            "https://example.com/search?b=2&q=rust"
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(
                q_rust_reordered,
                SurfaceCanonicalizationMode::ExactDocumentUri
            ),
            "https://example.com/search?b=2&q=rust"
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(q_zig, SurfaceCanonicalizationMode::ExactDocumentUri),
            "https://example.com/search?b=2&q=zig"
        );
        assert_ne!(
            canonicalize_surface_key_with_mode(q_rust, SurfaceCanonicalizationMode::ExactDocumentUri),
            canonicalize_surface_key_with_mode(q_zig, SurfaceCanonicalizationMode::ExactDocumentUri)
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(q_rust, SurfaceCanonicalizationMode::EndpointStructural),
            "https://example.com/search?b&gclid&q&spm&utm_campaign"
        );
        assert_eq!(
            canonicalize_surface_key_with_mode(
                "https://example.com/search?q=rust",
                SurfaceCanonicalizationMode::EndpointStructural
            ),
            canonicalize_surface_key_with_mode(
                "https://example.com/search?q=zig",
                SurfaceCanonicalizationMode::EndpointStructural
            )
        );
    }

    #[tokio::test]
    async fn frontier_matrix_exact_document_uri_preserves_distinct_papers_and_queries() {
        use qioqio_core::InMemoryBlackboardStore;
        use super::super::matrix::{FrontierMatrix, FrontierTrust};
        use super::super::sink::{FrontierSinkRecord, ingest_frontier_records};

        let bb = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("researcher");
        set_surface_canonicalization_mode(&bb, SurfaceCanonicalizationMode::ExactDocumentUri, &author)
            .await
            .unwrap();

        let records = vec![
            FrontierSinkRecord {
                uri: "https://arxiv.org/abs/2401.12345?utm_source=x".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
            FrontierSinkRecord {
                uri: "https://arxiv.org/abs/2401.99999".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
            FrontierSinkRecord {
                uri: "https://example.com/search?q=rust".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
            FrontierSinkRecord {
                uri: "https://example.com/search?q=zig".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
        ];
        let report = ingest_frontier_records(
            &bb,
            &records,
            &["primary_evidence"],
            Some("ev-seed"),
            &author,
        )
        .await
        .unwrap();
        assert_eq!(report.cells_created, 4);
        assert_eq!(report.rejected_incompatible, 0);

        let cells = FrontierMatrix::load_all(&bb).await.unwrap();
        let surfaces: BTreeSet<String> = cells.into_iter().map(|c| c.surface_key).collect();
        assert!(surfaces.contains("https://arxiv.org/abs/2401.12345"));
        assert!(surfaces.contains("https://arxiv.org/abs/2401.99999"));
        assert!(surfaces.contains("https://example.com/search?q=rust"));
        assert!(surfaces.contains("https://example.com/search?q=zig"));
    }
}
