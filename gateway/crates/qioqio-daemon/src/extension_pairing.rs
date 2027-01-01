//! In-memory short-lived pairing store for Chrome/Edge/Firefox browser extensions.
//!
//! Security invariants:
//! - Pairing state exists strictly in RAM (`180s` TTL, bounded to `16` active sessions).
//! - Neither `poll_secret` nor daemon `token` is ever included in public session views,
//!   deep-link URIs (`qioqio://extension/login?pairId=...`), SSE events, or logs.
//! - Approved sessions yield an origin-bound extension credential **at most once** to the exact same
//!   extension `Origin` presenting a constant-time-verified `poll_secret`.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::token::{constant_time_eq, generate_token};

pub const PAIRING_TTL_MS: u64 = 180_000;
pub const MAX_ACTIVE_SESSIONS: usize = 16;
const EXTENSION_CREDENTIAL_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_ACTIVE_CREDENTIALS: usize = 64;

#[derive(Debug)]
struct ScopedCredential {
    digest: String,
    approval_digest: String,
    expires_at: u64,
}

fn credential_digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionPairStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPairSessionView {
    pub pair_id: String,
    pub extension_id: String,
    pub extension_origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_hint: Option<String>,
    pub status: ExtensionPairStatus,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone)]
pub struct StartPairResult {
    pub pair_id: String,
    pub poll_secret: String,
    pub extension_id: String,
    pub login_uri: String,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollPairResult {
    Pending { expires_at: u64 },
    Approved,
    Rejected,
    Expired,
    NotFound,
}

#[derive(Debug, Clone)]
struct StoredPairSession {
    pair_id: String,
    poll_secret: String,
    extension_id: String,
    extension_origin: String,
    extension_name: Option<String>,
    browser_hint: Option<String>,
    status: ExtensionPairStatus,
    created_at: u64,
    expires_at: u64,
}

impl StoredPairSession {
    fn to_view(&self) -> ExtensionPairSessionView {
        ExtensionPairSessionView {
            pair_id: self.pair_id.clone(),
            extension_id: self.extension_id.clone(),
            extension_origin: self.extension_origin.clone(),
            extension_name: self.extension_name.clone(),
            browser_hint: self.browser_hint.clone(),
            status: self.status,
            created_at: self.created_at,
            expires_at: self.expires_at,
        }
    }
}

#[derive(Debug, Default)]
pub struct ExtensionPairingStore {
    sessions: Mutex<HashMap<String, StoredPairSession>>,
    credentials: Mutex<HashMap<String, ScopedCredential>>,
}

impl ExtensionPairingStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Issues separate execution and approval-decision credentials bound to `origin`.
    pub(crate) fn issue_scoped_credentials(&self, origin: &str, now_ms: u64) -> (String, String) {
        let token = generate_token();
        let approval_token = generate_token();
        let mut credentials = self.credentials.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        credentials.retain(|_, item| item.expires_at > now_ms);
        if !credentials.contains_key(origin) && credentials.len() >= MAX_ACTIVE_CREDENTIALS {
            let oldest = credentials.iter().min_by_key(|(_, item)| item.expires_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                credentials.remove(&oldest);
            }
        }
        credentials.insert(origin.to_owned(), ScopedCredential {
            digest: credential_digest(&token),
            approval_digest: credential_digest(&approval_token),
            expires_at: now_ms.saturating_add(EXTENSION_CREDENTIAL_TTL_MS),
        });
        (token, approval_token)
    }

    pub(crate) fn is_scoped_credential_valid(&self, origin: &str, token: &str, now_ms: u64) -> bool {
        let credentials = self.credentials.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        credentials.get(origin).is_some_and(|item| item.expires_at > now_ms
            && constant_time_eq(&credential_digest(token), &item.digest))
    }

    pub(crate) fn is_approval_credential_valid(&self, origin: &str, token: &str, now_ms: u64) -> bool {
        let credentials = self.credentials.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        credentials.get(origin).is_some_and(|item| item.expires_at > now_ms
            && constant_time_eq(&credential_digest(token), &item.approval_digest))
    }

    /// Returns `true` if at least one paired extension holds a non-expired scoped credential.
    #[must_use]
    pub fn has_active_credentials(&self, now_ms: u64) -> bool {
        let credentials = self
            .credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        credentials.values().any(|item| item.expires_at > now_ms)
    }

    fn prune_locked(map: &mut HashMap<String, StoredPairSession>, now_ms: u64) {
        map.retain(|_, s| s.expires_at > now_ms);
    }

    /// Create a new short-lived pairing session for an authenticated extension origin.
    ///
    /// # Errors
    /// Returns an error if active pairing capacity (`MAX_ACTIVE_SESSIONS`) is exhausted.
    pub fn start(
        &self,
        extension_origin: &str,
        extension_id: &str,
        extension_name: Option<String>,
        browser_hint: Option<String>,
        now_ms: u64,
    ) -> Result<StartPairResult, &'static str> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut guard, now_ms);
        if guard.len() >= MAX_ACTIVE_SESSIONS {
            return Err("too many concurrent extension pairing sessions");
        }
        let pair_id = format!("pair-{}", uuid::Uuid::new_v4().simple());
        let poll_secret = generate_token();
        let expires_at = now_ms.saturating_add(PAIRING_TTL_MS);
        let login_uri = format!("qioqio://extension/login?pairId={pair_id}");
        let stored = StoredPairSession {
            pair_id: pair_id.clone(),
            poll_secret: poll_secret.clone(),
            extension_id: extension_id.to_string(),
            extension_origin: extension_origin.to_string(),
            extension_name: extension_name
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            browser_hint: browser_hint
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            status: ExtensionPairStatus::Pending,
            created_at: now_ms,
            expires_at,
        };
        guard.insert(pair_id.clone(), stored);
        Ok(StartPairResult {
            pair_id,
            poll_secret,
            extension_id: extension_id.to_string(),
            login_uri,
            created_at: now_ms,
            expires_at,
        })
    }

    /// Return all non-expired pending pairing sessions sorted newest first.
    #[must_use]
    pub fn list_pending(&self, now_ms: u64) -> Vec<ExtensionPairSessionView> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut guard, now_ms);
        let mut out: Vec<ExtensionPairSessionView> = guard
            .values()
            .filter(|s| s.status == ExtensionPairStatus::Pending)
            .map(StoredPairSession::to_view)
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        out
    }

    /// Approve a pending pairing session from the authenticated desktop client.
    ///
    /// # Errors
    /// Returns a reason string if missing, expired, or already resolved.
    pub fn approve(&self, pair_id: &str, now_ms: u64) -> Result<ExtensionPairSessionView, &'static str> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut guard, now_ms);
        let Some(session) = guard.get_mut(pair_id) else {
            return Err("pairing session not found or expired");
        };
        if session.status != ExtensionPairStatus::Pending {
            return Err("pairing session already resolved");
        }
        session.status = ExtensionPairStatus::Approved;
        Ok(session.to_view())
    }

    /// Reject a pending pairing session from the authenticated desktop client.
    ///
    /// # Errors
    /// Returns a reason string if missing, expired, or already resolved.
    pub fn reject(&self, pair_id: &str, now_ms: u64) -> Result<ExtensionPairSessionView, &'static str> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut guard, now_ms);
        let Some(session) = guard.get_mut(pair_id) else {
            return Err("pairing session not found or expired");
        };
        if session.status != ExtensionPairStatus::Pending {
            return Err("pairing session already resolved");
        }
        session.status = ExtensionPairStatus::Rejected;
        Ok(session.to_view())
    }

    /// Poll a pairing session with strict origin + constant-time `poll_secret` verification.
    /// Approved/Rejected/Expired states are consumed once and immediately removed from RAM.
    pub fn poll(
        &self,
        pair_id: &str,
        poll_secret: &str,
        origin: &str,
        now_ms: u64,
    ) -> PollPairResult {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = guard.get(pair_id) else {
            return PollPairResult::NotFound;
        };
        if session.extension_origin != origin
            || !constant_time_eq(poll_secret, &session.poll_secret)
        {
            return PollPairResult::NotFound;
        }
        if session.expires_at <= now_ms {
            guard.remove(pair_id);
            return PollPairResult::Expired;
        }
        match session.status {
            ExtensionPairStatus::Pending => PollPairResult::Pending {
                expires_at: session.expires_at,
            },
            ExtensionPairStatus::Approved => {
                guard.remove(pair_id);
                PollPairResult::Approved
            }
            ExtensionPairStatus::Rejected => {
                guard.remove(pair_id);
                PollPairResult::Rejected
            }
            ExtensionPairStatus::Expired => {
                guard.remove(pair_id);
                PollPairResult::Expired
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_credential_is_bound_rotated_and_expires() {
        let store = ExtensionPairingStore::new();
        let (first, first_approval) = store.issue_scoped_credentials("a", 1_000);
        assert_ne!(first, first_approval);
        assert!(store.is_scoped_credential_valid("a", &first, 1_001));
        assert!(!store.is_scoped_credential_valid("a", &first_approval, 1_001));
        assert!(store.is_approval_credential_valid("a", &first_approval, 1_001));
        assert!(!store.is_approval_credential_valid("a", &first, 1_001));
        assert!(!store.is_scoped_credential_valid("b", &first, 1_001));
        assert!(!store.is_approval_credential_valid("b", &first_approval, 1_001));
        assert!(!store.is_scoped_credential_valid("a", &first, 1_000 + EXTENSION_CREDENTIAL_TTL_MS));
        assert!(!store.is_approval_credential_valid("a", &first_approval, 1_000 + EXTENSION_CREDENTIAL_TTL_MS));
        let (second, second_approval) = store.issue_scoped_credentials("a", 2_000);
        assert!(!store.is_scoped_credential_valid("a", &first, 2_000));
        assert!(!store.is_approval_credential_valid("a", &first_approval, 2_000));
        assert!(store.is_scoped_credential_valid("a", &second, 2_000));
        assert!(store.is_approval_credential_valid("a", &second_approval, 2_000));
    }

    #[test]
    fn start_approve_poll_is_single_use_and_origin_bound() {
        let store = ExtensionPairingStore::new();
        let origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
        let ext_id = "abcdefghijklmnopabcdefghijklmnop";

        let started = store
            .start(origin, ext_id, Some("QioQio Ext".into()), Some("Chrome".into()), 1_000)
            .unwrap();
        assert!(started.login_uri.starts_with("qioqio://extension/login?pairId=pair-"));

        // Pending list exposes metadata without poll_secret.
        let pending = store.list_pending(1_500);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].pair_id, started.pair_id);
        assert_eq!(pending[0].status, ExtensionPairStatus::Pending);

        // Wrong origin or wrong secret fails closed as NotFound.
        assert_eq!(
            store.poll(
                &started.pair_id,
                &started.poll_secret,
                "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                2_000
            ),
            PollPairResult::NotFound
        );
        assert_eq!(
            store.poll(&started.pair_id, "wrong-secret", origin, 2_000),
            PollPairResult::NotFound
        );

        // Before approval: Pending.
        assert_eq!(
            store.poll(&started.pair_id, &started.poll_secret, origin, 2_000),
            PollPairResult::Pending {
                expires_at: started.expires_at
            }
        );

        // Approve then poll once -> Approved; replay -> NotFound.
        let view = store.approve(&started.pair_id, 3_000).unwrap();
        assert_eq!(view.status, ExtensionPairStatus::Approved);
        assert!(store.list_pending(3_000).is_empty());
        assert_eq!(
            store.poll(&started.pair_id, &started.poll_secret, origin, 3_100),
            PollPairResult::Approved
        );
        assert_eq!(
            store.poll(&started.pair_id, &started.poll_secret, origin, 3_200),
            PollPairResult::NotFound
        );
    }

    #[test]
    fn reject_and_expiry_consume_safely() {
        let store = ExtensionPairingStore::new();
        let origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
        let s1 = store
            .start(origin, "abcdefghijklmnopabcdefghijklmnop", None, None, 10_000)
            .unwrap();
        store.reject(&s1.pair_id, 11_000).unwrap();
        assert_eq!(
            store.poll(&s1.pair_id, &s1.poll_secret, origin, 11_100),
            PollPairResult::Rejected
        );
        assert_eq!(
            store.poll(&s1.pair_id, &s1.poll_secret, origin, 11_200),
            PollPairResult::NotFound
        );

        let s2 = store
            .start(origin, "abcdefghijklmnopabcdefghijklmnop", None, None, 20_000)
            .unwrap();
        assert_eq!(
            store.poll(
                &s2.pair_id,
                &s2.poll_secret,
                origin,
                20_000 + PAIRING_TTL_MS + 1
            ),
            PollPairResult::Expired
        );
        assert!(store.approve(&s2.pair_id, 20_000 + PAIRING_TTL_MS + 2).is_err());
    }
}
