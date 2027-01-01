//! Per-member slot state, compliance validation, lifecycle teardown/reset, and turn orchestration.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use anyhow::{Result, bail};
use qioqio_core::{AgentRunOutcome, RunTermination, SteeringMessage};
use qioqio_daemon::local_session::{
    LocalSessionOutput, RoomFeedKind, RoomMemberSpec, RoomMemberState, RoomTaskIsolation,
    RoomTaskWorktree,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::interactive::controller::{ControllerCommand, InteractiveSessionController};
use crate::policy::SecretRedactor;

use super::RoomShared;
use super::feed::{DEFAULT_DELTA_MAX_CHARS, DEFAULT_DELTA_MAX_ENTRIES};
use super::member_acp::{AcpMemberRuntime, execute_acp_member_turn};
use super::member_native::{NativeMemberRuntime, execute_native_member_turn};
use super::worktree::{cleanup_task_worktree_if_clean, provision_task_worktree};

pub(super) struct ActiveTurnControl {
    pub(super) cancel_tx: watch::Sender<bool>,
    pub(super) native_controller: Option<InteractiveSessionController>,
    pub(super) acp_steer_tx: Option<mpsc::UnboundedSender<String>>,
}

#[derive(Clone, Debug)]
pub(super) struct PendingSteer {
    pub(super) prompt: String,
    pub(super) request_id: Option<String>,
    pub(super) private: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteerDelivery {
    DeliveredLive,
    QueuedForActiveTurn,
    MemberIdle,
}

#[derive(Default)]
struct SlotSteerState {
    turn_in_flight: bool,
    current_private: bool,
    pending_cancel: bool,
    active_control: Option<ActiveTurnControl>,
    pending_steers: Vec<PendingSteer>,
}

pub(super) struct ActiveControlGuard {
    slot: Arc<MemberSlot>,
}

impl ActiveControlGuard {
    pub(super) fn new(slot: Arc<MemberSlot>) -> Self {
        Self { slot }
    }
}

impl Drop for ActiveControlGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.steer_state.lock() {
            guard.active_control = None;
        }
    }
}

pub(super) struct TurnInFlightGuard {
    slot: Arc<MemberSlot>,
    armed: bool,
}

impl TurnInFlightGuard {
    fn new(slot: Arc<MemberSlot>, private: bool) -> Self {
        if let Ok(mut guard) = slot.steer_state.lock() {
            guard.turn_in_flight = true;
            guard.current_private = private;
            guard.pending_cancel = false;
        }
        Self { slot, armed: true }
    }

    fn set_private(&self, private: bool) {
        if let Ok(mut guard) = self.slot.steer_state.lock() {
            guard.current_private = private;
            guard.pending_cancel = false;
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn clear_and_disarm(&mut self, clear_pending: bool) {
        if let Ok(mut guard) = self.slot.steer_state.lock() {
            guard.turn_in_flight = false;
            guard.pending_cancel = false;
            guard.active_control = None;
            if clear_pending {
                guard.pending_steers.clear();
            }
        }
        self.armed = false;
    }
}

impl Drop for TurnInFlightGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut guard) = self.slot.steer_state.lock()
        {
            guard.turn_in_flight = false;
            guard.pending_cancel = false;
            guard.active_control = None;
        }
    }
}

/// Emits a fail-closed terminal turn error if a spawned member turn task panics before
/// reaching its normal `RoomMemberTurnFinished` emission.
struct TurnPanicFinalizer {
    shared: Arc<RoomShared>,
    member_id: String,
    handle: String,
    turn_id: String,
    private: bool,
    armed: bool,
}

impl TurnPanicFinalizer {
    fn new(
        shared: Arc<RoomShared>,
        member_id: String,
        handle: String,
        turn_id: String,
        private: bool,
    ) -> Self {
        Self {
            shared,
            member_id,
            handle,
            turn_id,
            private,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TurnPanicFinalizer {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.shared
            .drop_pending_approvals_for_member(&self.member_id);
        let msg = "Room member turn terminated unexpectedly.".to_owned();
        let _ = self.shared.output.emit(&LocalSessionOutput::RoomMemberTurnFinished {
            member_id: self.member_id.clone(),
            handle: self.handle.clone(),
            turn_id: self.turn_id.clone(),
            final_text: String::new(),
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            error: Some(msg),
            task_worktree: None,
            private: self.private,
        });
        let _ = self.shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id: self.member_id.clone(),
            handle: self.handle.clone(),
            state: RoomMemberState::Error,
            active_tool: None,
            turn_id: None,
        });
    }
}

pub(super) struct MemberSlot {
    spec: StdRwLock<RoomMemberSpec>,
    pub(super) last_seen_seq: AtomicU64,
    pub(super) runtime_generation: AtomicU64,
    pub(super) exec_lock: AsyncMutex<()>,
    pub(super) runtime: AsyncMutex<Option<MemberRuntime>>,
    steer_state: StdMutex<SlotSteerState>,
}

impl MemberSlot {
    pub(super) fn new(spec: RoomMemberSpec) -> Self {
        Self::with_last_seen_seq(spec, 0)
    }

    pub(super) fn with_last_seen_seq(spec: RoomMemberSpec, last_seen_seq: u64) -> Self {
        Self {
            spec: StdRwLock::new(spec),
            last_seen_seq: AtomicU64::new(last_seen_seq),
            runtime_generation: AtomicU64::new(0),
            exec_lock: AsyncMutex::new(()),
            runtime: AsyncMutex::new(None),
            steer_state: StdMutex::new(SlotSteerState::default()),
        }
    }

    pub(super) fn install_active_control(&self, ctrl: ActiveTurnControl) -> Vec<PendingSteer> {
        let mut guard = self
            .steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.pending_cancel {
            let _ = ctrl.cancel_tx.send(true);
            if let Some(native) = &ctrl.native_controller {
                let _ = native.send(ControllerCommand::CancelTurn);
            }
        }
        let cur_private = guard.current_private;
        guard.active_control = Some(ctrl);
        let mut matching = Vec::new();
        let mut remaining = Vec::new();
        for steer in std::mem::take(&mut guard.pending_steers) {
            if steer.private == cur_private {
                matching.push(steer);
            } else {
                remaining.push(steer);
            }
        }
        guard.pending_steers = remaining;
        matching
    }

    pub(super) fn is_turn_in_flight(&self) -> bool {
        self.steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .turn_in_flight
    }

    pub(super) fn is_pending_cancel(&self) -> bool {
        self.steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_cancel
    }

    pub(super) fn take_pending_steers_for_current_channel(&self) -> Vec<PendingSteer> {
        let mut guard = self
            .steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cur_private = guard.current_private;
        let mut matching = Vec::new();
        let mut remaining = Vec::new();
        for steer in std::mem::take(&mut guard.pending_steers) {
            if steer.private == cur_private {
                matching.push(steer);
            } else {
                remaining.push(steer);
            }
        }
        guard.pending_steers = remaining;
        matching
    }

    fn finish_turn_or_take_pending(&self) -> Option<Vec<PendingSteer>> {
        let mut guard = self
            .steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_control = None;
        if let Some(first) = guard.pending_steers.first() {
            let batch_private = first.private;
            let mut batch = Vec::new();
            let mut remaining = Vec::new();
            let mut splitting = false;
            for steer in std::mem::take(&mut guard.pending_steers) {
                if !splitting && steer.private == batch_private {
                    batch.push(steer);
                } else {
                    splitting = true;
                    remaining.push(steer);
                }
            }
            guard.pending_steers = remaining;
            return Some(batch);
        }
        guard.turn_in_flight = false;
        guard.pending_cancel = false;
        None
    }

    pub(super) fn spec_snapshot(&self) -> RoomMemberSpec {
        self.spec
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn update_spec(&self, next: RoomMemberSpec) -> bool {
        let mut guard = self
            .spec
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needs_respawn = guard.handle != next.handle
            || guard.executor != next.executor
            || guard.provider != next.provider
            || guard.model_id != next.model_id
            || guard.effort != next.effort
            || guard.role_prompt != next.role_prompt
            || guard.read_only != next.read_only
            || guard.is_lead != next.is_lead
            || guard.context_window != next.context_window;
        *guard = next;
        if needs_respawn {
            self.runtime_generation.fetch_add(1, Ordering::SeqCst);
        }
        needs_respawn
    }

    pub(super) fn signal_cancel(&self) -> bool {
        let mut guard = self
            .steer_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending_steers.clear();
        if guard.turn_in_flight {
            guard.pending_cancel = true;
        }
        if let Some(ctrl) = guard.active_control.as_ref() {
            let _ = ctrl.cancel_tx.send(true);
            if let Some(native) = &ctrl.native_controller {
                let _ = native.send(ControllerCommand::CancelTurn);
            }
            true
        } else {
            guard.turn_in_flight
        }
    }

    pub(super) async fn send_steering(
        &self,
        prompt: &str,
        request_id: Option<String>,
        private: bool,
        redactor: &SecretRedactor,
    ) -> Result<SteerDelivery> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Ok(SteerDelivery::MemberIdle);
        }
        let redacted = redactor.redact_str(trimmed);
        enum Route {
            Native(Box<InteractiveSessionController>),
            Acp(mpsc::UnboundedSender<String>, watch::Sender<bool>),
            Queued,
            Idle,
        }
        let route = {
            let mut guard = self
                .steer_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Never live-inject a private steer into an active public turn or a public steer
            // into an active private DM turn: queue cross-channel steers so public/private
            // channels stay strictly isolated.
            if guard.current_private == private
                && let Some(ctrl) = guard.active_control.as_ref()
            {
                if let Some(native) = ctrl.native_controller.clone() {
                    Route::Native(Box::new(native))
                } else if let Some(tx) = ctrl.acp_steer_tx.clone() {
                    Route::Acp(tx, ctrl.cancel_tx.clone())
                } else {
                    guard.pending_steers.push(PendingSteer {
                        prompt: redacted.clone(),
                        request_id,
                        private,
                    });
                    Route::Queued
                }
            } else if guard.turn_in_flight {
                guard.pending_steers.push(PendingSteer {
                    prompt: redacted.clone(),
                    request_id,
                    private,
                });
                Route::Queued
            } else {
                Route::Idle
            }
        };
        match route {
            Route::Native(native) => {
                native
                    .session()
                    .push_steering(SteeringMessage::new(redacted, "user"))
                    .await?;
                Ok(SteerDelivery::DeliveredLive)
            }
            Route::Acp(steer_tx, cancel_tx) => {
                let _ = steer_tx.send(redacted);
                let _ = cancel_tx.send(true);
                Ok(SteerDelivery::DeliveredLive)
            }
            Route::Queued => Ok(SteerDelivery::QueuedForActiveTurn),
            Route::Idle => Ok(SteerDelivery::MemberIdle),
        }
    }
}

pub(super) enum MemberRuntime {
    Native(Box<NativeMemberRuntime>),
    Acp(Box<AcpMemberRuntime>),
}

impl MemberRuntime {
    pub(super) async fn shutdown(self) {
        match self {
            Self::Native(native) => native.shutdown().await,
            Self::Acp(acp) => acp.shutdown().await,
        }
    }
}

pub(super) struct RawTurnResult {
    pub(super) final_text: String,
    pub(super) tokens_in: u64,
    pub(super) tokens_out: u64,
    pub(super) cached_tokens: u64,
    pub(super) steps: u32,
    pub(super) cancelled: bool,
}

pub(super) fn outcome_to_raw(outcome: AgentRunOutcome) -> RawTurnResult {
    RawTurnResult {
        final_text: outcome.final_output,
        tokens_in: outcome.usage.input_tokens,
        tokens_out: outcome.usage.output_tokens,
        cached_tokens: outcome.usage.cached_tokens,
        steps: u32::try_from(outcome.steps).unwrap_or(u32::MAX),
        cancelled: matches!(outcome.termination, RunTermination::Cancelled),
    }
}

pub(super) struct MemberTurnOutcome {
    pub(super) final_text: String,
    pub(super) tokens_in: u64,
    pub(super) tokens_out: u64,
    pub(super) steps: u32,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
    pub(super) task_worktree: Option<RoomTaskWorktree>,
}

pub(super) fn safe_member_dir_name(member_id: &str) -> String {
    let trimmed = member_id.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return trimmed.to_owned();
    }
    let mut sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    sanitized = sanitized.trim_matches('_').to_owned();
    if sanitized.is_empty() {
        sanitized = "member".to_owned();
    }
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in trimmed.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{sanitized}-{:08x}", hash & 0xffff_ffff)
}

fn mentions_antigravity(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy:")
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
        || lower.ends_with(":agy")
}

/// Hard compliance redline: Antigravity is permitted ONLY via official local ACP (`acp:antigravity`).
pub(super) fn validate_member_executor(spec: &RoomMemberSpec) -> Result<()> {
    let exec = spec.executor.trim();
    if let Some(provider) = spec.provider.as_deref()
        && mentions_antigravity(provider)
    {
        bail!(
            "Antigravity is only permitted via official local ACP ('acp:antigravity'); reverse-proxy providers are forbidden"
        );
    }
    if exec.eq_ignore_ascii_case("native") {
        return Ok(());
    }
    if let Some(adapter) = exec.strip_prefix("acp:") {
        let adapter = adapter.trim();
        if adapter.is_empty() {
            bail!("invalid empty ACP adapter in executor '{exec}'");
        }
        if mentions_antigravity(adapter) && !adapter.eq_ignore_ascii_case("antigravity") {
            bail!(
                "disallowed executor '{exec}': Antigravity is only permitted via 'acp:antigravity'"
            );
        }
        return Ok(());
    }
    if mentions_antigravity(exec) {
        bail!(
            "disallowed executor '{exec}': Antigravity is only permitted via 'acp:antigravity'"
        );
    }
    bail!("unsupported room member executor '{exec}' (expected 'native' or 'acp:<adapter>')")
}

pub(super) async fn shutdown_slot_runtime(slot: &Arc<MemberSlot>) {
    slot.signal_cancel();
    let _exec_guard = slot.exec_lock.lock().await;
    let old = slot.runtime.lock().await.take();
    if let Some(rt) = old {
        rt.shutdown().await;
    }
}

pub(super) async fn reset_slot_state(shared: &Arc<RoomShared>, slot: &Arc<MemberSlot>) -> Result<()> {
    let spec_id = slot.spec_snapshot().id;
    shared.drop_pending_approvals_for_member(&spec_id);
    slot.signal_cancel();
    let _exec_guard = slot.exec_lock.lock().await;
    let old = slot.runtime.lock().await.take();
    if let Some(rt) = old {
        rt.shutdown().await;
    }
    let spec = slot.spec_snapshot();
    let member_dir = shared
        .session_dir
        .join("members")
        .join(safe_member_dir_name(&spec.id));
    if member_dir.exists() {
        let _ = fs::remove_dir_all(&member_dir);
    }
    let latest_seq = shared.feed.lock().await.latest_seq();
    slot.last_seen_seq.store(latest_seq, Ordering::SeqCst);
    shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
        member_id: spec.id,
        handle: spec.handle,
        state: RoomMemberState::Idle,
        active_tool: None,
        turn_id: None,
    })
}

/// Runs one member turn end-to-end (Native or persistent ACP), emitting live status, stream,
/// approval, feed, and completion frames over stdout.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_member_turn(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    prompt: String,
    request_id: String,
    isolation: RoomTaskIsolation,
    task_label: Option<String>,
    prior_seq: u64,
    advance_seq_to: u64,
    private: bool,
    force_read_only: bool,
    external_cancel: Option<CancellationToken>,
) -> MemberTurnOutcome {
    let cancelled_outcome = || MemberTurnOutcome {
        final_text: String::new(),
        tokens_in: 0,
        tokens_out: 0,
        steps: 0,
        cancelled: true,
        error: None,
        task_worktree: None,
    };

    let start_rewind_epoch = shared.rewind_epoch.load(Ordering::SeqCst);
    // Acquire `slot.exec_lock` interruptibly so a concurrent `RoomRewind`, `RoomClose`, or
    // cancelled Lead `dispatch_member` can NEVER AB-BA deadlock waiting for another slot's lock.
    let _exec_guard = loop {
        if shared.room_cancel.is_cancelled()
            || shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch
            || external_cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            return cancelled_outcome();
        }
        let notified = shared.rewind_notify.notified();
        tokio::select! {
            guard = slot.exec_lock.lock() => break guard,
            _ = shared.room_cancel.cancelled() => return cancelled_outcome(),
            _ = async {
                if let Some(ref c) = external_cancel {
                    c.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return cancelled_outcome(),
            _ = notified => {
                if shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch {
                    return cancelled_outcome();
                }
            }
        }
    };
    if shared.room_cancel.is_cancelled()
        || shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch
        || external_cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
    {
        return cancelled_outcome();
    }

    let mut in_flight_guard = TurnInFlightGuard::new(Arc::clone(slot), private);
    let mut cur_prompt = prompt;
    let mut cur_request_id = request_id;
    let mut cur_isolation = isolation;
    let mut cur_task_label = task_label;
    let mut cur_prior_seq = prior_seq;
    let mut cur_advance_seq_to = advance_seq_to;
    let mut cur_private = private;

    loop {
        in_flight_guard.set_private(cur_private);
        let spec = slot.spec_snapshot();
        let member_id = spec.id.clone();
        let handle = spec.handle.clone();
        let turn_id = shared.next_turn_id(&handle);

        if let Err(err) = validate_member_executor(&spec) {
            let msg = shared.redactor.redact_str(&err.to_string());
            in_flight_guard.clear_and_disarm(true);
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnFinished {
                member_id: member_id.clone(),
                handle: handle.clone(),
                turn_id,
                final_text: String::new(),
                tokens_in: 0,
                tokens_out: 0,
                cached_tokens: 0,
                error: Some(msg.clone()),
                task_worktree: None,
                private: cur_private,
            });
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id,
                handle,
                state: RoomMemberState::Error,
                active_tool: None,
                turn_id: None,
            });
            return MemberTurnOutcome {
                final_text: String::new(),
                tokens_in: 0,
                tokens_out: 0,
                steps: 0,
                cancelled: false,
                error: Some(msg),
                task_worktree: None,
            };
        }

        let (effective_workdir, task_worktree) = match cur_isolation {
            RoomTaskIsolation::Shared => (shared.workdir.clone(), None),
            RoomTaskIsolation::Worktree => {
                match provision_task_worktree(
                    &shared.workdir,
                    cur_task_label.as_deref(),
                    &member_id,
                    &handle,
                )
                .await
                {
                    Ok(Some((eff_dir, wt))) => (eff_dir, Some(wt)),
                    Ok(None) => {
                        let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                            message: format!(
                                "Workspace is not a git repo with commits; running @{handle} on shared workspace."
                            ),
                        });
                        (shared.workdir.clone(), None)
                    }
                    Err(err) => {
                        let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                            message: format!(
                                "Worktree provisioning failed for @{handle} ({}); falling back to shared workspace.",
                                shared.redactor.redact_str(&err.to_string())
                            ),
                        });
                        (shared.workdir.clone(), None)
                    }
                }
            }
        };

        if slot.is_pending_cancel()
            || shared.room_cancel.is_cancelled()
            || shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch
            || external_cancel.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            if let Some(ref wt) = task_worktree {
                cleanup_task_worktree_if_clean(&shared.workdir, wt).await;
            }
            in_flight_guard.clear_and_disarm(true);
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id,
                handle,
                state: RoomMemberState::Idle,
                active_tool: None,
                turn_id: None,
            });
            return cancelled_outcome();
        }

        let last_seen = slot.last_seen_seq.load(Ordering::SeqCst);
        let bb_summary = shared.blackboard_summary_for_delta().await;
        let delta = {
            let feed = shared.feed.lock().await;
            feed.build_room_delta_up_to(
                last_seen,
                cur_prior_seq,
                Some(&member_id),
                DEFAULT_DELTA_MAX_ENTRIES,
                DEFAULT_DELTA_MAX_CHARS,
                bb_summary.as_deref(),
            )
        };

        let raw_prompt = cur_prompt.clone();
        let turn_room_seq = if cur_private {
            cur_prior_seq
        } else {
            cur_advance_seq_to
        };
        let room_ctx = shared.room_context_header(&spec, cur_private).await;
        let prompt_prefix = match (room_ctx, delta) {
            (Some(ctx), Some(delta_block)) => Some(format!("{ctx}\n\n{delta_block}")),
            (Some(ctx), None) => Some(ctx),
            (None, Some(delta_block)) => Some(delta_block),
            (None, None) => None,
        };
        let composed_prompt = match &prompt_prefix {
            Some(prefix) => format!("{prefix}\n\n{cur_prompt}"),
            None => cur_prompt,
        };

        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnStarted {
            member_id: member_id.clone(),
            handle: handle.clone(),
            turn_id: turn_id.clone(),
            request_id: cur_request_id.clone(),
            task_worktree: task_worktree.clone(),
            private: cur_private,
        });
        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id: member_id.clone(),
            handle: handle.clone(),
            state: RoomMemberState::Thinking,
            active_tool: None,
            turn_id: Some(turn_id.clone()),
        });

        let mut panic_guard = TurnPanicFinalizer::new(
            Arc::clone(shared),
            member_id.clone(),
            handle.clone(),
            turn_id.clone(),
            cur_private,
        );
        let turn_cancel = shared.room_cancel.child_token();
        let cancel_bridge = if let Some(ref ext) = external_cancel {
            let ext_clone = ext.clone();
            let tc = turn_cancel.clone();
            let slot_clone = Arc::clone(slot);
            let shared_clone = Arc::clone(shared);
            let mid_clone = member_id.clone();
            Some(tokio::spawn(async move {
                ext_clone.cancelled().await;
                shared_clone.drop_pending_approvals_for_member(&mid_clone);
                let _ = slot_clone.signal_cancel();
                tc.cancel();
            }))
        } else {
            None
        };

        let exec_result = if spec.executor.trim().eq_ignore_ascii_case("native") {
            execute_native_member_turn(
                shared,
                slot,
                &spec,
                &effective_workdir,
                &turn_id,
                prompt_prefix,
                raw_prompt,
                turn_room_seq,
                &cur_request_id,
                force_read_only,
                turn_cancel.clone(),
            )
            .await
        } else {
            execute_acp_member_turn(
                shared,
                slot,
                &spec,
                &effective_workdir,
                &turn_id,
                composed_prompt,
                raw_prompt,
                turn_room_seq,
                &cur_request_id,
                force_read_only,
                turn_cancel.clone(),
            )
            .await
        };
        if let Some(bridge) = cancel_bridge {
            bridge.abort();
        }

        let rewound_mid_turn = shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch;
        let (final_text, tokens_in, tokens_out, cached_tokens, steps, cancelled, error) =
            match exec_result {
                Ok(res) => (
                    shared.redactor.redact_str(&res.final_text),
                    res.tokens_in,
                    res.tokens_out,
                    res.cached_tokens,
                    res.steps,
                    res.cancelled || rewound_mid_turn,
                    None,
                ),
                Err(err) => (
                    String::new(),
                    0,
                    0,
                    0,
                    0,
                    rewound_mid_turn,
                    if rewound_mid_turn {
                        None
                    } else {
                        Some(shared.redactor.redact_str(&err.to_string()))
                    },
                ),
            };

        // Advance `last_seen_seq` ONLY after the turn actually succeeded so failed or cancelled
        // attempts never permanently skip unseen `<room_delta>` messages on retry.
        if !cancelled && !rewound_mid_turn && error.is_none() {
            slot.last_seen_seq
                .fetch_max(cur_advance_seq_to, Ordering::SeqCst);
        }

        let mut reported_worktree = task_worktree;
        if (cancelled || rewound_mid_turn || error.is_some())
            && let Some(ref wt) = reported_worktree
        {
            cleanup_task_worktree_if_clean(&shared.workdir, wt).await;
            if !std::path::Path::new(&wt.path).exists() {
                reported_worktree = None;
            }
        }

        if !cur_private
            && !cancelled
            && !rewound_mid_turn
            && error.is_none()
            && !final_text.trim().is_empty()
        {
            let kind = if spec.is_lead {
                RoomFeedKind::LeaderUpdate
            } else {
                RoomFeedKind::MemberReply
            };
            let appended = {
                let mut feed = shared.feed.lock().await;
                feed.append(
                    kind,
                    Some(member_id.clone()),
                    Some(handle.clone()),
                    Vec::new(),
                    final_text.clone(),
                    reported_worktree.clone(),
                )
            };
            if let Ok(entry) = appended {
                let _ = shared
                    .output
                    .emit(&LocalSessionOutput::RoomFeedAppended { entry });
            }
        }

        panic_guard.disarm();
        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnFinished {
            member_id: member_id.clone(),
            handle: handle.clone(),
            turn_id,
            final_text: final_text.clone(),
            tokens_in,
            tokens_out,
            cached_tokens,
            error: error.clone(),
            task_worktree: reported_worktree.clone(),
            private: cur_private,
        });

        // If a steer arrived in the tiny window between `ActiveControlGuard::drop` and turn
        // completion, or queued on the opposite channel (private vs public), atomically consume
        // the next same-channel batch and run an immediate follow-up turn before going Idle.
        if !cancelled
            && !rewound_mid_turn
            && !shared.room_cancel.is_cancelled()
            && let Some(late_steers) = slot.finish_turn_or_take_pending()
        {
            let merged_prompt: String = late_steers
                .iter()
                .map(|s| s.prompt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let next_req = late_steers
                .iter()
                .find_map(|s| s.request_id.clone())
                .unwrap_or_else(|| format!("{cur_request_id}-steer"));
            let next_private = late_steers.first().is_some_and(|s| s.private);
            let latest_seq = shared.feed.lock().await.latest_seq();
            cur_prompt = if next_private {
                format!(
                    "[Private direct message from user — only you see this message; reply privately without assuming other room members can see it]\n\n{merged_prompt}"
                )
            } else {
                merged_prompt
            };
            cur_request_id = next_req;
            cur_isolation = RoomTaskIsolation::Shared;
            cur_task_label = None;
            cur_prior_seq = latest_seq;
            cur_advance_seq_to = latest_seq;
            cur_private = next_private;
            continue;
        }

        if cancelled || rewound_mid_turn {
            in_flight_guard.clear_and_disarm(true);
        } else {
            in_flight_guard.disarm();
        }

        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id,
            handle,
            state: if error.is_some() {
                RoomMemberState::Error
            } else {
                RoomMemberState::Idle
            },
            active_tool: None,
            turn_id: None,
        });

        return MemberTurnOutcome {
            final_text,
            tokens_in,
            tokens_out,
            steps,
            cancelled,
            error,
            task_worktree: reported_worktree,
        };
    }
}
