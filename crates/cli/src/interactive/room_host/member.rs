//! Per-member slot state, compliance validation, lifecycle teardown/reset, and turn orchestration.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use anyhow::{Result, bail};
use qioqio_core::{AgentRunOutcome, RunTermination, SteeringMessage};
use qioqio_daemon::local_session::{
    LocalSessionOutput, RoomFeedKind, RoomMemberSpec, RoomMemberState, RoomTaskIsolation,
    RoomTaskWorktree,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::interactive::controller::{ControllerCommand, InteractiveSessionController};
use crate::policy::SecretRedactor;

use super::RoomShared;
use super::feed::{DEFAULT_DELTA_MAX_CHARS, DEFAULT_DELTA_MAX_ENTRIES};
use super::member_acp::{AcpMemberRuntime, execute_acp_member_turn};
use super::member_native::{NativeMemberRuntime, execute_native_member_turn};
use super::worktree::provision_task_worktree;

pub(super) struct ActiveTurnControl {
    pub(super) cancel_tx: watch::Sender<bool>,
    pub(super) native_controller: Option<InteractiveSessionController>,
    pub(super) acp_steer_tx: Option<mpsc::UnboundedSender<String>>,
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
        if let Ok(mut guard) = self.slot.active_control.lock() {
            *guard = None;
        }
    }
}

pub(super) struct MemberSlot {
    spec: StdRwLock<RoomMemberSpec>,
    pub(super) last_seen_seq: AtomicU64,
    pub(super) runtime_generation: AtomicU64,
    pub(super) exec_lock: AsyncMutex<()>,
    pub(super) runtime: AsyncMutex<Option<MemberRuntime>>,
    pub(super) active_control: StdMutex<Option<ActiveTurnControl>>,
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
            active_control: StdMutex::new(None),
        }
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
        let needs_respawn = guard.executor != next.executor
            || guard.provider != next.provider
            || guard.model_id != next.model_id
            || guard.effort != next.effort
            || guard.role_prompt != next.role_prompt
            || guard.read_only != next.read_only
            || guard.is_lead != next.is_lead;
        *guard = next;
        if needs_respawn {
            self.runtime_generation.fetch_add(1, Ordering::SeqCst);
        }
        needs_respawn
    }

    pub(super) fn signal_cancel(&self) -> bool {
        let guard = self
            .active_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ctrl) = guard.as_ref() {
            let _ = ctrl.cancel_tx.send(true);
            if let Some(native) = &ctrl.native_controller {
                let _ = native.send(ControllerCommand::CancelTurn);
            }
            true
        } else {
            false
        }
    }

    pub(super) async fn send_steering(
        &self,
        prompt: &str,
        redactor: &SecretRedactor,
    ) -> Result<bool> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let redacted = redactor.redact_str(trimmed);
        let (native_opt, acp_opt) = {
            let guard = self
                .active_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(ctrl) => (
                    ctrl.native_controller.clone(),
                    ctrl.acp_steer_tx
                        .as_ref()
                        .map(|tx| (tx.clone(), ctrl.cancel_tx.clone())),
                ),
                None => (None, None),
            }
        };
        if let Some(native) = native_opt {
            native
                .session()
                .push_steering(SteeringMessage::new(redacted, "user"))
                .await?;
            return Ok(true);
        }
        if let Some((steer_tx, cancel_tx)) = acp_opt {
            let _ = steer_tx.send(redacted);
            let _ = cancel_tx.send(true);
            return Ok(true);
        }
        Ok(false)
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
    pub(super) steps: u32,
    pub(super) cancelled: bool,
}

pub(super) fn outcome_to_raw(outcome: AgentRunOutcome) -> RawTurnResult {
    RawTurnResult {
        final_text: outcome.final_output,
        tokens_in: outcome.usage.input_tokens,
        tokens_out: outcome.usage.output_tokens,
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
    slot.last_seen_seq.store(0, Ordering::SeqCst);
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
) -> MemberTurnOutcome {
    let start_rewind_epoch = shared.rewind_epoch.load(Ordering::SeqCst);
    let _exec_guard = slot.exec_lock.lock().await;
    if shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch {
        return MemberTurnOutcome {
            final_text: String::new(),
            tokens_in: 0,
            tokens_out: 0,
            steps: 0,
            cancelled: true,
            error: None,
            task_worktree: None,
        };
    }
    let spec = slot.spec_snapshot();
    let member_id = spec.id.clone();
    let handle = spec.handle.clone();
    let turn_id = shared.next_turn_id(&handle);

    if let Err(err) = validate_member_executor(&spec) {
        let msg = shared.redactor.redact_str(&err.to_string());
        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnFinished {
            member_id: member_id.clone(),
            handle: handle.clone(),
            turn_id,
            final_text: String::new(),
            tokens_in: 0,
            tokens_out: 0,
            error: Some(msg.clone()),
            task_worktree: None,
            private,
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

    let (effective_workdir, task_worktree) = match isolation {
        RoomTaskIsolation::Shared => (shared.workdir.clone(), None),
        RoomTaskIsolation::Worktree => {
            match provision_task_worktree(
                &shared.workdir,
                task_label.as_deref(),
                &member_id,
                &handle,
            )
            .await
            {
                Ok(Some(wt)) => (PathBuf::from(&wt.path), Some(wt)),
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

    let last_seen = slot.last_seen_seq.load(Ordering::SeqCst);
    let bb_summary = shared.blackboard_summary_for_delta().await;
    let delta = {
        let feed = shared.feed.lock().await;
        feed.build_room_delta_up_to(
            last_seen,
            prior_seq,
            Some(&member_id),
            DEFAULT_DELTA_MAX_ENTRIES,
            DEFAULT_DELTA_MAX_CHARS,
            bb_summary.as_deref(),
        )
    };
    slot.last_seen_seq.fetch_max(advance_seq_to, Ordering::SeqCst);

    let raw_prompt = prompt.clone();
    let turn_room_seq = if private { prior_seq } else { advance_seq_to };
    let room_ctx = shared.room_context_header(&spec, private).await;
    let composed_prompt = match (room_ctx, delta) {
        (Some(ctx), Some(delta_block)) => format!("{ctx}\n\n{delta_block}\n\n{prompt}"),
        (Some(ctx), None) => format!("{ctx}\n\n{prompt}"),
        (None, Some(delta_block)) => format!("{delta_block}\n\n{prompt}"),
        (None, None) => prompt,
    };

    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnStarted {
        member_id: member_id.clone(),
        handle: handle.clone(),
        turn_id: turn_id.clone(),
        request_id: request_id.clone(),
        task_worktree: task_worktree.clone(),
        private,
    });
    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
        member_id: member_id.clone(),
        handle: handle.clone(),
        state: RoomMemberState::Thinking,
        active_tool: None,
        turn_id: Some(turn_id.clone()),
    });

    let exec_result = if spec.executor.trim().eq_ignore_ascii_case("native") {
        execute_native_member_turn(
            shared,
            slot,
            &spec,
            &effective_workdir,
            &turn_id,
            composed_prompt,
            turn_room_seq,
            &request_id,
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
            &request_id,
        )
        .await
    };

    let rewound_mid_turn = shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch;
    let (final_text, tokens_in, tokens_out, steps, cancelled, error) = match exec_result {
        Ok(res) => (
            shared.redactor.redact_str(&res.final_text),
            res.tokens_in,
            res.tokens_out,
            res.steps,
            res.cancelled || rewound_mid_turn,
            None,
        ),
        Err(err) => (
            String::new(),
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

    if !private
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
                task_worktree.clone(),
            )
        };
        if let Ok(entry) = appended {
            let _ = shared
                .output
                .emit(&LocalSessionOutput::RoomFeedAppended { entry });
        }
    }

    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberTurnFinished {
        member_id: member_id.clone(),
        handle: handle.clone(),
        turn_id,
        final_text: final_text.clone(),
        tokens_in,
        tokens_out,
        error: error.clone(),
        task_worktree: task_worktree.clone(),
        private,
    });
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

    MemberTurnOutcome {
        final_text,
        tokens_in,
        tokens_out,
        steps,
        cancelled,
        error,
        task_worktree,
    }
}
