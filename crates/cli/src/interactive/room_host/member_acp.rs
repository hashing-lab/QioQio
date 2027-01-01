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
use qioqio_daemon::local_session::{
    LocalSessionOutput, LocalWorkMode, RoomMemberSpec, RoomMemberState,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{AcpPermissionPolicyConfig, BlackboardBackend, RoleBinding};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::interactive::hitl::{ChannelHitlApprover, HitlUiRequest};
use crate::interactive::hosted_state::{
    constrain_hosted_acp_profile, constrain_hosted_profile_with_overrides,
    load_scenario_capability_overrides_from_env,
};
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::settings::resolve_acp_executor_alias;
use crate::interactive::stream_session::{ObservedSession, SessionObservation};
use crate::wiring::acp_exec::{ScopingAcpExecutor, build_room_acp_executor};

use super::RoomShared;
use super::member::{
    ActiveControlGuard, ActiveTurnControl, MemberRuntime, MemberSlot, RawTurnResult,
    safe_member_dir_name,
};
use super::stream::emit_observed_event_stream;

pub(super) struct AcpMemberRuntime {
    pub(super) executor: Arc<ScopingAcpExecutor>,
    pub(super) session_id: SessionId,
    pub(super) event_log: Arc<dyn EventLog>,
    pub(super) session: Arc<dyn SessionState>,
    pub(super) obs_rx: mpsc::UnboundedReceiver<SessionObservation>,
    pub(super) hitl_rx: mpsc::Receiver<HitlUiRequest>,
    pub(super) workdir: PathBuf,
    pub(super) generation: u64,
    pub(super) read_only: bool,
    pub(super) first_turn_done: bool,
    pub(super) role_prompt: Option<String>,
    pub(super) model_id: Option<String>,
    pub(super) effort: Option<String>,
}

impl AcpMemberRuntime {
    pub(super) async fn shutdown(mut self) {
        self.hitl_rx.close();
        while self.hitl_rx.try_recv().is_ok() {}
        self.executor.shutdown_persistent().await;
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
    force_read_only: bool,
    cancel_token: CancellationToken,
) -> Result<RawTurnResult> {
    let effective_read_only = spec.read_only || force_read_only;
    let generation = slot.runtime_generation.load(Ordering::SeqCst);
    let mut rt_guard = slot.runtime.lock().await;

    let needs_spawn = match rt_guard.as_ref() {
        Some(MemberRuntime::Acp(acp)) => {
            acp.workdir != effective_workdir
                || acp.generation != generation
                || acp.read_only != effective_read_only
        }
        _ => true,
    };
    if needs_spawn {
        if let Some(old) = rt_guard.take() {
            old.shutdown().await;
        }
        let acp = spawn_acp_member(
            shared,
            spec,
            effective_workdir,
            effective_read_only,
            generation,
        )?;
        *rt_guard = Some(MemberRuntime::Acp(Box::new(acp)));
    }

    let prior_history_block = {
        let Some(MemberRuntime::Acp(acp)) = rt_guard.as_ref() else {
            bail!("ACP runtime disappeared unexpectedly");
        };
        seed_acp_history_and_record_input(shared, acp, spec, &raw_prompt, turn_room_seq, request_id)
            .await
    };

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
            cancel_tx: cancel_tx.clone(),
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
            if let Some(MemberRuntime::Acp(acp)) = rt_guard.as_ref() {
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
            }
            current_prompt = format!("{current_prompt}\n\n[Steering Update]\n{joined}");
        }

        let run_res = {
            let Some(MemberRuntime::Acp(acp)) = rt_guard.as_mut() else {
                bail!("ACP runtime disappeared unexpectedly");
            };
            let (task, exec_ctx) = build_acp_turn_request(
                shared,
                acp,
                spec,
                effective_workdir,
                &current_prompt,
                pending_prior_history.take(),
                cancel_rx,
            );
            await_acp_execution(
                shared,
                acp,
                spec,
                turn_id,
                task,
                &exec_ctx,
                effective_read_only,
                &cancel_tx,
                cancel_token.clone(),
                &mut last_state,
            )
            .await?
        };

        let mut merged_steers: Vec<String> = Vec::new();
        while let Ok(steer) = steer_rx.try_recv() {
            merged_steers.push(steer);
        }
        merged_steers.extend(
            slot.take_pending_steers_for_current_channel()
                .into_iter()
                .map(|s| s.prompt),
        );

        if !merged_steers.is_empty() && !cancel_token.is_cancelled() {
            // Hard-steer: coalesce pending directives and re-prompt the persistent ACP session.
            let (next_prompt, reloaded_history) = apply_acp_steers_for_reprompt(
                shared,
                &mut rt_guard,
                spec,
                effective_workdir,
                effective_read_only,
                turn_id,
                generation,
                request_id,
                &current_prompt,
                &run_res,
                &merged_steers,
                &mut total_usage,
                &mut total_steps,
                &mut recovered_once,
                &mut last_state,
            )
            .await?;
            current_prompt = next_prompt;
            if reloaded_history.is_some() {
                pending_prior_history = reloaded_history;
            }
            continue;
        }

        match run_res {
            Ok(outcome) => {
                if let Some(MemberRuntime::Acp(acp)) = rt_guard.as_mut() {
                    acp.first_turn_done = true;
                }
                total_usage.accumulate(&outcome.usage);
                total_steps = total_steps.saturating_add(u32::try_from(outcome.steps).unwrap_or(1));
                let cancelled = matches!(outcome.termination, RunTermination::Cancelled)
                    || cancel_token.is_cancelled();
                return Ok(RawTurnResult {
                    final_text: outcome.final_output,
                    tokens_in: total_usage.input_tokens,
                    tokens_out: total_usage.output_tokens,
                    cached_tokens: total_usage.cached_tokens,
                    steps: total_steps,
                    cancelled,
                });
            }
            Err(err) => {
                let err_str = err.to_string();
                let is_unexpected_exit = err_str.contains("terminated unexpectedly")
                    || err_str.contains("channel closed");
                let first_done = matches!(
                    rt_guard.as_ref(),
                    Some(MemberRuntime::Acp(acp)) if acp.first_turn_done
                );
                if is_unexpected_exit && first_done && !recovered_once && !cancel_token.is_cancelled()
                {
                    recovered_once = true;
                    tracing::warn!(
                        member_id = %spec.id,
                        handle = %spec.handle,
                        error = %err_str,
                        "restarting persistent ACP member after unexpected exit"
                    );
                    // Drop & shut down the old ACP runtime BEFORE calling `spawn_acp_member` so
                    // its `SessionWriteLock` on `members/<id>/events.jsonl` is released first.
                    if let Some(old) = rt_guard.take() {
                        old.shutdown().await;
                    }
                    let fresh = spawn_acp_member(
                        shared,
                        spec,
                        effective_workdir,
                        effective_read_only,
                        generation,
                    )?;
                    pending_prior_history =
                        load_acp_recovery_history(&fresh, request_id).await;
                    *rt_guard = Some(MemberRuntime::Acp(Box::new(fresh)));
                    continue;
                }
                return Err(err.into());
            }
        }
    }
}

async fn load_acp_recovery_history(
    acp: &AcpMemberRuntime,
    current_request_id: &str,
) -> Option<Vec<qioqio_core::ChatMessage>> {
    let Ok(Some(hid)) = acp.event_log.head().await else {
        return None;
    };
    let Ok(mut lineage) = acp.event_log.lineage(&hid).await else {
        return None;
    };
    // Exclude the in-flight turn's own `UserInput` (already recorded at turn start) so the
    // retried prompt is not duplicated inside `[Prior Conversation History]`.
    if !current_request_id.trim().is_empty()
        && let Some(pos) = lineage.iter().rposition(|ev| {
            matches!(
                &ev.payload,
                EventPayload::UserInput { metadata, .. }
                    if metadata
                        .get(USER_INPUT_REQUEST_ID_KEY)
                        .and_then(serde_json::Value::as_str)
                        == Some(current_request_id)
            )
        })
    {
        lineage.truncate(pos);
    }
    let rebuilt = crate::interactive::history::rebuild_messages_from_lineage(&lineage, &[]);
    (!rebuilt.is_empty()).then_some(rebuilt)
}

async fn seed_acp_history_and_record_input(
    shared: &Arc<RoomShared>,
    acp: &AcpMemberRuntime,
    spec: &RoomMemberSpec,
    raw_prompt: &str,
    turn_room_seq: u64,
    request_id: &str,
) -> Option<Vec<qioqio_core::ChatMessage>> {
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
                    content: shared.redactor.redact_str(raw_prompt),
                    metadata: user_meta,
                },
            ))
            .await;
    }
    prior_history_block
}

#[allow(clippy::too_many_arguments)]
async fn apply_acp_steers_for_reprompt(
    shared: &Arc<RoomShared>,
    rt_guard: &mut Option<MemberRuntime>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    effective_read_only: bool,
    turn_id: &str,
    generation: u64,
    request_id: &str,
    prior_turn_prompt: &str,
    run_res: &qioqio_core::CoreResult<qioqio_core::AgentRunOutcome>,
    merged_steers: &[String],
    total_usage: &mut TokenUsage,
    total_steps: &mut u32,
    recovered_once: &mut bool,
    last_state: &mut RoomMemberState,
) -> Result<(String, Option<Vec<qioqio_core::ChatMessage>>)> {
    let mut respawned = false;
    let mut reloaded_history = None;
    match run_res {
        Ok(outcome) => {
            if let Some(MemberRuntime::Acp(acp)) = rt_guard.as_mut() {
                acp.first_turn_done = true;
            }
            total_usage.accumulate(&outcome.usage);
            *total_steps = total_steps.saturating_add(u32::try_from(outcome.steps).unwrap_or(1));
        }
        Err(err) => {
            let err_str = err.to_string();
            let is_unexpected_exit =
                err_str.contains("terminated unexpectedly") || err_str.contains("channel closed");
            if is_unexpected_exit && !*recovered_once {
                *recovered_once = true;
                respawned = true;
                tracing::warn!(
                    member_id = %spec.id,
                    handle = %spec.handle,
                    error = %err_str,
                    "restarting persistent ACP member before applying pending steer"
                );
                if let Some(old) = rt_guard.take() {
                    old.shutdown().await;
                }
                let fresh = spawn_acp_member(
                    shared,
                    spec,
                    effective_workdir,
                    effective_read_only,
                    generation,
                )?;
                reloaded_history = load_acp_recovery_history(&fresh, request_id).await;
                *rt_guard = Some(MemberRuntime::Acp(Box::new(fresh)));
            }
        }
    }
    let joined = merged_steers.join("\n");
    if let Some(MemberRuntime::Acp(acp)) = rt_guard.as_ref() {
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
    }
    *last_state = RoomMemberState::Thinking;
    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        state: RoomMemberState::Thinking,
        active_tool: None,
        turn_id: Some(turn_id.to_owned()),
    });
    let next_prompt = if respawned {
        format!("{prior_turn_prompt}\n\n[Steering Update]\n{joined}")
    } else {
        format!("[Steering Update]\n{joined}")
    };
    Ok((next_prompt, reloaded_history))
}

fn build_acp_turn_request(
    shared: &Arc<RoomShared>,
    acp: &AcpMemberRuntime,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    current_prompt: &str,
    pending_prior_history: Option<Vec<qioqio_core::ChatMessage>>,
    cancel_rx: watch::Receiver<bool>,
) -> (AgentTask, ExecutionContext) {
    let prompt_with_history = match pending_prior_history {
        Some(hist) if !hist.is_empty() => {
            crate::interactive::history::format_external_history_prompt(&hist, current_prompt)
        }
        _ => current_prompt.to_owned(),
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
    if let Some(effort) = acp
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        metadata.insert("explicit_effort".to_owned(), json!(effort));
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
    (task, exec_ctx)
}

#[allow(clippy::too_many_arguments)]
async fn await_acp_execution(
    shared: &Arc<RoomShared>,
    acp: &mut AcpMemberRuntime,
    spec: &RoomMemberSpec,
    turn_id: &str,
    task: AgentTask,
    exec_ctx: &ExecutionContext,
    effective_read_only: bool,
    cancel_tx: &watch::Sender<bool>,
    cancel_token: CancellationToken,
    last_state: &mut RoomMemberState,
) -> Result<qioqio_core::CoreResult<qioqio_core::AgentRunOutcome>> {
    let executor: Arc<dyn AgentExecutor> = Arc::clone(&acp.executor) as Arc<dyn AgentExecutor>;
    let exec_fut = executor.execute(task, exec_ctx);
    tokio::pin!(exec_fut);

    let mut obs_closed = false;
    let mut hitl_closed = false;
    let mut cancelled = false;
    let run_res = loop {
        tokio::select! {
            res = &mut exec_fut => break res,
            _ = cancel_token.cancelled(), if !cancelled => {
                cancelled = true;
                shared.drop_pending_approvals_for_member(&spec.id);
                let _ = cancel_tx.send(true);
            }
            obs = acp.obs_rx.recv(), if !obs_closed => match obs {
                Some(SessionObservation::Persisted(env)) => {
                    emit_observed_event_stream(
                        shared,
                        &spec.id,
                        &spec.handle,
                        turn_id,
                        env.payload,
                        &shared.redactor,
                        last_state,
                    );
                }
                Some(_) => {}
                None => obs_closed = true,
            },
            req = acp.hitl_rx.recv(), if !hitl_closed => match req {
                Some(req) if !cancelled => {
                    let live_mode = if effective_read_only {
                        LocalWorkMode::Plan
                    } else {
                        shared.current_work_mode()
                    };
                    shared.handle_member_hitl(
                        req,
                        &spec.id,
                        &spec.handle,
                        turn_id,
                        live_mode,
                    )?;
                }
                Some(_dropped_while_cancelled) => {}
                None => hitl_closed = true,
            },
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
                last_state,
            );
        }
    }
    Ok(run_res)
}

fn spawn_acp_member(
    shared: &Arc<RoomShared>,
    spec: &RoomMemberSpec,
    effective_workdir: &Path,
    effective_read_only: bool,
    generation: u64,
) -> Result<AcpMemberRuntime> {
    let mut profile = shared.base_config.profile.clone();
    profile.safety.budget.max_steps = 0;
    profile.safety.budget.max_wall_secs = 0;
    let scenario_overrides = load_scenario_capability_overrides_from_env();
    constrain_hosted_profile_with_overrides(
        &mut profile,
        shared.base_options.untrusted_repo,
        &scenario_overrides,
    );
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

    let shared_work_mode = shared.current_work_mode();
    let is_plan_or_ro = effective_read_only || shared_work_mode == LocalWorkMode::Plan;
    if is_plan_or_ro {
        profile.sandbox.read_only_rootfs = true;
    }
    let role_key = spec.handle.trim().trim_start_matches('@').to_owned();
    let binding = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some(template_name),
        model: spec.model_id.clone(),
        role_prompt: spec.role_prompt.clone(),
        persistent_session: Some(!shared.base_options.untrusted_repo),
        acp_permission_policy: if is_plan_or_ro {
            Some(AcpPermissionPolicyConfig::ApproveSafeOnly)
        } else {
            None
        },
        ..RoleBinding::default()
    };
    profile.roles.insert(role_key.clone(), binding.clone());
    let interaction_mode = if is_plan_or_ro {
        InteractionMode::PlanMode
    } else {
        match shared_work_mode {
            LocalWorkMode::Plan => InteractionMode::PlanMode,
            LocalWorkMode::Auto => InteractionMode::Auto,
            LocalWorkMode::FullAccess => InteractionMode::FullAccess,
            LocalWorkMode::Act => InteractionMode::Normal,
        }
    };
    constrain_hosted_acp_profile(
        &mut profile,
        effective_workdir,
        interaction_mode,
        shared.base_options.untrusted_repo,
    );
    let constrained_binding = profile.roles.get(&role_key).cloned().unwrap_or(binding);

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
    let exe_path = std::env::current_exe().ok();
    let executor = build_room_acp_executor(
        &spec.handle,
        &constrained_binding,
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
        read_only: effective_read_only,
        first_turn_done: false,
        role_prompt: spec.role_prompt.clone(),
        model_id: spec.model_id.clone(),
        effort: spec.effort.clone(),
    })
}
