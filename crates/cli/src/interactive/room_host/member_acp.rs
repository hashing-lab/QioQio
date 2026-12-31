//! Persistent external ACP member runtime with hot session reuse, hard-steering,
//! silent lazy recovery on unexpected exit, and shared `bb-mcp` blackboard wiring.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, bail};
use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, DefaultSessionState, EventEnvelope, EventLog, EventPayload,
    ExecutionContext, ExecutorKindTag, JsonlTreeEventLog, RunTermination, SessionId,
    SessionOwnerInfo, SessionState, TaskId, TokenUsage, USER_INPUT_REQUEST_ID_KEY,
    USER_INPUT_ROOM_FEED_SEQ_KEY,
};
use qioqio_daemon::local_session::{LocalSessionOutput, RoomMemberSpec, RoomMemberState};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{AcpPermissionPolicyConfig, BlackboardBackend, RoleBinding};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::interactive::hitl::{ChannelHitlApprover, HitlUiRequest};
use crate::interactive::settings::resolve_acp_executor_alias;
use crate::interactive::stream_session::{ObservedSession, SessionObservation};
use crate::wiring::build_acp_executor;

use super::RoomShared;
use super::member::{
    ActiveControlGuard, ActiveTurnControl, MemberRuntime, MemberSlot, RawTurnResult,
    safe_member_dir_name,
};
use super::stream::emit_observed_event_stream;

pub(super) struct AcpMemberRuntime {
    pub(super) executor: Arc<dyn AgentExecutor>,
    pub(super) session_id: SessionId,
    pub(super) event_log: Arc<dyn EventLog>,
    pub(super) session: Arc<dyn SessionState>,
    pub(super) obs_rx: mpsc::UnboundedReceiver<SessionObservation>,
    pub(super) hitl_rx: mpsc::Receiver<HitlUiRequest>,
    pub(super) workdir: PathBuf,
    pub(super) generation: u64,
    pub(super) first_turn_done: bool,
    pub(super) role_prompt: Option<String>,
    pub(super) model_id: Option<String>,
}

impl AcpMemberRuntime {
    pub(super) async fn shutdown(mut self) {
        self.hitl_rx.close();
        while self.hitl_rx.try_recv().is_ok() {}
        drop(self.executor);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_acp_member_turn(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    turn_id: &str,
    composed_prompt: String,
    raw_prompt: String,
    turn_room_seq: u64,
    request_id: &str,
) -> Result<RawTurnResult> {
    let generation = slot.runtime_generation.load(Ordering::SeqCst);
    let mut rt_guard = slot.runtime.lock().await;

    let needs_spawn = match rt_guard.as_ref() {
        Some(MemberRuntime::Acp(acp)) => {
            acp.workdir != effective_workdir || acp.generation != generation
        }
        _ => true,
    };
    if needs_spawn {
        if let Some(old) = rt_guard.take() {
            old.shutdown().await;
        }
        let acp = spawn_acp_member(shared, spec, effective_workdir, generation)?;
        *rt_guard = Some(MemberRuntime::Acp(Box::new(acp)));
    }

    let Some(MemberRuntime::Acp(acp)) = rt_guard.as_mut() else {
        bail!("ACP runtime disappeared unexpectedly");
    };

    // When launching a fresh ACP runtime after startup or rewind, seed `first_turn_prompt` with
    // the member's persisted `.head` lineage BEFORE appending the new turn's `UserInput`.
    let prior_history_block = if !acp.first_turn_done {
        if let Ok(Some(hid)) = acp.event_log.head().await
            && let Ok(lineage) = acp.event_log.lineage(&hid).await
        {
            let rebuilt = crate::interactive::history::rebuild_messages_from_lineage(&lineage, &[]);
            (!rebuilt.is_empty()).then_some(rebuilt)
        } else {
            None
        }
    } else {
        None
    };

    if !raw_prompt.trim().is_empty() {
        let mut user_meta = BTreeMap::new();
        if turn_room_seq > 0 {
            user_meta.insert(USER_INPUT_ROOM_FEED_SEQ_KEY.to_owned(), json!(turn_room_seq));
        }
        if !request_id.trim().is_empty() {
            user_meta.insert(USER_INPUT_REQUEST_ID_KEY.to_owned(), json!(request_id));
        }
        let _ = acp
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string(spec.handle.clone()),
                acp.executor.kind(),
                EventPayload::UserInput {
                    content: shared.redactor.redact_str(&raw_prompt),
                    metadata: user_meta,
                },
            ))
            .await;
    }

    let (steer_tx, mut steer_rx) = mpsc::unbounded_channel::<String>();
    let mut current_prompt = composed_prompt;
    let mut pending_prior_history = prior_history_block;
    let mut last_state = RoomMemberState::Thinking;
    let mut total_usage = TokenUsage::default();
    let mut total_steps = 0u32;
    let mut recovered_once = false;

    loop {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let early_steers = slot.install_active_control(ActiveTurnControl {
            cancel_tx,
            native_controller: None,
            acp_steer_tx: Some(steer_tx.clone()),
        });
        let _control_guard = ActiveControlGuard::new(Arc::clone(slot));
        if !early_steers.is_empty() {
            let joined = early_steers
                .iter()
                .map(|s| s.prompt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let _ = acp
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(spec.handle.clone()),
                    acp.executor.kind(),
                    EventPayload::SteeringInject {
                        content: joined.clone(),
                        source: "user".to_owned(),
                    },
                ))
                .await;
            current_prompt = format!("{current_prompt}\n\n[Steering Update]\n{joined}");
        }

        let prompt_with_history = match pending_prior_history.take() {
            Some(hist) if !hist.is_empty() => {
                crate::interactive::history::format_external_history_prompt(&hist, &current_prompt)
            }
            _ => current_prompt.clone(),
        };
        let first_turn_prompt = match &acp.role_prompt {
            Some(rp) if !rp.trim().is_empty() => format!(
                "[Role Instructions ({})]\n{}\n\n{}",
                spec.handle,
                rp.trim(),
                prompt_with_history
            ),
            _ => prompt_with_history,
        };
        let mut metadata = BTreeMap::new();
        metadata.insert("persistent_session".to_owned(), json!(true));
        metadata.insert("raw_user_prompt".to_owned(), json!(current_prompt));
        if acp
            .model_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
        {
            metadata.insert("explicit_model".to_owned(), json!(true));
        }

        let mut budget = shared.base_config.profile.safety.budget.to_budget_limits();
        budget.max_steps = 0;
        budget.max_wall_secs = 0;
        let task = AgentTask {
            task_id: TaskId::new(),
            prompt: first_turn_prompt,
            role: spec.handle.clone(),
            static_system_prefix: String::new(),
            model: acp.model_id.clone().unwrap_or_default(),
            budget,
            metadata,
        };
        let mut env = BTreeMap::new();
        env.insert("QIOQIO_ACP_PERSISTENT_SESSION".to_owned(), "1".to_owned());
        env.insert(
            "QIOQIO_BLACKBOARD_PATH".to_owned(),
            shared.bb_path.display().to_string(),
        );
        let exec_ctx = ExecutionContext {
            session_id: acp.session_id.clone(),
            agent_id: AgentId::from_string(spec.handle.clone()),
            workspace_root: effective_workdir.to_path_buf(),
            work_dir: effective_workdir.to_path_buf(),
            session: Arc::clone(&acp.session),
            event_log: Arc::clone(&acp.event_log),
            blackboard: Arc::clone(&shared.blackboard),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: Some(shared.bb_path.clone()),
            env,
            cancel_rx: Some(cancel_rx),
        };

        let run_res = {
            let executor = Arc::clone(&acp.executor);
            let exec_fut = executor.execute(task, &exec_ctx);
            tokio::pin!(exec_fut);

            loop {
                tokio::select! {
                    res = &mut exec_fut => break res,
                    obs = acp.obs_rx.recv() => {
                        if let Some(SessionObservation::Persisted(env)) = obs {
                            emit_observed_event_stream(
                                shared,
                                &spec.id,
                                &spec.handle,
                                turn_id,
                                env.payload,
                                &shared.redactor,
                                &mut last_state,
                            );
                        }
                    }
                    req = acp.hitl_rx.recv() => {
                        if let Some(req) = req {
                            shared.handle_member_hitl(
                                req,
                                &spec.id,
                                &spec.handle,
                                turn_id,
                                shared.current_work_mode(),
                            )?;
                        }
                    }
                }
            }
        };

        while let Ok(obs) = acp.obs_rx.try_recv() {
            if let SessionObservation::Persisted(env) = obs {
                emit_observed_event_stream(
                    shared,
                    &spec.id,
                    &spec.handle,
                    turn_id,
                    env.payload,
                    &shared.redactor,
                    &mut last_state,
                );
            }
        }

        let mut merged_steers: Vec<String> = Vec::new();
        while let Ok(steer) = steer_rx.try_recv() {
            merged_steers.push(steer);
        }
        merged_steers.extend(slot.take_pending_steers().into_iter().map(|s| s.prompt));

        if !merged_steers.is_empty() {
            // Hard-steer: coalesce pending directives and re-prompt the persistent ACP session.
            match &run_res {
                Ok(outcome) => {
                    acp.first_turn_done = true;
                    total_usage.accumulate(&outcome.usage);
                    total_steps =
                        total_steps.saturating_add(u32::try_from(outcome.steps).unwrap_or(1));
                }
                Err(err) => {
                    let err_str = err.to_string();
                    let is_unexpected_exit = err_str.contains("terminated unexpectedly")
                        || err_str.contains("channel closed");
                    if is_unexpected_exit && !recovered_once {
                        recovered_once = true;
                        tracing::warn!(
                            member_id = %spec.id,
                            handle = %spec.handle,
                            error = %err_str,
                            "restarting persistent ACP member before applying pending steer"
                        );
                        **acp = spawn_acp_member(shared, spec, effective_workdir, generation)?;
                    }
                }
            }
            let joined = merged_steers.join("\n");
            let _ = acp
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(spec.handle.clone()),
                    acp.executor.kind(),
                    EventPayload::SteeringInject {
                        content: joined.clone(),
                        source: "user".to_owned(),
                    },
                ))
                .await;
            last_state = RoomMemberState::Thinking;
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id: spec.id.clone(),
                handle: spec.handle.clone(),
                state: RoomMemberState::Thinking,
                active_tool: None,
                turn_id: Some(turn_id.to_owned()),
            });
            current_prompt = format!("[Steering Update]\n{joined}");
            continue;
        }

        match run_res {
            Ok(outcome) => {
                acp.first_turn_done = true;
                total_usage.accumulate(&outcome.usage);
                total_steps = total_steps.saturating_add(u32::try_from(outcome.steps).unwrap_or(1));
                let cancelled = matches!(outcome.termination, RunTermination::Cancelled);
                return Ok(RawTurnResult {
                    final_text: outcome.final_output,
                    tokens_in: total_usage.input_tokens,
                    tokens_out: total_usage.output_tokens,
                    steps: total_steps,
                    cancelled,
                });
            }
            Err(err) => {
                let err_str = err.to_string();
                let is_unexpected_exit = err_str.contains("terminated unexpectedly")
                    || err_str.contains("channel closed");
                if is_unexpected_exit && acp.first_turn_done && !recovered_once {
                    recovered_once = true;
                    tracing::warn!(
                        member_id = %spec.id,
                        handle = %spec.handle,
                        error = %err_str,
                        "restarting persistent ACP member after unexpected exit"
                    );
                    **acp = spawn_acp_member(shared, spec, effective_workdir, generation)?;
                    continue;
                }
                return Err(err.into());
            }
        }
    }
}

fn spawn_acp_member(
    shared: &Arc<RoomShared>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    generation: u64,
) -> Result<AcpMemberRuntime> {
    let mut profile = shared.base_config.profile.clone();
    profile.safety.budget.max_steps = 0;
    profile.safety.budget.max_wall_secs = 0;
    if !shared.base_options.untrusted_repo {
        profile.plugins.config.m10_safety_guard.fail_closed = false;
    }
    let Some((ExecutorKindTag::Acp, Some(template_name))) =
        resolve_acp_executor_alias(&spec.executor, &profile)
    else {
        bail!(
            "unknown ACP executor '{}' for member '@{}'",
            spec.executor,
            spec.handle
        );
    };
    let member_dir = shared
        .session_dir
        .join("members")
        .join(safe_member_dir_name(&spec.id));
    fs::create_dir_all(&member_dir)
        .with_context(|| format!("create ACP member dir '{}'", member_dir.display()))?;

    let session_id = SessionId::new();
    let log_path = member_dir.join("events.jsonl");
    let event_log: Arc<dyn EventLog> = Arc::new(JsonlTreeEventLog::open_exclusive(
        &log_path,
        SessionOwnerInfo::current("room-acp-member", Some(session_id.as_str())),
    )?);
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let (obs_tx, obs_rx) = mpsc::unbounded_channel();
    let session: Arc<dyn SessionState> = Arc::new(ObservedSession::new(base_session, obs_tx));

    let (hitl_tx, hitl_rx) = mpsc::channel(16);
    let hitl: Arc<dyn HitlApprover> = Arc::new(ChannelHitlApprover::new(hitl_tx));
    let binding = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some(template_name),
        model: spec.model_id.clone(),
        role_prompt: spec.role_prompt.clone(),
        persistent_session: Some(true),
        acp_permission_policy: Some(AcpPermissionPolicyConfig::DelegateHitl),
        ..RoleBinding::default()
    };
    let exe_path = std::env::current_exe().ok();
    let executor = build_acp_executor(
        &spec.handle,
        &binding,
        &profile,
        effective_workdir,
        session_id.clone(),
        hitl,
        exe_path.as_deref(),
        BlackboardBackend::SqliteWal,
        &shared.bb_path,
    )?;

    Ok(AcpMemberRuntime {
        executor,
        session_id,
        event_log,
        session,
        obs_rx,
        hitl_rx,
        workdir: effective_workdir.to_path_buf(),
        generation,
        first_turn_done: false,
        role_prompt: spec.role_prompt.clone(),
        model_id: spec.model_id.clone(),
    })
}
