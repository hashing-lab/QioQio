//! Endpoint classification for the output-ceiling manager.
//!
//! Nothing here knows about model names or `genai` types: an endpoint is classified by its
//! wire protocol and its host.

use serde::{Deserialize, Serialize};

/// Official first-party API hosts whose native protocol treats the output cap as optional.
const OFFICIAL_OMITTABLE_HOSTS: &[&str] = &[
    "api.openai.com",
    "generativelanguage.googleapis.com",
    "api.deepseek.com",
];

/// Adapter kinds whose wire protocol rejects a request that omits the output cap.
const MANDATORY_ADAPTERS: &[&str] = &["anthropic", "bedrock", "bedrock_api"];


/// Whether the transport may leave the output-cap field out of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndpointClass {
    /// Protocol and endpoint both accept an omitted cap, letting the server release the
    /// model's own maximum.
    Omittable,
    /// The protocol mandates the cap, or the endpoint is a gateway that may silently fall
    /// back to a tiny default when the field is missing.
    MustSend,
}

/// Identity of the transport endpoint a request is sent to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointInfo {
    /// Lowercase `genai` adapter kind (`"openai"`, `"anthropic"`, ...); empty if unresolved.
    pub adapter_kind: String,
    /// Normalized custom `base_url`; `None` means the adapter's built-in official endpoint.
    pub base_url: Option<String>,
}

fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let no_query = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    match no_query.find("://") {
        Some(scheme_end) => {
            let authority_end = no_query[scheme_end + 3..]
                .find('/')
                .map_or(no_query.len(), |p| scheme_end + 3 + p);
            let mut normalized = no_query[..authority_end].to_ascii_lowercase();
            normalized.push_str(&no_query[authority_end..]);
            normalized
        }
        None => no_query.to_ascii_lowercase(),
    }
}

fn host_of(base_url: &str) -> Option<&str> {
    let after_scheme = base_url.split_once("://")?.1;
    let authority = after_scheme.split('/').next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    Some(host_port)
}

impl EndpointInfo {
    pub fn new(adapter_kind: &str, base_url: Option<&str>) -> Self {
        Self {
            adapter_kind: adapter_kind.trim().to_ascii_lowercase(),
            base_url: base_url
                .map(normalize_base_url)
                .filter(|url| !url.is_empty()),
        }
    }

    /// Stable cache key: `"{endpoint_hash}:{model_id}"`.
    pub fn cache_key(&self, model: &str) -> String {
        format!("{}:{model}", self.endpoint_hash())
    }

    /// 128-bit digest over `(adapter_kind, base_url)`; never covers credentials.
    pub fn endpoint_hash(&self) -> String {
        fnv128(&format!(
            "{}\u{1f}{}",
            self.adapter_kind,
            self.base_url.as_deref().unwrap_or("")
        ))
    }

    /// Decides whether the output cap may be omitted for this endpoint.
    pub fn classify(&self, trusted_hosts: &[String]) -> EndpointClass {
        if MANDATORY_ADAPTERS.contains(&self.adapter_kind.as_str()) {
            return EndpointClass::MustSend;
        }
        // No override: the adapter talks to its own first-party endpoint.
        let Some(url) = &self.base_url else {
            return EndpointClass::Omittable;
        };
        let host = host_of(url).unwrap_or_default();
        let bare_host = host.split(':').next().unwrap_or_default();
        let official = OFFICIAL_OMITTABLE_HOSTS
            .iter()
            .any(|known| bare_host == *known || bare_host.ends_with(&format!(".{known}")));
        let trusted = trusted_hosts.iter().any(|t| {
            let t = t.trim().trim_end_matches('/');
            !t.is_empty() && (host == t || bare_host == t || bare_host.ends_with(&format!(".{t}")))
        });
        if official || trusted {
            EndpointClass::Omittable
        } else {
            EndpointClass::MustSend
        }
    }
}

/// Two-lane 64-bit FNV-1a hex digest (same construction as `qioqio_core`'s prefix hash).
fn fnv128(text: &str) -> String {
    const OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME_A: u64 = 0x0100_0000_01b3;
    const OFFSET_B: u64 = 0x8422_2325_cbf2_9ce4;
    const PRIME_B: u64 = 0x01b3_0100_0000_0193;
    let (mut ha, mut hb) = (OFFSET_A, OFFSET_B);
    for &b in text.as_bytes() {
        ha ^= u64::from(b);
        ha = ha.wrapping_mul(PRIME_A);
        hb = hb.wrapping_mul(PRIME_B);
        hb ^= u64::from(b);
    }
    format!("{ha:016x}{hb:016x}")
}
