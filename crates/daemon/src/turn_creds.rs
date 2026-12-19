//! Ephemeral RFC TURN REST (`draft-uberti-behave-turn-rest-00`) credential minting for `coturn`.
//!
//! Never exposes static TURN passwords to remote clients. Instead, the Relay server holds a
//! high-entropy `COTURN_AUTH_SECRET` shared only with `coturn` (`use-auth-secret`) and mints
//! short-lived `HMAC-SHA1(secret, "<unix_expiry>:<peer_tag>")` credentials per active peer.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ring::hmac;
use serde::{Deserialize, Serialize};

/// Default TTL (`600s` = 10 minutes) for minted ephemeral TURN credentials.
pub const DEFAULT_TURN_TTL_SECS: u64 = 600;

/// Default STUN/TURN plain UDP+TCP port for dedicated QioQio `coturn`.
pub const DEFAULT_TURN_STUN_PORT: u16 = 3479;

/// Default TURNS over TLS TCP+UDP port for `coturn`.
pub const DEFAULT_TURN_TLS_PORT: u16 = 5349;

/// Single RTCIceServer-compatible entry delivered to Host and Browser peers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Server-side configuration for minting ephemeral `coturn` STUN/TURNS credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnRestConfig {
    pub domain: String,
    pub auth_secret: String,
    pub stun_port: u16,
    pub turns_port: u16,
    pub ttl_secs: u64,
    /// Include plain `turn:<domain>:<stun_port>` entries in addition to `turns:<domain>:<turns_port>`.
    /// Set to `false` when `stun_port` is shared with another unauthenticated STUN server and only
    /// `turns_port` uses `auth_secret`.
    pub include_plain_turn: bool,
}

impl TurnRestConfig {
    /// Creates a validated [`TurnRestConfig`] if both `domain` and `auth_secret` are non-empty.
    #[must_use]
    pub fn new(
        domain: impl Into<String>,
        auth_secret: impl Into<String>,
        stun_port: u16,
        turns_port: u16,
        ttl_secs: u64,
    ) -> Option<Self> {
        let domain = domain.into().trim().trim_end_matches('/').to_owned();
        let auth_secret = auth_secret.into().trim().to_owned();
        if domain.is_empty() || auth_secret.is_empty() {
            return None;
        }
        Some(Self {
            domain,
            auth_secret,
            stun_port: if stun_port == 0 {
                DEFAULT_TURN_STUN_PORT
            } else {
                stun_port
            },
            turns_port: if turns_port == 0 {
                DEFAULT_TURN_TLS_PORT
            } else {
                turns_port
            },
            ttl_secs: ttl_secs.clamp(60, 86_400),
            include_plain_turn: true,
        })
    }

    /// Configures whether plain `turn:` URLs on `stun_port` are included alongside `turns:`.
    #[must_use]
    pub fn with_plain_turn(mut self, enabled: bool) -> Self {
        self.include_plain_turn = enabled;
        self
    }

    /// Mints ephemeral STUN + TURN + TURNS ICE server entries for `peer_tag`.
    #[must_use]
    pub fn mint_ice_servers(&self, peer_tag: &str) -> Vec<IceServerConfig> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.mint_ice_servers_at(peer_tag, now_secs)
    }

    /// Deterministic variant of [`Self::mint_ice_servers`] for unit tests.
    #[must_use]
    pub fn mint_ice_servers_at(&self, peer_tag: &str, now_secs: u64) -> Vec<IceServerConfig> {
        let clean_tag: String = peer_tag
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(32)
            .collect();
        let tag = if clean_tag.is_empty() {
            "qioqio".to_owned()
        } else {
            clean_tag
        };
        let expiry = now_secs.saturating_add(self.ttl_secs);
        let username = format!("{expiry}:{tag}");
        let credential = hmac_sha1_b64(&self.auth_secret, &username);

        let mut turn_urls = Vec::with_capacity(3);
        if self.include_plain_turn {
            turn_urls.push(format!("turn:{}:{}?transport=udp", self.domain, self.stun_port));
            turn_urls.push(format!("turn:{}:{}?transport=tcp", self.domain, self.stun_port));
        }
        turn_urls.push(format!(
            "turns:{}:{}?transport=tcp",
            self.domain, self.turns_port
        ));

        vec![
            IceServerConfig {
                urls: vec![format!("stun:{}:{}", self.domain, self.stun_port)],
                username: None,
                credential: None,
            },
            IceServerConfig {
                urls: turn_urls,
                username: Some(username),
                credential: Some(credential),
            },
        ]
    }
}

fn hmac_sha1_b64(secret: &str, message: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret.as_bytes());
    let tag = hmac::sign(&key, message.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(tag.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mints_rfc_hmac_sha1_turn_credentials() {
        let cfg = TurnRestConfig::new(
            "qioqio-remote.hashing.cn",
            "test-secret-key",
            3479,
            5349,
            600,
        )
        .expect("valid config");
        let servers = cfg.mint_ice_servers_at("peer-1", 1_700_000_000);
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].urls, vec!["stun:qioqio-remote.hashing.cn:3479"]);
        assert!(servers[0].username.is_none());

        assert_eq!(
            servers[1].urls,
            vec![
                "turn:qioqio-remote.hashing.cn:3479?transport=udp",
                "turn:qioqio-remote.hashing.cn:3479?transport=tcp",
                "turns:qioqio-remote.hashing.cn:5349?transport=tcp",
            ]
        );
        assert_eq!(servers[1].username.as_deref(), Some("1700000600:peer-1"));
        let cred = servers[1].credential.as_deref().expect("credential");
        assert!(!cred.is_empty());
        // Base64 of 20-byte SHA-1 HMAC is always 28 characters ending with '='.
        assert_eq!(cred.len(), 28);
        assert!(cred.ends_with('='));

        let tls_only = cfg.with_plain_turn(false).mint_ice_servers_at("peer-1", 1_700_000_000);
        assert_eq!(tls_only[0].urls, vec!["stun:qioqio-remote.hashing.cn:3479"]);
        assert_eq!(
            tls_only[1].urls,
            vec!["turns:qioqio-remote.hashing.cn:5349?transport=tcp"]
        );
    }

    #[test]
    fn rejects_empty_domain_or_secret() {
        assert!(TurnRestConfig::new("", "sec", 3479, 5349, 600).is_none());
        assert!(TurnRestConfig::new("a.example.com", "  ", 3479, 5349, 600).is_none());
    }
}
