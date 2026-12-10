//! Short-lived QR/code device pairing, scoped RBAC roles, 30-second single-use WebSocket tickets,
//! and instant Kill Switch revocation for Mobile / Browser Remote Hub clients.
//!
//! Security invariants:
//! - Long-lived `device_token` values are NEVER stored in plaintext (only SHA-256 digests).
//! - Pairing challenges live strictly in RAM (`180s` TTL, bounded to `16` active slots) and yield
//!   the newly minted `device_token` **at most once** to the exact holder of `poll_secret`.
//! - Browser WebSocket upgrades NEVER accept long-lived tokens in URL query parameters; clients
//!   exchange `Authorization: Bearer <device_token>` over HTTPS `POST /api/remote/ws-ticket`
//!   for a single-use 30-second ticket burned atomically on upgrade.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::e2ee::E2eeChannel;
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::constant_time_eq;
use crate::remote_protocol::sha256_hex;

/// Default TTL for an in-memory pairing challenge (`180s`).
pub const REMOTE_PAIRING_TTL_MS: u64 = 180_000;

/// Default TTL for a single-use browser WebSocket upgrade ticket (`30s`).
pub const WS_TICKET_TTL_MS: u64 = 30_000;

/// Maximum concurrent active pairing challenges.
pub const MAX_PENDING_PAIRINGS: usize = 16;

/// Scoped RBAC role assigned to a paired Mobile / Browser device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// Read-only access to session timelines, status, and Git diffs.
    Viewer,
    /// Can send prompts, steer agents, approve/deny standard HITL, and cancel/compact turns.
    #[default]
    Operator,
    /// Full control including high-risk HITL approvals, creating sessions, and remote shutdown.
    Admin,
}

impl DeviceRole {
    #[must_use]
    pub const fn can_interact(self) -> bool {
        matches!(self, Self::Operator | Self::Admin)
    }

    #[must_use]
    pub const fn can_admin(self) -> bool {
        matches!(self, Self::Admin)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }
}

/// Lifecycle state of a pairing challenge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairChallengeStatus {
    WaitingForClaim,
    PendingApproval,
    Approved,
    Rejected,
    Expired,
}

/// Public view of a pairing challenge shown in Desktop UI / CLI (never contains secrets/tokens).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairChallengeView {
    pub pair_id: String,
    pub confirm_code: String,
    pub status: PairChallengeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub requested_role: DeviceRole,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Public view of an approved paired device (never contains plaintext token).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceView {
    pub device_id: String,
    pub name: String,
    pub role: DeviceRole,
    pub created_at_ms: u64,
    pub last_seen_ms: u64,
    pub revoked: bool,
}

/// Result returned when a mobile/browser polls `GET /api/remote/pair/poll`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairPollOutcome {
    Pending {
        confirm_code: String,
        expires_at_ms: u64,
    },
    Approved {
        device_id: String,
        device_token: String,
        role: DeviceRole,
    },
    Rejected,
    Expired,
    NotFound,
}

#[derive(Clone, Debug)]
struct StoredChallenge {
    pair_id: String,
    confirm_code: String,
    poll_secret: Option<String>,
    device_name: Option<String>,
    requested_role: DeviceRole,
    granted_role: DeviceRole,
    status: PairChallengeStatus,
    created_at_ms: u64,
    expires_at_ms: u64,
    one_time_device_id: Option<String>,
    one_time_token: Option<String>,
}

impl StoredChallenge {
    fn to_view(&self) -> PairChallengeView {
        PairChallengeView {
            pair_id: self.pair_id.clone(),
            confirm_code: self.confirm_code.clone(),
            status: self.status,
            device_name: self.device_name.clone(),
            requested_role: self.requested_role,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }
}

#[derive(Clone, Debug)]
struct StoredDevice {
    device_id: String,
    name: String,
    role: DeviceRole,
    token_sha256: String,
    created_at_ms: u64,
    last_seen_ms: u64,
    revoked: bool,
}

impl StoredDevice {
    fn to_view(&self) -> PairedDeviceView {
        PairedDeviceView {
            device_id: self.device_id.clone(),
            name: self.name.clone(),
            role: self.role,
            created_at_ms: self.created_at_ms,
            last_seen_ms: self.last_seen_ms,
            revoked: self.revoked,
        }
    }
}

#[derive(Clone, Debug)]
struct StoredWsTicket {
    device_id: String,
    role: DeviceRole,
    expires_at_ms: u64,
}

#[derive(Default)]
struct StoreInner {
    challenges: HashMap<String, StoredChallenge>,
    devices: HashMap<String, StoredDevice>,
    ws_tickets: HashMap<String, StoredWsTicket>,
}

/// Thread-safe in-memory device pairing, RBAC, and WebSocket ticket store.
#[derive(Default)]
pub struct RemotePairingStore {
    inner: Mutex<StoreInner>,
}

impl RemotePairingStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn prune(inner: &mut StoreInner, now_ms: u64) {
        inner
            .challenges
            .retain(|_, c| c.expires_at_ms.saturating_add(60_000) > now_ms);
        inner.ws_tickets.retain(|_, t| t.expires_at_ms > now_ms);
    }

    /// Creates a new short-lived QR/code pairing challenge (shown on Desktop or CLI).
    pub fn start_pairing(&self) -> DaemonResult<PairChallengeView> {
        let now = Self::now_ms();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DaemonError::Backend("pairing store lock poisoned".to_owned()))?;
        Self::prune(&mut guard, now);

        let active_count = guard
            .challenges
            .values()
            .filter(|c| {
                matches!(
                    c.status,
                    PairChallengeStatus::WaitingForClaim | PairChallengeStatus::PendingApproval
                ) && c.expires_at_ms > now
            })
            .count();
        if active_count >= MAX_PENDING_PAIRINGS {
            return Err(DaemonError::RateLimited(
                "too many active pairing challenges; wait or cancel existing challenges".to_owned(),
            ));
        }

        let pair_id = format!("pair-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let numeric = (Uuid::new_v4().as_u128() % 1_000_000) as u32;
        let confirm_code = format!("{numeric:06}");
        let challenge = StoredChallenge {
            pair_id: pair_id.clone(),
            confirm_code,
            poll_secret: None,
            device_name: None,
            requested_role: DeviceRole::Operator,
            granted_role: DeviceRole::Operator,
            status: PairChallengeStatus::WaitingForClaim,
            created_at_ms: now,
            expires_at_ms: now.saturating_add(REMOTE_PAIRING_TTL_MS),
            one_time_device_id: None,
            one_time_token: None,
        };
        let view = challenge.to_view();
        guard.challenges.insert(pair_id, challenge);
        Ok(view)
    }

    /// Claimed by a mobile/browser client scanning the QR code or entering `pair_id`.
    /// Returns `(poll_secret, confirm_code)` so the user can verify the 6-digit code before approving.
    pub fn claim_pairing(
        &self,
        pair_id: &str,
        device_name: String,
        requested_role: DeviceRole,
    ) -> DaemonResult<(String, String)> {
        let now = Self::now_ms();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DaemonError::Backend("pairing store lock poisoned".to_owned()))?;
        Self::prune(&mut guard, now);

        let challenge = guard
            .challenges
            .get_mut(pair_id)
            .ok_or_else(|| DaemonError::InvalidTarget("unknown or expired pair_id".to_owned()))?;
        if challenge.expires_at_ms <= now {
            challenge.status = PairChallengeStatus::Expired;
            return Err(DaemonError::Timeout("pairing challenge expired".to_owned()));
        }
        if challenge.status != PairChallengeStatus::WaitingForClaim {
            return Err(DaemonError::Unauthorized(
                "pairing challenge already claimed".to_owned(),
            ));
        }

        let poll_secret = E2eeChannel::random_hex_token()?;
        let clean_name = device_name.trim();
        challenge.device_name = Some(if clean_name.is_empty() {
            "Remote Browser".to_owned()
        } else {
            clean_name.chars().take(64).collect()
        });
        challenge.requested_role = requested_role;
        challenge.poll_secret = Some(poll_secret.clone());
        challenge.status = PairChallengeStatus::PendingApproval;
        Ok((poll_secret, challenge.confirm_code.clone()))
    }

    /// Approved by the local host owner (Desktop UI or CLI), minting a scoped one-time device token.
    pub fn approve_pairing(
        &self,
        pair_id: &str,
        granted_role: DeviceRole,
    ) -> DaemonResult<PairedDeviceView> {
        let now = Self::now_ms();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DaemonError::Backend("pairing store lock poisoned".to_owned()))?;
        Self::prune(&mut guard, now);

        let challenge = guard
            .challenges
            .get_mut(pair_id)
            .ok_or_else(|| DaemonError::InvalidTarget("unknown pair_id".to_owned()))?;
        if challenge.expires_at_ms <= now {
            challenge.status = PairChallengeStatus::Expired;
            return Err(DaemonError::Timeout("pairing challenge expired".to_owned()));
        }
        if challenge.status != PairChallengeStatus::PendingApproval {
            return Err(DaemonError::InvalidTarget(
                "pairing challenge is not pending approval".to_owned(),
            ));
        }

        let device_id = format!("dev-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let device_token = E2eeChannel::random_hex_token()?;
        let token_sha256 = sha256_hex(device_token.as_bytes());
        let name = challenge
            .device_name
            .clone()
            .unwrap_or_else(|| "Remote Device".to_owned());

        let device = StoredDevice {
            device_id: device_id.clone(),
            name,
            role: granted_role,
            token_sha256,
            created_at_ms: now,
            last_seen_ms: now,
            revoked: false,
        };
        let view = device.to_view();

        challenge.granted_role = granted_role;
        challenge.status = PairChallengeStatus::Approved;
        challenge.one_time_device_id = Some(device_id.clone());
        challenge.one_time_token = Some(device_token);

        guard.devices.insert(device_id, device);
        Ok(view)
    }

    /// Rejects a pending pairing challenge.
    pub fn reject_pairing(&self, pair_id: &str) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if let Some(ch) = guard.challenges.get_mut(pair_id) {
            ch.status = PairChallengeStatus::Rejected;
            ch.one_time_token = None;
            return true;
        }
        false
    }

    /// Polled by the claiming mobile/browser client presenting `poll_secret`.
    /// Yields `device_token` **at most once** upon approval.
    pub fn poll_pairing(&self, pair_id: &str, poll_secret: &str) -> PairPollOutcome {
        let now = Self::now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return PairPollOutcome::NotFound;
        };
        let Some(ch) = guard.challenges.get_mut(pair_id) else {
            return PairPollOutcome::NotFound;
        };
        let Some(expected_secret) = ch.poll_secret.as_deref() else {
            return PairPollOutcome::NotFound;
        };
        if !constant_time_eq(expected_secret.as_bytes(), poll_secret.as_bytes()) {
            return PairPollOutcome::NotFound;
        }
        if ch.expires_at_ms <= now {
            ch.status = PairChallengeStatus::Expired;
            ch.one_time_token = None;
            return PairPollOutcome::Expired;
        }
        match ch.status {
            PairChallengeStatus::WaitingForClaim | PairChallengeStatus::PendingApproval => {
                PairPollOutcome::Pending {
                    confirm_code: ch.confirm_code.clone(),
                    expires_at_ms: ch.expires_at_ms,
                }
            }
            PairChallengeStatus::Approved => {
                if let (Some(device_id), Some(device_token)) =
                    (ch.one_time_device_id.take(), ch.one_time_token.take())
                {
                    PairPollOutcome::Approved {
                        device_id,
                        device_token,
                        role: ch.granted_role,
                    }
                } else {
                    PairPollOutcome::Expired
                }
            }
            PairChallengeStatus::Rejected => PairPollOutcome::Rejected,
            PairChallengeStatus::Expired => PairPollOutcome::Expired,
        }
    }

    /// Pre-provisions a paired device directly (useful for CLI scripting and automated tests).
    pub fn provision_device(
        &self,
        name: impl Into<String>,
        role: DeviceRole,
    ) -> DaemonResult<(PairedDeviceView, String)> {
        let now = Self::now_ms();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DaemonError::Backend("pairing store lock poisoned".to_owned()))?;
        let device_id = format!("dev-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let token = E2eeChannel::random_hex_token()?;
        let device = StoredDevice {
            device_id: device_id.clone(),
            name: name.into(),
            role,
            token_sha256: sha256_hex(token.as_bytes()),
            created_at_ms: now,
            last_seen_ms: now,
            revoked: false,
        };
        let view = device.to_view();
        guard.devices.insert(device_id, device);
        Ok((view, token))
    }

    /// Verifies a Bearer `device_token` and updates `last_seen_ms`.
    pub fn verify_device_token(&self, bearer_token: &str) -> Option<PairedDeviceView> {
        let now = Self::now_ms();
        let digest = sha256_hex(bearer_token.trim().as_bytes());
        let mut guard = self.inner.lock().ok()?;
        for dev in guard.devices.values_mut() {
            if !dev.revoked && constant_time_eq(dev.token_sha256.as_bytes(), digest.as_bytes()) {
                dev.last_seen_ms = now;
                return Some(dev.to_view());
            }
        }
        None
    }

    /// Exchanges a valid `device_token` for a single-use 30-second WebSocket upgrade ticket.
    pub fn mint_ws_ticket(&self, bearer_token: &str) -> DaemonResult<(String, PairedDeviceView)> {
        let dev = self
            .verify_device_token(bearer_token)
            .ok_or_else(|| DaemonError::Unauthorized("invalid or revoked device token".to_owned()))?;
        let ticket = E2eeChannel::random_hex_token()?;
        let ticket_hash = sha256_hex(ticket.as_bytes());
        let now = Self::now_ms();

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DaemonError::Backend("pairing store lock poisoned".to_owned()))?;
        Self::prune(&mut guard, now);
        guard.ws_tickets.insert(
            ticket_hash,
            StoredWsTicket {
                device_id: dev.device_id.clone(),
                role: dev.role,
                expires_at_ms: now.saturating_add(WS_TICKET_TTL_MS),
            },
        );
        Ok((ticket, dev))
    }

    /// Atomically burns a single-use WebSocket upgrade ticket, verifying the owning device is
    /// still unrevoked and the ticket has not expired.
    pub fn consume_ws_ticket(&self, raw_ticket: &str) -> Option<(String, DeviceRole)> {
        let now = Self::now_ms();
        let ticket_hash = sha256_hex(raw_ticket.trim().as_bytes());
        let mut guard = self.inner.lock().ok()?;
        let entry = guard.ws_tickets.remove(&ticket_hash)?;
        if entry.expires_at_ms <= now {
            return None;
        }
        let dev = guard.devices.get(&entry.device_id)?;
        if dev.revoked {
            return None;
        }
        Some((entry.device_id, entry.role))
    }

    #[must_use]
    pub fn list_pending_pairings(&self) -> Vec<PairChallengeView> {
        let now = Self::now_ms();
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        Self::prune(&mut guard, now);
        let mut list: Vec<_> = guard
            .challenges
            .values()
            .filter(|c| {
                c.expires_at_ms > now
                    && matches!(
                        c.status,
                        PairChallengeStatus::WaitingForClaim | PairChallengeStatus::PendingApproval
                    )
            })
            .map(StoredChallenge::to_view)
            .collect();
        list.sort_by_key(|c| std::cmp::Reverse(c.created_at_ms));
        list
    }

    #[must_use]
    pub fn list_devices(&self) -> Vec<PairedDeviceView> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let mut list: Vec<_> = guard
            .devices
            .values()
            .filter(|d| !d.revoked)
            .map(StoredDevice::to_view)
            .collect();
        list.sort_by_key(|d| std::cmp::Reverse(d.last_seen_ms));
        list
    }

    /// Revokes a single paired device and invalidates all its pending WS tickets.
    pub fn revoke_device(&self, device_id: &str) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        guard.ws_tickets.retain(|_, t| t.device_id != device_id);
        if let Some(dev) = guard.devices.get_mut(device_id) {
            dev.revoked = true;
            return true;
        }
        false
    }

    /// Emergency Kill Switch: revokes every paired device, pending ticket, and pending challenge.
    pub fn revoke_all_devices(&self) -> usize {
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        let mut count = 0;
        for dev in guard.devices.values_mut() {
            if !dev.revoked {
                dev.revoked = true;
                count += 1;
            }
        }
        guard.ws_tickets.clear();
        guard.challenges.clear();
        count
    }
}
