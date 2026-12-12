//! Strict prose-free short tokens (`ShortToken`) and domain-agnostic intra-carrier sub-anchor
//! coalescing (`split_carrier_and_sub_anchor`) for `M14`.
//!
//! Prevents fragmentation of a single file, module, or artifact into many cold zero-history
//! sibling cells when multiple internal symbols/offsets (`carrier::sym`, `carrier#anchor`) are
//! discovered on the same cohesive carrier, while keeping distinct network/URI paths parallel.

use std::collections::BTreeSet;
use std::fmt;

use qioqio_core::fnv1a_hex;
use serde::{Deserialize, Deserializer, Serialize};

use super::carrier::{is_ephemeral_or_artifact_dir, is_local_locator_scheme};

/// Maximum ASCII graphic byte length for a structured [`ShortToken`].
pub const DEFAULT_MAX_SHORT_TOKEN_LEN: usize = 64;

/// Strictly validated single-token identifier containing only printable ASCII non-whitespace
/// characters (`is_ascii_graphic`), physically preventing free-text natural-language smuggling.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ShortToken(String);

impl ShortToken {
    /// Validates and constructs a [`ShortToken`] without mutating content.
    /// Rejects empty strings, strings exceeding `DEFAULT_MAX_SHORT_TOKEN_LEN`, or any character
    /// outside printable non-whitespace ASCII (`c.is_ascii_graphic()`).
    pub fn new(raw: impl AsRef<str>) -> Result<Self, String> {
        let s = raw.as_ref();
        if s.is_empty() {
            return Err("ShortToken must not be empty".to_owned());
        }
        if s.len() > DEFAULT_MAX_SHORT_TOKEN_LEN {
            return Err(format!(
                "ShortToken exceeds max length {DEFAULT_MAX_SHORT_TOKEN_LEN}"
            ));
        }
        if !s.chars().all(|c| c.is_ascii_graphic()) {
            return Err(
                "ShortToken must contain only ASCII graphic characters (no whitespace or prose)"
                    .to_owned(),
            );
        }
        Ok(Self(s.to_owned()))
    }

    /// Trims leading/trailing whitespace and attempts to build a [`ShortToken`].
    /// Any internal whitespace (multi-word prose sentence) is strictly rejected (`None`).
    pub fn from_trimmed(raw: &str) -> Option<Self> {
        Self::new(raw.trim()).ok()
    }

    /// Trims leading/trailing whitespace and builds a [`ShortToken`], deterministically compacting
    /// purely ASCII-graphic symbols exceeding [`DEFAULT_MAX_SHORT_TOKEN_LEN`] into
    /// `<55-char-prefix>_<8-hex-hash>` so long mangled symbol anchors never bypass carrier
    /// coalescing. Whitespace or non-ASCII-graphic prose is still strictly rejected (`None`).
    pub fn from_trimmed_compacted(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_graphic()) {
            return None;
        }
        if trimmed.len() <= DEFAULT_MAX_SHORT_TOKEN_LEN {
            return Some(Self(trimmed.to_owned()));
        }
        let hash = fnv1a_hex(trimmed.as_bytes());
        let compact = format!("{}_{}", &trimmed[..55], &hash[..8]);
        Self::new(compact).ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ShortToken {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ShortToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ShortToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

/// Leniently deserializes a set of [`ShortToken`]s (skipping any legacy malformed entries
/// containing whitespace so previously persisted ledgers continue to load cleanly).
pub fn deserialize_short_token_set<'de, D>(
    deserializer: D,
) -> Result<BTreeSet<ShortToken>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Vec::<String>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|s| ShortToken::from_trimmed(&s))
        .collect())
}

/// Returns `true` when `surface_key` denotes a remote network URI or relative service route
/// whose `#fragment` must NOT be split as an intra-carrier local sub-anchor.
/// Local locator schemes (`file://`, `artifact://`, `local://`, `file:`, `artifact:`, `local:`)
/// and local filesystem paths (`/tmp/item.dat#sec`, `src/auth.rs#verify`) return `false` so
/// their `#anchor` coalesces cleanly onto the carrier.
fn is_remote_or_route_for_fragment(surface_key: &str) -> bool {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some((head, rest)) = trimmed.split_once(' ') {
        let rest_t = rest.trim();
        if !head.is_empty()
            && head.chars().all(|c| c.is_ascii_uppercase())
            && (rest_t.starts_with('/') || rest_t.contains("://"))
        {
            return true;
        }
    }
    if let Some((scheme, _)) = trimmed.split_once("://") {
        return !is_local_locator_scheme(scheme);
    }
    if trimmed.starts_with('/') {
        let before_hash = trimmed.split('#').next().unwrap_or(trimmed);
        if before_hash.contains('?') {
            return true;
        }
        if is_ephemeral_or_artifact_dir(before_hash) {
            return false;
        }
        let last_seg = before_hash.rsplit('/').next().unwrap_or("");
        return !last_seg.contains('.');
    }
    false
}

/// Splits an intra-carrier sub-anchor (`<carrier>::<anchor>` or `<carrier>#<anchor>`) into its
/// cohesive host carrier key plus a validated [`ShortToken`] sub-anchor.
///
/// Network/URI surfaces (e.g. `GET http://host/a`, `/api/v1/users`) are never coalesced and
/// return `(trimmed, None)` verbatim so distinct endpoints remain independently parallelizable.
pub fn split_carrier_and_sub_anchor(surface_key: &str) -> (String, Option<ShortToken>) {
    let trimmed = surface_key.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }

    // `::` denotes an intra-carrier symbol separator (even on scheme-prefixed local carriers like
    // `exec://artifact.bin::sym`), excluding IPv6 bracket literals (`http://[::1]:8080/api`).
    // Use `rsplit_once` so multi-segment identifiers (`pkg::mod::sym`) keep the full carrier.
    if let Some((carrier, anchor_raw)) = trimmed.rsplit_once("::") {
        let carrier_t = carrier.trim();
        let anchor_t = anchor_raw.trim();
        if !carrier_t.is_empty()
            && !carrier_t.contains('[')
            && !anchor_t.contains('/')
            && !anchor_t.contains(']')
            && let Some(anchor) = ShortToken::from_trimmed_compacted(anchor_t)
        {
            return (carrier_t.to_owned(), Some(anchor));
        }
    }

    if is_remote_or_route_for_fragment(trimmed) {
        return (trimmed.to_owned(), None);
    }

    if let Some((carrier, anchor_raw)) = trimmed.split_once('#') {
        let carrier_t = carrier.trim();
        if !carrier_t.is_empty()
            && let Some(anchor) = ShortToken::from_trimmed_compacted(anchor_raw)
        {
            return (carrier_t.to_owned(), Some(anchor));
        }
    }

    (trimmed.to_owned(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_token_rejects_prose_and_accepts_compact_identifiers() {
        assert!(ShortToken::new("transform_loop").is_ok());
        assert!(ShortToken::new("jump_table@0x2004").is_ok());
        assert!(ShortToken::new("try larger wordlist next").is_err());
        assert!(ShortToken::new("").is_err());
        assert!(ShortToken::new("line1\nline2").is_err());
        assert!(ShortToken::new("a".repeat(DEFAULT_MAX_SHORT_TOKEN_LEN + 1)).is_err());
    }

    #[test]
    fn coalesces_intra_carrier_symbols_but_preserves_distinct_urls() {
        let (c1, a1) = split_carrier_and_sub_anchor("module_a::dispatch@0x12b0");
        assert_eq!(c1, "module_a");
        assert_eq!(a1.as_ref().map(ShortToken::as_str), Some("dispatch@0x12b0"));

        let (c2, a2) = split_carrier_and_sub_anchor("artifact.bin#section_rodata");
        assert_eq!(c2, "artifact.bin");
        assert_eq!(a2.as_ref().map(ShortToken::as_str), Some("section_rodata"));

        let (u1, ua1) = split_carrier_and_sub_anchor("GET http://10.0.0.1/api/v1#frag");
        assert_eq!(u1, "GET http://10.0.0.1/api/v1#frag");
        assert!(ua1.is_none());

        let (u2, ua2) = split_carrier_and_sub_anchor("/admin/panel");
        assert_eq!(u2, "/admin/panel");
        assert!(ua2.is_none());

        // Scheme-prefixed local carrier with `::` coalesces cleanly, while IPv6 URLs do not.
        let (c3, a3) = split_carrier_and_sub_anchor("exec://artifact.bin::jump_table_0x2004");
        assert_eq!(c3, "exec://artifact.bin");
        assert_eq!(a3.as_ref().map(ShortToken::as_str), Some("jump_table_0x2004"));

        let (ipv6, ipv6_a) = split_carrier_and_sub_anchor("http://[::1]:8080/api");
        assert_eq!(ipv6, "http://[::1]:8080/api");
        assert!(ipv6_a.is_none());

        // Multi-segment `::` keeps the full carrier and peels only the trailing symbol anchor.
        let (c4, a4) = split_carrier_and_sub_anchor("pkg::module.bin::symbol@0x4040");
        assert_eq!(c4, "pkg::module.bin");
        assert_eq!(a4.as_ref().map(ShortToken::as_str), Some("symbol@0x4040"));

        // Local locator schemes and local file paths coalesce `#anchor`; relative routes do not.
        let (c5, a5) = split_carrier_and_sub_anchor("file:///tmp/sample.dat#section_a");
        assert_eq!(c5, "file:///tmp/sample.dat");
        assert_eq!(a5.as_ref().map(ShortToken::as_str), Some("section_a"));

        let (c6, a6) = split_carrier_and_sub_anchor("artifact://sample.dat#section_b");
        assert_eq!(c6, "artifact://sample.dat");
        assert_eq!(a6.as_ref().map(ShortToken::as_str), Some("section_b"));

        let (c7, a7) = split_carrier_and_sub_anchor("/tmp/sample.dat#section_c");
        assert_eq!(c7, "/tmp/sample.dat");
        assert_eq!(a7.as_ref().map(ShortToken::as_str), Some("section_c"));

        let (r1, ra1) = split_carrier_and_sub_anchor("/api/v1#frag");
        assert_eq!(r1, "/api/v1#frag");
        assert!(ra1.is_none());

        // Overlong ASCII-graphic sub-anchors deterministically compact into 64-char ShortToken.
        let long_sym = format!("sample.dat::{}", "x".repeat(80));
        let (c8, a8) = split_carrier_and_sub_anchor(&long_sym);
        assert_eq!(c8, "sample.dat");
        let a8_s = a8.expect("compacted anchor").as_str().to_owned();
        assert_eq!(a8_s.len(), DEFAULT_MAX_SHORT_TOKEN_LEN);
        assert!(a8_s.starts_with(&"x".repeat(55)));
    }
}
