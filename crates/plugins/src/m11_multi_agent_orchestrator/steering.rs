//! Bounded, event-driven mid-run steering registry for active `FrontierDriver` worker slots.
//!
//! Principles (100% domain-agnostic):
//! 1. Preserve hot local context: deliver append-only `<steering_delta>` messages via
//!    [`SessionState::push_steering`] at the next safe tool-return boundary (zero KV-cache
//!    prefix invalidation, never interrupts in-flight tool execution).
//! 2. High-signal deterministic triggers only (`CrossSliceEvidence`, `ChannelUpgrade`,
//!    `TargetSupersededOrRetired`, `LeaseInvalidated`, `LocalSpinWarning`, `BudgetWrapUp`).
//! 3. Bounded & deduplicated: per-slot cap (`DEFAULT_MAX_STEERS_PER_SLOT`), per-key dedup,
//!    and cooldown pacing so steering never degrades into noisy chatter.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use qioqio_core::{SessionState, SteeringMessage};

use crate::m14_frontier_ledger::dimensions::{hosts_match, normalize_host_key};

pub const DEFAULT_MAX_STEERS_PER_SLOT: u8 = 3;
pub const DEFAULT_STEER_COOLDOWN_SECS: u64 = 15;
const MAX_STEERING_BODY_CHARS: usize = 320;

/// Deterministic event category justifying a mid-run steering injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteeringReason {
    CrossSliceEvidence,
    ChannelUpgrade,
    TargetSupersededOrRetired,
    LeaseInvalidated,
    LocalSpinWarning,
    BudgetWrapUp,
}

impl SteeringReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CrossSliceEvidence => "cross_slice_evidence",
            Self::ChannelUpgrade => "channel_upgrade",
            Self::TargetSupersededOrRetired => "target_superseded_or_retired",
            Self::LeaseInvalidated => "lease_invalidated",
            Self::LocalSpinWarning => "local_spin_warning",
            Self::BudgetWrapUp => "budget_wrap_up",
        }
    }

    /// Urgent lifecycle events bypass the inter-steer cooldown window (still subject to dedup and cap).
    pub const fn bypasses_cooldown(self) -> bool {
        matches!(
            self,
            Self::TargetSupersededOrRetired | Self::LeaseInvalidated | Self::BudgetWrapUp
        )
    }
}

struct RegisteredSlot {
    surface_key: String,
    target_host: Option<String>,
    session: Arc<dyn SessionState>,
    steers_sent: u8,
    max_steers: u8,
    last_steer_at: Option<Instant>,
    dedup_keys: BTreeSet<String>,
}

/// Shared thread-safe registry mapping active worker slots to their live [`SessionState`].
#[derive(Clone, Default)]
pub struct FocusSteeringRegistry {
    slots: Arc<StdMutex<HashMap<String, RegisteredSlot>>>,
    max_steers_per_slot: u8,
    cooldown: Duration,
}

impl std::fmt::Debug for FocusSteeringRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .slots
            .lock()
            .map(|g| g.len())
            .unwrap_or_default();
        f.debug_struct("FocusSteeringRegistry")
            .field("active_slots", &count)
            .field("max_steers_per_slot", &self.max_steers_per_slot)
            .finish()
    }
}

/// RAII guard that unregisters a worker slot from [`FocusSteeringRegistry`] on exit.
pub struct FocusSteeringGuard {
    registry: FocusSteeringRegistry,
    slot_id: String,
}

impl Drop for FocusSteeringGuard {
    fn drop(&mut self) {
        self.registry.unregister(&self.slot_id);
    }
}

impl FocusSteeringRegistry {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_MAX_STEERS_PER_SLOT,
            Duration::from_secs(DEFAULT_STEER_COOLDOWN_SECS),
        )
    }

    pub fn with_limits(max_steers_per_slot: u8, cooldown: Duration) -> Self {
        Self {
            slots: Arc::new(StdMutex::new(HashMap::new())),
            max_steers_per_slot: max_steers_per_slot.max(1),
            cooldown,
        }
    }

    /// Registers an active slot and returns an RAII guard that removes it when dropped.
    pub fn register_slot(
        &self,
        slot_id: impl Into<String>,
        surface_key: impl Into<String>,
        target_host: Option<&str>,
        session: Arc<dyn SessionState>,
    ) -> FocusSteeringGuard {
        let sid = slot_id.into();
        let norm_host = target_host
            .map(normalize_host_key)
            .filter(|h| !h.is_empty());
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            sid.clone(),
            RegisteredSlot {
                surface_key: surface_key.into(),
                target_host: norm_host,
                session,
                steers_sent: 0,
                max_steers: self.max_steers_per_slot,
                last_steer_at: None,
                dedup_keys: BTreeSet::new(),
            },
        );
        FocusSteeringGuard {
            registry: self.clone(),
            slot_id: sid,
        }
    }

    pub fn unregister(&self, slot_id: &str) {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(slot_id);
    }

    pub fn active_count(&self) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Delivers a bounded, deduplicated `<steering_delta>` to one specific active slot.
    pub async fn steer_slot(
        &self,
        slot_id: &str,
        reason: SteeringReason,
        dedup_key: &str,
        body: &str,
    ) -> bool {
        let target_session = {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get_mut(slot_id)
                .and_then(|slot| self.try_reserve_steer(slot, reason, dedup_key))
        };
        if let Some(session) = target_session {
            let msg = format_steering_delta(reason, body);
            return session
                .push_steering(SteeringMessage::new(msg, "frontier_steering"))
                .await
                .is_ok();
        }
        false
    }

    /// Delivers a bounded `<steering_delta>` to all active slots targeting a matching host
    /// (or all active slots if `target_host` is `None`), optionally excluding `exclude_slot_id`.
    pub async fn steer_matching_hosts(
        &self,
        target_host: Option<&str>,
        exclude_slot_id: Option<&str>,
        reason: SteeringReason,
        dedup_key: &str,
        body: &str,
    ) -> usize {
        let norm_host = target_host
            .map(normalize_host_key)
            .filter(|h| !h.is_empty());
        let sessions: Vec<Arc<dyn SessionState>> = {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            for (sid, slot) in guard.iter_mut() {
                if exclude_slot_id.is_some_and(|ex| ex == sid) {
                    continue;
                }
                let host_ok = match (&norm_host, &slot.target_host) {
                    (Some(h), Some(sh)) => hosts_match(h, sh),
                    (None, _) => true,
                    (Some(_), None) => false,
                };
                if !host_ok {
                    continue;
                }
                if let Some(session) = self.try_reserve_steer(slot, reason, dedup_key) {
                    matched.push(session);
                }
            }
            matched
        };
        let msg = format_steering_delta(reason, body);
        let mut delivered = 0usize;
        for session in sessions {
            if session
                .push_steering(SteeringMessage::new(msg.clone(), "frontier_steering"))
                .await
                .is_ok()
            {
                delivered += 1;
            }
        }
        delivered
    }

    /// Delivers a bounded `<steering_delta>` to active slots whose `surface_key` equals or
    /// starts with `surface_or_prefix` (used when Synthesizer merges/retires/defers a surface).
    pub async fn steer_matching_surface(
        &self,
        surface_or_prefix: &str,
        reason: SteeringReason,
        dedup_key: &str,
        body: &str,
    ) -> usize {
        let sel = surface_or_prefix.trim();
        if sel.is_empty() {
            return 0;
        }
        let sessions: Vec<Arc<dyn SessionState>> = {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            for slot in guard.values_mut() {
                let hit = slot.surface_key == sel
                    || (sel.len() >= 4 && slot.surface_key.starts_with(sel));
                if !hit {
                    continue;
                }
                if let Some(session) = self.try_reserve_steer(slot, reason, dedup_key) {
                    matched.push(session);
                }
            }
            matched
        };
        let msg = format_steering_delta(reason, body);
        let mut delivered = 0usize;
        for session in sessions {
            if session
                .push_steering(SteeringMessage::new(msg.clone(), "frontier_steering"))
                .await
                .is_ok()
            {
                delivered += 1;
            }
        }
        delivered
    }

    fn try_reserve_steer(
        &self,
        slot: &mut RegisteredSlot,
        reason: SteeringReason,
        dedup_key: &str,
    ) -> Option<Arc<dyn SessionState>> {
        if slot.steers_sent >= slot.max_steers {
            return None;
        }
        let dk = dedup_key.trim();
        if !dk.is_empty() && slot.dedup_keys.contains(dk) {
            return None;
        }
        let now = Instant::now();
        if !reason.bypasses_cooldown()
            && let Some(prev) = slot.last_steer_at
            && now.duration_since(prev) < self.cooldown
        {
            return None;
        }
        slot.steers_sent = slot.steers_sent.saturating_add(1);
        slot.last_steer_at = Some(now);
        if !dk.is_empty() {
            slot.dedup_keys.insert(dk.to_owned());
        }
        Some(Arc::clone(&slot.session))
    }
}

fn format_steering_delta(reason: SteeringReason, body: &str) -> String {
    let clipped: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_STEERING_BODY_CHARS)
        .collect();
    format!(
        "<steering_delta reason=\"{}\">\n{}\n</steering_delta>",
        reason.as_str(),
        clipped
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{BudgetLimits, DefaultSessionState, InMemoryEventLog, SessionId};

    fn mk_session(name: &str) -> Arc<dyn SessionState> {
        Arc::new(DefaultSessionState::new(
            SessionId::from_string(name),
            Arc::new(InMemoryEventLog::new()),
            BudgetLimits::default(),
            Vec::new(),
        ))
    }

    #[tokio::test]
    async fn registry_enforces_dedup_cooldown_cap_and_raii_cleanup() {
        let reg = FocusSteeringRegistry::with_limits(2, Duration::from_secs(60));
        let s1 = mk_session("slot-1");
        let s2 = mk_session("slot-2");

        let g1 = reg.register_slot("slot-1", "http://10.0.0.2/a", Some("10.0.0.2"), Arc::clone(&s1));
        let _g2 = reg.register_slot("slot-2", "http://10.0.0.3/b", Some("10.0.0.3"), Arc::clone(&s2));
        assert_eq!(reg.active_count(), 2);

        // Host-scoped steering hits slot-1 only (excluding slot-2) and deduplicates identical key.
        let n1 = reg
            .steer_matching_hosts(
                Some("10.0.0.2"),
                Some("slot-2"),
                SteeringReason::CrossSliceEvidence,
                "ev-1",
                "Verified new upstream channel on 10.0.0.2.",
            )
            .await;
        assert_eq!(n1, 1);
        let dup = reg
            .steer_matching_hosts(
                Some("10.0.0.2"),
                None,
                SteeringReason::CrossSliceEvidence,
                "ev-1",
                "duplicate",
            )
            .await;
        assert_eq!(dup, 0);

        // Non-urgent second steer within 60s cooldown is suppressed.
        let cooled = reg
            .steer_slot("slot-1", SteeringReason::LocalSpinWarning, "spin-1", "pivot")
            .await;
        assert!(!cooled);

        // Urgent TargetSupersededOrRetired bypasses cooldown up to max_steers (2).
        let urgent = reg
            .steer_matching_surface(
                "http://10.0.0.2/a",
                SteeringReason::TargetSupersededOrRetired,
                "retire-1",
                "Surface merged by synthesizer; wrap up cleanly.",
            )
            .await;
        assert_eq!(urgent, 1);

        // 3rd steer hits cap=2 and is dropped.
        let capped = reg
            .steer_slot("slot-1", SteeringReason::BudgetWrapUp, "wrap-1", "wrap")
            .await;
        assert!(!capped);

        let drained = s1.drain_steering().await.unwrap();
        assert_eq!(drained.len(), 2);
        assert!(drained[0].content.contains("reason=\"cross_slice_evidence\""));
        assert!(drained[1].content.contains("reason=\"target_superseded_or_retired\""));
        assert!(s2.drain_steering().await.unwrap().is_empty());

        drop(g1);
        assert_eq!(reg.active_count(), 1);
    }
}
