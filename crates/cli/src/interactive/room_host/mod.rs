//! Thin persistent `desktop-stdio` Multi-Agent Room Host.
//!
//! Coordinates concurrent Native and persistent external ACP members over the same
//! NDJSON stdio pipe without modifying single-agent `LocalHost` paths.

mod dispatch;
mod feed;
mod member;
mod member_acp;
mod member_memory;
mod member_native;
mod rewind;
mod stream;
mod worktree;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock as StdRwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use qioqio_core::{
    BlackboardLayer, BlackboardQuery, BlackboardStore, EventEnvelope, EventPayload, SessionId,
    USER_INPUT_CLIENT_MSG_ID_KEY, USER_INPUT_REQUEST_ID_KEY,
};
use qioqio_daemon::local_session::{
    LocalApproval, LocalSessionInput, LocalSessionOutput, LocalWorkMode, RoomFeedKind,
    RoomMemberSpec, RoomMemberState,
};
use qioqio_plugins::m10_safety_guard::{ApprovalResponse, AskUserResponse};
use qioqio_plugins::m11_multi_agent_orchestrator::RoomMemberDispatcher;
use qioqio_profiles::{BlackboardBackend, ProfileConfig};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::interactive::controller::{ControllerConfig, ControllerSpawnOptions};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::hosted_session::next_message;
use crate::policy::{SecretRedactor, collect_workspace_env_secrets};
use crate::ui_core::ApprovalTier;
use crate::ui_core::semantic_blocks::{classify_hitl_approval, summarize_tool_target};
use crate::wiring::open_blackboard_store;

use dispatch::{
    RoomDispatcherImpl, handle_room_cancel, handle_room_remove, handle_room_reset,
    handle_room_send, handle_room_steer, handle_room_upsert,
};
use feed::RoomFeedStore;
use member::{MemberSlot, shutdown_slot_runtime};

const ROOM_SHUTDOWN_DRAIN_SECS: u64 = 5;
const PRIOR_SINGLE_AGENT_MAX_ENTRIES: usize = 12;
const PRIOR_SINGLE_AGENT_MAX_ENTRY_CHARS: usize = 600;

/// Mutex-guarded NDJSON stdout emitter ensuring concurrent member streams never interleave.
#[derive(Clone)]
struct RoomOutputSink {
    lock: Arc<StdMutex<()>>,
}

impl RoomOutputSink {
    fn new() -> Self {
        Self {
            lock: Arc::new(StdMutex::new(())),
        }
    }

    fn emit(&self, event: &LocalSessionOutput) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, event)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
        Ok(())
    }
}

enum PendingReply {
    Approval(oneshot::Sender<ApprovalResponse>),
    Question {
        reply: oneshot::Sender<AskUserResponse>,
        options: Vec<String>,
        is_approval: bool,
    },
}

struct PendingApprovalEntry {
    member_id: String,
    reply: PendingReply,
}

struct RoomShared {
    workdir: PathBuf,
    session_dir: PathBuf,
    bb_path: PathBuf,
    blackboard: Arc<dyn BlackboardStore>,
    base_config: ControllerConfig,
    base_options: ControllerSpawnOptions,
    profiles: BTreeMap<String, ProfileConfig>,
    work_mode: StdRwLock<LocalWorkMode>,
    previous_scenario: Option<String>,
    redactor: SecretRedactor,
    output: RoomOutputSink,
    feed: AsyncMutex<RoomFeedStore>,
    members: AsyncMutex<HashMap<String, Arc<MemberSlot>>>,
    member_order: AsyncMutex<Vec<String>>,
    members_index: StdRwLock<Vec<RoomMemberSpec>>,
    default_target_member_id: AsyncMutex<Option<String>>,
    pending_approvals: Arc<StdMutex<HashMap<String, PendingApprovalEntry>>>,
    host_nonce: String,
    turn_seq: AtomicU64,
    rewind_epoch: AtomicU64,
    rewind_notify: Arc<Notify>,
    room_cancel: CancellationToken,
    room_dispatcher: OnceLock<Arc<dyn RoomMemberDispatcher>>,
}

impl RoomShared {
    pub(super) fn current_work_mode(&self) -> LocalWorkMode {
        *self
            .work_mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn set_work_mode(&self, mode: LocalWorkMode) {
        let mut guard = self
            .work_mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = mode;
    }

    /// Fail-closed drops every pending HITL approval/question owned by `member_id` so blocked
    /// `ChannelHitlApprover` tool calls immediately unblock with a denial rather than deadlocking
    /// `slot.exec_lock` during cancel, reset, remove, or rewind.
    pub(super) fn drop_pending_approvals_for_member(&self, member_id: &str) {
        let mut pending = self
            .pending_approvals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| entry.member_id != member_id);
    }

    pub(super) fn next_turn_id(&self, handle: &str) -> String {
        let seq = self.turn_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let clean: String = handle
            .trim()
            .trim_start_matches('@')
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug = clean.trim_matches('-');
        let slug = if slug.is_empty() { "member" } else { slug };
        format!("turn-{slug}-{}-{seq}", self.host_nonce)
    }

    pub(super) async fn roster_snapshot(&self) -> Vec<RoomMemberSpec> {
        let map = self.members.lock().await;
        let order = self.member_order.lock().await;
        order
            .iter()
            .filter_map(|id| map.get(id).map(|slot| slot.spec_snapshot()))
            .collect()
    }

    pub(super) async fn sync_members_index(&self) {
        let snapshot = self.roster_snapshot().await;
        let mut idx = self
            .members_index
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *idx = snapshot;
    }

    /// Builds a compact per-turn `<room_context>` header describing the member's identity,
    /// full room roster, and coordination primitives. Placed in the user turn prefix (never
    /// in the static system prefix) so `PrefixStabilityGuard` remains immutable even as
    /// members join, leave, or change roles dynamically.
    pub(super) async fn room_context_header(
        &self,
        spec: &RoomMemberSpec,
        private: bool,
    ) -> Option<String> {
        let roster = self.roster_snapshot().await;
        if roster.len() < 2 {
            return None;
        }
        let self_handle = spec.handle.trim().trim_start_matches('@');
        let self_role = match (spec.is_lead, spec.read_only) {
            (true, true) => "Lead, read-only",
            (true, false) => "Lead",
            (false, true) => "Member, read-only",
            (false, false) => "Member",
        };

        let mut lines = Vec::with_capacity(roster.len() + 6);
        lines.push("<room_context>".to_owned());
        lines.push(format!(
            "This session is a Multi-Agent Collaborative Room ({} members). You are @{} ({}, {}).",
            roster.len(),
            self_handle,
            spec.display_name,
            self_role,
        ));
        lines.push("Members:".to_owned());
        for m in &roster {
            let h = m.handle.trim().trim_start_matches('@');
            let mut tags = vec![
                format!("executor={}", m.executor),
                if m.is_lead { "lead" } else { "member" }.to_owned(),
            ];
            if m.read_only {
                tags.push("read-only".to_owned());
            }
            if m.id == spec.id {
                tags.push("you".to_owned());
            }
            let role_hint = m
                .role_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let clip: String = s.chars().take(120).collect();
                    format!(" — {clip}")
                })
                .unwrap_or_default();
            lines.push(format!(
                "- @{h} ({}, {}){role_hint}",
                m.display_name,
                tags.join(", ")
            ));
        }
        if spec.is_lead && spec.executor.trim().eq_ignore_ascii_case("native") {
            lines.push(
                "Coordination: As the Room Lead, you can delegate tasks to named members via `spawn_subagent(roster_role=\"<handle>\", task=\"...\", isolation=\"shared\"|\"worktree\")`, manage any member's memory/session via `manage_room_member_memory(member=\"<handle>\", action=\"inspect\"|\"compact\"|\"rewrite\"|\"clear\"|\"new_session\", ...)`, and share structured state on the room blackboard (`bb_*`). Writing `@<handle>` in plain prose does NOT wake up another member."
                    .to_owned(),
            );
        } else if spec.is_lead {
            lines.push(
                "Coordination: As the Room Lead, coordinate the team via clear plans, shared state on the room blackboard (`bb_*`), and public updates in the room feed."
                    .to_owned(),
            );
        } else {
            lines.push(
                "Coordination: Public messages from the user and other members appear in `<room_delta>` and shared state is stored on the room blackboard (`bb_*`)."
                    .to_owned(),
            );
        }
        if private {
            lines.push(
                "Channel: Private 1:1 message to you. Your reply is visible only to the user and is not posted to the public room feed."
                    .to_owned(),
            );
        }
        lines.push("</room_context>".to_owned());
        Some(lines.join("\n"))
    }

    pub(super) async fn blackboard_summary_for_delta(&self) -> Option<String> {
        let entries = self
            .blackboard
            .list(BlackboardQuery {
                top_k: 12,
                ..Default::default()
            })
            .await
            .ok()?;
        let active: Vec<_> = entries
            .into_iter()
            .filter(|e| matches!(e.layer, BlackboardLayer::Core | BlackboardLayer::Working))
            .take(8)
            .collect();
        if active.is_empty() {
            return None;
        }
        let mut lines = Vec::with_capacity(active.len());
        let mut chars = 0usize;
        for entry in active {
            let raw_val = entry
                .value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| entry.value.to_string());
            let preview: String = self
                .redactor
                .redact_str(&raw_val)
                .chars()
                .take(120)
                .collect();
            let line = format!("- {}: {}", self.redactor.redact_str(&entry.key), preview);
            let len = line.chars().count();
            if !lines.is_empty() && chars + len + 1 > 1024 {
                break;
            }
            chars += len + 1;
            lines.push(line);
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub(super) fn handle_member_hitl(
        &self,
        request: HitlUiRequest,
        member_id: &str,
        member_handle: &str,
        turn_id: &str,
        effective_work_mode: LocalWorkMode,
    ) -> Result<()> {
        let auto = effective_work_mode == LocalWorkMode::Auto;
        let full_access = effective_work_mode == LocalWorkMode::FullAccess;
        let id = format!("room-hitl-{}", SessionId::new());
        let (approval, reply, state, active_tool) = match request {
            HitlUiRequest::Approve { request, reply } => {
                let high_risk = classify_hitl_approval(&request) == ApprovalTier::HighRisk;
                if full_access {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("full-access-mode".to_owned()),
                    });
                    return Ok(());
                }
                if auto && !high_risk && request.tool_name != "switch_scenario" {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("auto-mode-standard".to_owned()),
                    });
                    return Ok(());
                }
                let target = summarize_tool_target(&request.tool_name, &request.arguments);
                let tool_name = request.tool_name;
                (
                    LocalApproval {
                        id,
                        high_risk,
                        tool: Some(tool_name.clone()),
                        question: self.redactor.redact_str(&request.reason),
                        target: Some(self.redactor.redact_str(&target)),
                        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
                        multi_select: false,
                        default_choice: Some(usize::from(high_risk)),
                        allow_once_choice: Some(0),
                        member_id: Some(member_id.to_owned()),
                        member_handle: Some(member_handle.to_owned()),
                    },
                    PendingReply::Approval(reply),
                    RoomMemberState::PendingApproval,
                    Some(tool_name),
                )
            }
            HitlUiRequest::AskUser { request, reply } => {
                let sandbox = request.question.starts_with("Sandbox ")
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "1) Allow once");
                let read_scope = qioqio_plugins::m10_safety_guard::parse_read_scope_approval_question(
                    &request.question,
                )
                .filter(|_| {
                    request
                        .options
                        .first()
                        .is_some_and(|option| option == "1) Allow once")
                });
                let high_risk_confirmation = request.high_risk
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "y) Confirm Allow");
                let is_approval = sandbox || read_scope.is_some() || high_risk_confirmation;
                if (full_access && is_approval)
                    || (auto && !request.high_risk && (sandbox || read_scope.is_some()))
                {
                    let _ = reply.send(AskUserResponse {
                        answered: true,
                        answer: request.options[0].clone(),
                    });
                    return Ok(());
                }
                let default_choice = request.default_option.as_ref().and_then(|default| {
                    request.options.iter().position(|option| option == default)
                });
                let (tool, target, active_tool) = if let Some((read_tool, read_target)) = read_scope {
                    (
                        Some(read_tool.clone()),
                        Some(self.redactor.redact_str(&read_target)),
                        Some(read_tool),
                    )
                } else {
                    let t = is_approval.then(|| "sandbox".to_owned());
                    (t.clone(), None, t)
                };
                (
                    LocalApproval {
                        id,
                        high_risk: request.high_risk,
                        tool,
                        question: self.redactor.redact_str(&request.question),
                        target,
                        options: request
                            .options
                            .iter()
                            .map(|s| self.redactor.redact_str(s))
                            .collect(),
                        multi_select: !is_approval && request.multi_select,
                        default_choice,
                        allow_once_choice: is_approval.then_some(0),
                        member_id: Some(member_id.to_owned()),
                        member_handle: Some(member_handle.to_owned()),
                    },
                    PendingReply::Question {
                        reply,
                        options: request.options,
                        is_approval,
                    },
                    if is_approval {
                        RoomMemberState::PendingApproval
                    } else {
                        RoomMemberState::WaitingUserInput
                    },
                    active_tool,
                )
            }
        };

        self.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id: member_id.to_owned(),
            handle: member_handle.to_owned(),
            state,
            active_tool,
            turn_id: Some(turn_id.to_owned()),
        })?;
        {
            let mut pending = self
                .pending_approvals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.insert(
                approval.id.clone(),
                PendingApprovalEntry {
                    member_id: member_id.to_owned(),
                    reply,
                },
            );
        }
        self.output
            .emit(&LocalSessionOutput::LocalApproval { approval })
    }
}

fn resolve_pending_approval(
    pending: &StdMutex<HashMap<String, PendingApprovalEntry>>,
    request_id: &str,
    choice: Option<usize>,
    answer: Option<String>,
) {
    let reply = {
        let mut guard = pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(request_id).map(|entry| entry.reply)
    };
    let Some(reply) = reply else {
        return;
    };
    match reply {
        PendingReply::Approval(tx) => {
            let _ = tx.send(ApprovalResponse {
                approved: choice == Some(0),
                note: (choice != Some(0)).then(|| "denied by operator".to_owned()),
            });
        }
        PendingReply::Question {
            reply: tx,
            options,
            ..
        } => {
            let resolved = answer
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| choice.and_then(|idx| options.get(idx)).cloned());
            let _ = tx.send(AskUserResponse {
                answered: resolved.is_some(),
                answer: resolved.unwrap_or_default(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_room(
    mut config: ControllerConfig,
    options: ControllerSpawnOptions,
    profiles: BTreeMap<String, ProfileConfig>,
    work_mode: LocalWorkMode,
    previous_scenario: Option<String>,
    initial_members: Vec<RoomMemberSpec>,
    default_target_member_id: Option<String>,
    mut input: mpsc::Receiver<Result<String>>,
) -> Result<()> {
    let Some(raw_session_dir) = config.session_dir.clone() else {
        bail!("Desktop room sessions require --session-dir");
    };
    fs::create_dir_all(&raw_session_dir)
        .with_context(|| format!("create room session dir '{}'", raw_session_dir.display()))?;
    let session_dir = fs::canonicalize(&raw_session_dir).unwrap_or(raw_session_dir);
    let workdir = fs::canonicalize(&config.workdir).unwrap_or_else(|_| config.workdir.clone());
    config.workdir = workdir.clone();
    config.initial_prompt = None;

    let bb_dir = session_dir.join("blackboard");
    fs::create_dir_all(&bb_dir)
        .with_context(|| format!("create room blackboard dir '{}'", bb_dir.display()))?;
    let bb_path = bb_dir.join("blackboard.sqlite");
    let blackboard = open_blackboard_store(BlackboardBackend::SqliteWal, &bb_path)?;

    let workspace_secrets = collect_workspace_env_secrets(&workdir);
    let redactor = SecretRedactor::from_profile(&config.profile, workspace_secrets);

    let feed_path = session_dir.join("room_feed.jsonl");
    let feed_existed = feed_path.is_file();
    let mut feed_store = RoomFeedStore::open(feed_path)?;
    if !feed_existed && feed_store.latest_seq() == 0 {
        seed_room_feed_from_single_agent_events(
            &mut feed_store,
            &session_dir.join("events.jsonl"),
            &initial_members,
            &redactor,
        );
    }
    let latest_seq = feed_store.latest_seq();

    let mut members_map = HashMap::new();
    let mut member_order = Vec::new();
    for spec in &initial_members {
        if !members_map.contains_key(&spec.id) {
            let last_seen = feed_store.last_seq_for_member(&spec.id);
            members_map.insert(
                spec.id.clone(),
                Arc::new(MemberSlot::with_last_seen_seq(spec.clone(), last_seen)),
            );
            member_order.push(spec.id.clone());
        }
    }

    let host_nonce: String = SessionId::new()
        .as_str()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();

    let shared = Arc::new(RoomShared {
        workdir,
        session_dir,
        bb_path,
        blackboard,
        base_config: config,
        base_options: options,
        profiles,
        work_mode: StdRwLock::new(work_mode),
        previous_scenario,
        redactor,
        output: RoomOutputSink::new(),
        feed: AsyncMutex::new(feed_store),
        members: AsyncMutex::new(members_map),
        member_order: AsyncMutex::new(member_order),
        members_index: StdRwLock::new(initial_members.clone()),
        default_target_member_id: AsyncMutex::new(default_target_member_id),
        pending_approvals: Arc::new(StdMutex::new(HashMap::new())),
        host_nonce,
        turn_seq: AtomicU64::new(0),
        rewind_epoch: AtomicU64::new(0),
        rewind_notify: Arc::new(Notify::new()),
        room_cancel: CancellationToken::new(),
        room_dispatcher: OnceLock::new(),
    });

    let dispatcher: Arc<dyn RoomMemberDispatcher> = Arc::new(RoomDispatcherImpl::new(Arc::clone(&shared)));
    let _ = shared.room_dispatcher.set(dispatcher);

    shared.output.emit(&LocalSessionOutput::RoomReady {
        members: shared.roster_snapshot().await,
        latest_seq,
    })?;

    let mut active_tasks: Vec<JoinHandle<()>> = Vec::new();
    let mut loop_err: Option<anyhow::Error> = None;

    loop {
        let control = match next_message::<LocalSessionInput>(&mut input).await {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(err) => {
                loop_err = Some(err);
                break;
            }
        };

        match control {
            LocalSessionInput::RoomSend {
                request_id,
                prompt,
                target_member_ids,
                isolation,
                task_label,
                private,
            } => {
                if let Err(err) = handle_room_send(
                    &shared,
                    &mut active_tasks,
                    request_id,
                    prompt,
                    target_member_ids,
                    isolation,
                    task_label,
                    private,
                )
                .await
                {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::RoomSteer {
                member_id,
                prompt,
                request_id,
                private,
            } => {
                if let Err(err) = handle_room_steer(
                    &shared,
                    &mut active_tasks,
                    member_id,
                    prompt,
                    request_id,
                    private,
                )
                .await
                {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::RoomCancelMember { member_id } => {
                if let Err(err) = handle_room_cancel(&shared, member_id).await {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::RoomUpsertMember { member } => {
                if let Err(err) = handle_room_upsert(&shared, member).await {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::RoomRemoveMember { member_id } => {
                if let Err(err) = handle_room_remove(&shared, &mut active_tasks, member_id).await {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::RoomResetMember { member_id } => {
                active_tasks.retain(|h| !h.is_finished());
                let shared_clone = Arc::clone(&shared);
                active_tasks.push(tokio::spawn(async move {
                    if let Err(err) = handle_room_reset(&shared_clone, member_id).await {
                        let _ = shared_clone.output.emit(&LocalSessionOutput::LocalNotice {
                            message: shared_clone.redactor.redact_str(&err.to_string()),
                        });
                    }
                }));
            }
            LocalSessionInput::RoomSetDefaultTarget { member_id } => {
                let mut def = shared.default_target_member_id.lock().await;
                *def = member_id;
            }
            LocalSessionInput::RoomRewind {
                request_id,
                target_seq,
            } => {
                if let Err(err) = rewind::handle_room_rewind(&shared, request_id, target_seq).await
                {
                    let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                        message: shared.redactor.redact_str(&err.to_string()),
                    });
                }
            }
            LocalSessionInput::SetWorkMode { work_mode } => {
                let prev_mode = shared.current_work_mode();
                shared.set_work_mode(work_mode);
                // Propagate live work mode to already-warm Native controllers (respecting per-member
                // `read_only`) and trigger respawn for ACP slots when toggling Plan mode so ACP
                // permission policies re-clamp cleanly on the next turn.
                let slots: Vec<Arc<MemberSlot>> = {
                    let map = shared.members.lock().await;
                    map.values().cloned().collect()
                };
                let plan_toggled =
                    (prev_mode == LocalWorkMode::Plan) != (work_mode == LocalWorkMode::Plan);
                for slot in &slots {
                    let spec = slot.spec_snapshot();
                    let effective_mode = if spec.read_only || work_mode == LocalWorkMode::Plan {
                        LocalWorkMode::Plan
                    } else {
                        work_mode
                    };
                    if let Ok(rt_guard) = slot.runtime.try_lock()
                        && let Some(member::MemberRuntime::Native(native)) = rt_guard.as_ref()
                    {
                        native.controller.set_shared_work_mode(effective_mode);
                    }
                    if plan_toggled && !spec.executor.trim().eq_ignore_ascii_case("native") {
                        slot.runtime_generation.fetch_add(1, Ordering::SeqCst);
                    }
                }
                if work_mode == LocalWorkMode::FullAccess {
                    let mut guard = shared
                        .pending_approvals
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let approval_ids: Vec<String> = guard
                        .iter()
                        .filter_map(|(id, entry)| match &entry.reply {
                            PendingReply::Approval(_)
                            | PendingReply::Question { is_approval: true, .. } => Some(id.clone()),
                            PendingReply::Question { is_approval: false, .. } => None,
                        })
                        .collect();
                    for id in approval_ids {
                        if let Some(entry) = guard.remove(&id) {
                            match entry.reply {
                                PendingReply::Approval(tx) => {
                                    let _ = tx.send(ApprovalResponse {
                                        approved: true,
                                        note: Some("full-access-mode".to_owned()),
                                    });
                                }
                                PendingReply::Question {
                                    reply: tx, options, ..
                                } => {
                                    let _ = tx.send(AskUserResponse {
                                        answered: !options.is_empty(),
                                        answer: options.into_iter().next().unwrap_or_default(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            LocalSessionInput::Resolve {
                request_id,
                choice,
                answer,
            } => {
                resolve_pending_approval(&shared.pending_approvals, &request_id, choice, answer);
            }
            LocalSessionInput::RoomClose | LocalSessionInput::Cancel => break,
            LocalSessionInput::MessageChild { .. }
            | LocalSessionInput::InspectBackgroundJob { .. }
            | LocalSessionInput::KillBackgroundJob { .. }
            | LocalSessionInput::Steer { .. } => {}
        }
    }

    // Graceful teardown: cancel room-wide token (including Lead background dispatches),
    // fail-closed drop pending approvals, cancel active turns, drain/abort tasks within deadline,
    // and shut down cached member runtimes so all SessionWriteLocks and ACP children exit cleanly.
    shared.room_cancel.cancel();
    shared.rewind_notify.notify_waiters();
    {
        let mut pending = shared
            .pending_approvals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.clear();
    }
    let slots: Vec<Arc<MemberSlot>> = {
        let map = shared.members.lock().await;
        map.values().cloned().collect()
    };
    for slot in &slots {
        let _ = slot.signal_cancel();
    }
    let drain_deadline = tokio::time::Instant::now() + Duration::from_secs(ROOM_SHUTDOWN_DRAIN_SECS);
    for mut handle in active_tasks {
        let remaining = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || tokio::time::timeout(remaining, &mut handle).await.is_err() {
            handle.abort();
            let _ = handle.await;
        }
    }
    for slot in &slots {
        let remaining = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
        let timeout = remaining.max(Duration::from_secs(2));
        let _ = tokio::time::timeout(timeout, shutdown_slot_runtime(slot)).await;
    }

    if let Some(err) = loop_err {
        return Err(err);
    }
    shared.output.emit(&LocalSessionOutput::LocalDone)
}

fn clip_seed_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    const SUFFIX: &str = "...[truncated]";
    let keep = max_chars.saturating_sub(SUFFIX.len());
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push_str(SUFFIX);
    out
}

/// Carries over recent prior single-agent exchanges from `<session_dir>/events.jsonl`
/// into a freshly created `room_feed.jsonl` when a 1:1 thread is promoted to a Room.
///
/// Seeded assistant entries intentionally leave `member_id = None` (while setting `handle`
/// to the promoted lead/first member) so that EVERY room member — including the promoted
/// first member whose isolated `members/<id>/events.jsonl` starts empty — receives the
/// pre-upgrade context once via `<room_delta>`.
fn seed_room_feed_from_single_agent_events(
    feed_store: &mut RoomFeedStore,
    events_path: &Path,
    initial_members: &[RoomMemberSpec],
    redactor: &SecretRedactor,
) {
    if feed_store.latest_seq() > 0 || !events_path.is_file() {
        return;
    }
    let Ok(file) = fs::File::open(events_path) else {
        return;
    };
    let mut ordered: Vec<EventEnvelope> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(env) = serde_json::from_str::<EventEnvelope>(trimmed) {
            by_id.insert(env.id.to_string(), ordered.len());
            ordered.push(env);
        }
    }
    if ordered.is_empty() {
        return;
    }

    let head_path = events_path.with_extension("jsonl.head");
    let active_indices: Vec<usize> = if let Ok(raw_head) = fs::read_to_string(&head_path)
        && let Some(head_id) = serde_json::from_str::<serde_json::Value>(&raw_head)
            .ok()
            .and_then(|v| v.get("head").and_then(|h| h.as_str()).map(str::to_owned))
            .or_else(|| {
                let t = raw_head.trim();
                (!t.is_empty()).then(|| t.to_owned())
            })
        && by_id.contains_key(&head_id)
    {
        let mut chain = Vec::new();
        let mut cursor = Some(head_id);
        let mut steps = 0usize;
        while let Some(id) = cursor {
            steps += 1;
            if steps > ordered.len() {
                break;
            }
            let Some(&idx) = by_id.get(&id) else {
                break;
            };
            chain.push(idx);
            cursor = ordered[idx].parent_id.as_ref().map(ToString::to_string);
        }
        chain.reverse();
        chain
    } else {
        (0..ordered.len()).collect()
    };

    let promoted_handle = initial_members
        .iter()
        .find(|m| m.is_lead)
        .or_else(|| initial_members.first())
        .map(|m| m.handle.trim().trim_start_matches('@').to_owned())
        .filter(|h| !h.is_empty());

    let mut extracted: Vec<(RoomFeedKind, Option<String>, String, Option<String>)> = Vec::new();
    for idx in active_indices {
        match &ordered[idx].payload {
            EventPayload::UserInput { content, metadata } => {
                let text = clip_seed_text(
                    &redactor.redact_str(content),
                    PRIOR_SINGLE_AGENT_MAX_ENTRY_CHARS,
                );
                let req_id = metadata
                    .get(USER_INPUT_CLIENT_MSG_ID_KEY)
                    .or_else(|| metadata.get(USER_INPUT_REQUEST_ID_KEY))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if !text.is_empty() {
                    extracted.push((RoomFeedKind::User, None, text, req_id));
                }
            }
            EventPayload::ModelResponse { content, .. } => {
                let text = clip_seed_text(
                    &redactor.redact_str(content),
                    PRIOR_SINGLE_AGENT_MAX_ENTRY_CHARS,
                );
                if !text.is_empty() {
                    extracted.push((
                        RoomFeedKind::MemberReply,
                        promoted_handle.clone(),
                        text,
                        None,
                    ));
                }
            }
            _ => {}
        }
    }
    if extracted.is_empty() {
        return;
    }

    let start = extracted
        .len()
        .saturating_sub(PRIOR_SINGLE_AGENT_MAX_ENTRIES);
    for (kind, handle, text, req_id) in extracted.into_iter().skip(start) {
        if let Err(err) =
            feed_store.append_with_request_id(kind, None, handle, Vec::new(), text, None, req_id)
        {
            tracing::warn!(
                %err,
                "failed seeding prior single-agent history into room_feed.jsonl"
            );
            break;
        }
    }
}
