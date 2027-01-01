//! Persistent Zed-style multi-turn ACP session worker.
//!
//! Keeps one ACP child subprocess and `sessionId` alive across turns so
//! subsequent prompts reuse the agent's native conversation state without
//! cold-starting the adapter or flattening chat history.
//!
//! Ported from `backup/h-wip-stash-7ab761f` with three hardening passes
//! (checked against the acpx engineering checklist, not its code):
//! - Single-owner queue: the worker drains turns strictly serially, so at most
//!   one `session/prompt` is in flight per ACP session.
//! - Cancel races: a turn whose `CancellationToken` already fired is skipped
//!   before it is ever prompted, so a caller that gave up while queued cannot
//!   burn agent quota afterwards.
//! - Subprocess cleanup: dropping the handle closes the turn channel first,
//!   giving the ACP SDK's graceful shutdown (stdin EOF -> SIGTERM -> SIGKILL
//!   of the process group) a bounded window to finish before forcing an abort,
//!   so no zombie agent processes outlive the adapter.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    InitializeRequest, McpServer, NewSessionRequest, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification,
};
use agent_client_protocol::{AcpAgent, Agent, Client, LineDirection};
use qioqio_core::{AgentTask, EventPayload, HookStage};
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::adapter::{
    AcpAgentAdapter, PiIsolatedAgentDir, RunResultSlot, StreamItem, ZcodeIsolatedHomeDir,
    wall_cancel_grace_windows,
};
use super::executor_connect::{
    ActiveToolMap, apply_session_config_option_best_effort, capability_snapshot,
    dispatch_session_notification, emit_capability_event, extract_explicit_effort,
    extract_explicit_model, resolve_session_config_updates, run_prompt_turn,
};
use super::executor_phases::{ExecPhaseState, OuterConnectOutcome};
use super::policy::{evaluate_sync_policy, resolve_permission_outcome, to_permission_view};
use super::types::{AcpPermissionDecision, AcpPermissionPolicy, AcpSupervisorAction};

/// How long dropping a persistent handle waits for the worker to finish its
/// graceful SDK shutdown before force-aborting it. The ACP SDK's own worst-case
/// graceful path (stdin EOF grace + SIGTERM grace) is about three seconds.
const PERSISTENT_SHUTDOWN_GRACE: Duration = Duration::from_secs(4);

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ActiveTurnSink {
    stream_tx: mpsc::UnboundedSender<StreamItem>,
    executor_id: String,
    active_tools: ActiveToolMap,
    result_slot: Arc<Mutex<RunResultSlot>>,
}

struct PersistentTurnRequest {
    first_turn_prompt: String,
    followup_prompt: String,
    explicit_model: Option<String>,
    explicit_effort: Option<String>,
    force_new_session: bool,
    sink: ActiveTurnSink,
    task_token: CancellationToken,
    budget_rx: watch::Receiver<Option<String>>,
    supervisor_rx: watch::Receiver<Option<AcpSupervisorAction>>,
    result_slot: Arc<Mutex<RunResultSlot>>,
    wall_deadline: Option<tokio::time::Instant>,
    wall_grace_ms: u64,
    reply_tx: oneshot::Sender<Result<(), agent_client_protocol::Error>>,
}

pub(super) struct PersistentAcpHandle {
    work_dir: PathBuf,
    turn_tx: Option<mpsc::UnboundedSender<PersistentTurnRequest>>,
    worker_handle: Option<JoinHandle<()>>,
    _pi_dir_guard: Option<PiIsolatedAgentDir>,
    _zcode_dir_guard: Option<ZcodeIsolatedHomeDir>,
}

impl PersistentAcpHandle {
    fn is_alive_for(&self, cwd: &PathBuf) -> bool {
        self.work_dir == *cwd
            && self.worker_handle.as_ref().is_some_and(|h| !h.is_finished())
            && self.turn_tx.as_ref().is_some_and(|tx| !tx.is_closed())
    }

    pub(super) async fn shutdown(&mut self) {
        let turn_tx = self.turn_tx.take();
        drop(turn_tx);
        if let Some(mut worker_handle) = self.worker_handle.take()
            && tokio::time::timeout(PERSISTENT_SHUTDOWN_GRACE, &mut worker_handle)
                .await
                .is_err()
        {
            worker_handle.abort();
            let _ = worker_handle.await;
        }
    }
}

impl Drop for PersistentAcpHandle {
    fn drop(&mut self) {
        let turn_tx = self.turn_tx.take();
        let worker_handle = self.worker_handle.take();
        let pi_dir_guard = self._pi_dir_guard.take();
        let zcode_dir_guard = self._zcode_dir_guard.take();
        let Some(worker_handle) = worker_handle else {
            return;
        };
        // Prefer graceful teardown: dropping every turn sender closes the
        // worker's channel, its connection future completes, and the ACP SDK
        // shuts the agent process down cooperatively. Only if the worker
        // ignores that (e.g. wedged inside a hung prompt with no wall deadline)
        // do we abort it, which drops the SDK's ChildGuard and SIGKILLs the
        // whole process group — no zombie agent left behind either way.
        let abort_handle = worker_handle.abort_handle();
        let cleanup_abort = abort_handle.clone();
        let cleanup = async move {
            let _keep_pi = pi_dir_guard;
            let _keep_zcode = zcode_dir_guard;
            drop(turn_tx);
            if tokio::time::timeout(PERSISTENT_SHUTDOWN_GRACE, worker_handle)
                .await
                .is_err()
            {
                cleanup_abort.abort();
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(cleanup);
            }
            Err(_) => {
                // No ambient runtime on this thread: nothing would poll the
                // cleanup task, so fall back to scheduling an immediate abort.
                abort_handle.abort();
            }
        }
    }
}

impl AcpAgentAdapter {
    /// Gracefully shuts down any warm persistent ACP worker and awaits child process exit
    /// (bounded by [`PERSISTENT_SHUTDOWN_GRACE`], force-aborting on timeout).
    pub async fn shutdown_persistent(&self) {
        let handle = {
            let mut guard = self.persistent.lock().await;
            guard.take()
        };
        if let Some(mut handle) = handle {
            handle.shutdown().await;
        }
    }

    fn spawn_persistent_worker(
        &self,
        abs_cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        merged_env: BTreeMap<String, String>,
        pi_dir_guard: Option<PiIsolatedAgentDir>,
        zcode_dir_guard: Option<ZcodeIsolatedHomeDir>,
    ) -> PersistentAcpHandle {
        let (turn_tx, mut turn_rx) = mpsc::unbounded_channel::<PersistentTurnRequest>();
        let active_sink: Arc<Mutex<Option<ActiveTurnSink>>> = Arc::new(Mutex::new(None));

        let stderr_sink = Arc::clone(&active_sink);
        let agent = AcpAgent::new(self.build_agent_spawn_config(&abs_cwd, merged_env))
        .with_debug(move |line, dir| {
            if matches!(dir, LineDirection::Stderr)
                && let Ok(guard) = stderr_sink.lock()
                && let Some(sink) = guard.as_ref()
            {
                if let Ok(mut slot) = sink.result_slot.lock() {
                    slot.push_stderr_line(line);
                }
                let _ = sink.stream_tx.send(StreamItem::Event(
                    EventPayload::ExternalAgentOutput {
                        executor_id: sink.executor_id.clone(),
                        stream: "stderr".to_owned(),
                        content: line.to_owned(),
                        is_final: false,
                    },
                ));
            }
        });

        let notif_sink = Arc::clone(&active_sink);
        let perm_sink = Arc::clone(&active_sink);
        let perm_policy = self.config.permission_policy.clone();
        let grace_ms = self.config.cancel_grace_ms;
        let cwd_for_session = abs_cwd.clone();

        let worker_handle = tokio::spawn(async move {
            let connect_res = Client
                .v1()
                .name("qioqio-harness")
                .on_receive_notification(
                    async move |notif: SessionNotification, _cx: ConnectionTo<Agent>| {
                        let maybe = notif_sink.lock().ok().and_then(|g| {
                            g.as_ref().map(|s| {
                                (
                                    s.stream_tx.clone(),
                                    s.executor_id.clone(),
                                    Arc::clone(&s.active_tools),
                                )
                            })
                        });
                        if let Some((tx, exec_id, tools)) = maybe {
                            dispatch_session_notification(notif, &tx, &exec_id, &tools);
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |req: RequestPermissionRequest, responder, cx: ConnectionTo<Agent>| {
                        let view = to_permission_view(&req);
                        let perm_tx = perm_sink
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|s| s.stream_tx.clone()));
                        match &perm_policy {
                            AcpPermissionPolicy::AsyncCustom(cb) => {
                                let cb = Arc::clone(cb);
                                let title = view.title.clone();
                                let handle = tokio::spawn(async move { cb(view).await });
                                let abort_on_drop = AbortOnDrop(handle.abort_handle());
                                cx.spawn(async move {
                                    let _abort_guard = abort_on_drop;
                                    let decision = match handle.await {
                                        Ok(d) => d,
                                        Err(join_err) => AcpPermissionDecision::Deny {
                                            reason: format!(
                                                "fail-closed: async permission callback failed ({join_err})"
                                            ),
                                        },
                                    };
                                    let (outcome, decision_str, reason) =
                                        resolve_permission_outcome(&req, &decision);
                                    if let Some(tx) = perm_tx {
                                        let _ = tx.send(StreamItem::Event(
                                            EventPayload::HookDecision {
                                                stage: HookStage::WrapToolCall,
                                                plugin_id: "acp_permission".to_owned(),
                                                decision: decision_str.to_owned(),
                                                reason: reason.or(Some(title)),
                                            },
                                        ));
                                    }
                                    responder.respond(RequestPermissionResponse::new(outcome))
                                })?;
                                Ok(())
                            }
                            sync_policy => {
                                let decision = evaluate_sync_policy(sync_policy, &view);
                                let (outcome, decision_str, reason) =
                                    resolve_permission_outcome(&req, &decision);
                                if let Some(tx) = perm_tx {
                                    let _ = tx.send(StreamItem::Event(EventPayload::HookDecision {
                                        stage: HookStage::WrapToolCall,
                                        plugin_id: "acp_permission".to_owned(),
                                        decision: decision_str.to_owned(),
                                        reason: reason.or(Some(view.title)),
                                    }));
                                }
                                responder.respond(RequestPermissionResponse::new(outcome))
                            }
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
                    let Some(first_req) = turn_rx.recv().await else {
                        return Ok(());
                    };
                    if let Ok(mut g) = active_sink.lock() {
                        *g = Some(first_req.sink);
                    }
                    let init_resp = match cx
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await
                    {
                        Ok(resp) => resp,
                        // Surface the original RPC error (e.g. authRequired) to the
                        // awaiting turn instead of a generic "terminated" notice.
                        Err(err) => {
                            let _ = first_req.reply_tx.send(Err(err));
                            return Ok(());
                        }
                    };
                    let new_sess = match cx
                        .send_request(
                            NewSessionRequest::new(cwd_for_session.clone())
                                .mcp_servers(mcp_servers.clone()),
                        )
                        .block_task()
                        .await
                    {
                        Ok(resp) => resp,
                        Err(err) => {
                            let _ = first_req.reply_tx.send(Err(err));
                            return Ok(());
                        }
                    };
                    let mut acp_session_id = new_sess.session_id.clone();
                    let mut config_options = new_sess.config_options.clone();
                    let mut applied_model: Option<String> = None;
                    let mut applied_thought_level: Option<String> = None;

                    // Capability negotiation record: persisted once per worker
                    // (per subprocess) into the first turn's event stream.
                    if let Ok(guard) = active_sink.lock()
                        && let Some(sink) = guard.as_ref()
                    {
                        emit_capability_event(
                            &sink.stream_tx,
                            &sink.executor_id,
                            capability_snapshot(&init_resp, config_options.as_deref()),
                        );
                    }

                    // Process first turn
                    if skip_turn_if_cancelled(&first_req.task_token, &first_req.result_slot) {
                        if let Ok(mut g) = active_sink.lock() {
                            *g = None;
                        }
                    } else {
                        let resolved_cfg = resolve_session_config_updates(
                            config_options.as_deref(),
                            first_req.explicit_model.as_deref(),
                            first_req.explicit_effort.as_deref(),
                        );
                        if let Some((config_id, model)) = resolved_cfg.model {
                            let applied = apply_session_config_option_best_effort(
                                &cx,
                                &acp_session_id,
                                config_id,
                                &model,
                            )
                            .await;
                            emit_set_model_event(&active_sink, &model, applied);
                            applied_model = Some(model);
                        }
                        if let Some((config_id, requested_effort, value)) =
                            resolved_cfg.thought_level
                        {
                            let config_label = config_id.0.to_string();
                            let applied = apply_session_config_option_best_effort(
                                &cx,
                                &acp_session_id,
                                config_id,
                                &value,
                            )
                            .await;
                            emit_set_thought_level_event(
                                &active_sink,
                                &config_label,
                                &requested_effort,
                                &value,
                                applied,
                            );
                            applied_thought_level = Some(value);
                        }
                        run_prompt_turn(
                            &cx,
                            &acp_session_id,
                            first_req.first_turn_prompt,
                            &first_req.task_token,
                            first_req.budget_rx,
                            first_req.supervisor_rx,
                            &first_req.result_slot,
                            first_req.wall_deadline,
                            grace_ms,
                            first_req.wall_grace_ms,
                        )
                        .await;
                        if let Ok(mut g) = active_sink.lock() {
                            *g = None;
                        }
                    }
                    let _ = first_req.reply_tx.send(Ok(()));

                    // Process subsequent turns on the SAME live ACP session (or open a fresh
                    // `session/new` in the same subprocess when `force_new_session` is set for
                    // M05 outer-loop context rollover).
                    while let Some(req) = turn_rx.recv().await {
                        if skip_turn_if_cancelled(&req.task_token, &req.result_slot) {
                            if let Ok(mut g) = active_sink.lock() {
                                *g = None;
                            }
                            let _ = req.reply_tx.send(Ok(()));
                            continue;
                        }
                        if let Ok(mut g) = active_sink.lock() {
                            *g = Some(req.sink);
                        }
                        let mut prompt_text = req.followup_prompt;
                        if req.force_new_session {
                            match cx
                                .send_request(
                                    NewSessionRequest::new(cwd_for_session.clone())
                                        .mcp_servers(mcp_servers.clone()),
                                )
                                .block_task()
                                .await
                            {
                                Ok(rolled) => {
                                    acp_session_id = rolled.session_id.clone();
                                    config_options = rolled.config_options.clone();
                                    applied_model = None;
                                    applied_thought_level = None;
                                    prompt_text = req.first_turn_prompt;
                                    if let Ok(guard) = active_sink.lock()
                                        && let Some(sink) = guard.as_ref()
                                    {
                                        emit_capability_event(
                                            &sink.stream_tx,
                                            &sink.executor_id,
                                            json!({
                                                "type": "session_rollover",
                                                "session_id": acp_session_id.0.as_ref(),
                                            }),
                                        );
                                    }
                                }
                                Err(err) => {
                                    if let Ok(mut g) = active_sink.lock() {
                                        *g = None;
                                    }
                                    let _ = req.reply_tx.send(Err(err));
                                    return Ok(());
                                }
                            }
                        }
                        let resolved_cfg = resolve_session_config_updates(
                            config_options.as_deref(),
                            req.explicit_model.as_deref(),
                            req.explicit_effort.as_deref(),
                        );
                        if let Some((config_id, model)) = resolved_cfg.model
                            && applied_model.as_deref() != Some(model.as_str())
                        {
                            let applied = apply_session_config_option_best_effort(
                                &cx,
                                &acp_session_id,
                                config_id,
                                &model,
                            )
                            .await;
                            emit_set_model_event(&active_sink, &model, applied);
                            applied_model = Some(model);
                        }
                        if let Some((config_id, requested_effort, value)) =
                            resolved_cfg.thought_level
                            && applied_thought_level.as_deref() != Some(value.as_str())
                        {
                            let config_label = config_id.0.to_string();
                            let applied = apply_session_config_option_best_effort(
                                &cx,
                                &acp_session_id,
                                config_id,
                                &value,
                            )
                            .await;
                            emit_set_thought_level_event(
                                &active_sink,
                                &config_label,
                                &requested_effort,
                                &value,
                                applied,
                            );
                            applied_thought_level = Some(value);
                        }
                        run_prompt_turn(
                            &cx,
                            &acp_session_id,
                            prompt_text.clone(),
                            &req.task_token,
                            req.budget_rx.clone(),
                            req.supervisor_rx.clone(),
                            &req.result_slot,
                            req.wall_deadline,
                            grace_ms,
                            req.wall_grace_ms,
                        )
                        .await;
                        // Resilience for ACP agents (e.g. CodeBuddy) whose post-cancel abort
                        // teardown can outlive the initial settle window: if a follow-up turn
                        // immediately gets `StopReason::Cancelled` without local cancellation or
                        // supervisor interruption, wait briefly and retry once on the same session.
                        let transient_post_cancel = req
                            .result_slot
                            .lock()
                            .ok()
                            .is_some_and(|g| {
                                matches!(
                                    g.stop_reason,
                                    Some(agent_client_protocol::v1::schema::StopReason::Cancelled)
                                ) && !g.cancelled
                                    && !g.wall_timed_out
                                    && g.token_budget_reason.is_none()
                                    && g.supervisor_action.is_none()
                                    && g.error.is_none()
                            });
                        if transient_post_cancel && !req.task_token.is_cancelled() {
                            tokio::time::sleep(Duration::from_millis(800)).await;
                            if let Ok(mut g) = req.result_slot.lock() {
                                g.stop_reason = None;
                            }
                            run_prompt_turn(
                                &cx,
                                &acp_session_id,
                                prompt_text,
                                &req.task_token,
                                req.budget_rx,
                                req.supervisor_rx,
                                &req.result_slot,
                                req.wall_deadline,
                                grace_ms,
                                req.wall_grace_ms,
                            )
                            .await;
                        }
                        if let Ok(mut g) = active_sink.lock() {
                            *g = None;
                        }
                        let _ = req.reply_tx.send(Ok(()));
                    }
                    Ok(())
                })
                .await;

            if let Err(err) = connect_res {
                tracing::debug!(error = %err, "persistent ACP session exited");
            }
        });

        PersistentAcpHandle {
            work_dir: abs_cwd,
            turn_tx: Some(turn_tx),
            worker_handle: Some(worker_handle),
            _pi_dir_guard: pi_dir_guard,
            _zcode_dir_guard: zcode_dir_guard,
        }
    }

    pub(super) async fn exec_phase_persistent(
        &self,
        task: &AgentTask,
        abs_cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        merged_env: BTreeMap<String, String>,
        st: &mut ExecPhaseState,
        wall_deadline: Option<tokio::time::Instant>,
    ) -> OuterConnectOutcome {
        let first_turn_prompt = if task.static_system_prefix.is_empty() {
            task.prompt.clone()
        } else {
            format!("{}\n\n{}", task.static_system_prefix, task.prompt)
        };
        let followup_prompt = task
            .metadata
            .get("raw_user_prompt")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| first_turn_prompt.clone());
        let explicit_model = extract_explicit_model(task);
        let explicit_effort = extract_explicit_effort(task);
        let force_new_session = task
            .metadata
            .get("acp_force_new_session")
            .and_then(serde_json::Value::as_bool)
            == Some(true);

        let grace_ms = self.config.cancel_grace_ms;
        let (wall_inner_grace, wall_outer_grace) =
            wall_cancel_grace_windows(st.max_wall_secs, grace_ms);
        let wall_grace_ms = u64::try_from(wall_inner_grace.as_millis()).unwrap_or(grace_ms);
        let (reply_tx, reply_rx) = oneshot::channel();
        let req = PersistentTurnRequest {
            first_turn_prompt,
            followup_prompt,
            explicit_model,
            explicit_effort,
            force_new_session,
            sink: ActiveTurnSink {
                stream_tx: st.stream_tx.clone(),
                executor_id: st.executor_id.clone(),
                active_tools: Arc::new(Mutex::new(HashMap::new())),
                result_slot: Arc::clone(&st.result_slot),
            },
            task_token: st.task_token.clone(),
            budget_rx: st.budget_rx.clone(),
            supervisor_rx: st.supervisor_rx.clone(),
            result_slot: Arc::clone(&st.result_slot),
            wall_deadline,
            wall_grace_ms,
            reply_tx,
        };

        let mut guard = self.persistent.lock().await;
        let needs_spawn = guard
            .as_ref()
            .is_none_or(|handle| !handle.is_alive_for(&abs_cwd));
        if needs_spawn {
            *guard = Some(self.spawn_persistent_worker(
                abs_cwd,
                mcp_servers,
                merged_env,
                st._pi_dir_guard.take(),
                st._zcode_dir_guard.take(),
            ));
        }

        if let Some(handle) = guard.as_ref()
            && let Some(tx) = handle.turn_tx.as_ref()
            && tx.send(req).is_err()
        {
            *guard = None;
            return OuterConnectOutcome::Finished(Err(agent_client_protocol::Error::internal_error()
                .data("persistent ACP worker channel closed")));
        }

        let outer_grace = Duration::from_millis(grace_ms.saturating_add(250));
        let token_outer_grace = Duration::from_millis(grace_ms.saturating_add(150));
        let mut outer_budget_rx = st.budget_rx.clone();
        let mut outer_supervisor_rx = st.supervisor_rx.clone();

        let outcome = tokio::select! {
            biased;
            res = reply_rx => match res {
                Ok(inner) => OuterConnectOutcome::Finished(inner),
                Err(_) => {
                    // Worker exited before replying (e.g. initialize/new_session error).
                    *guard = None;
                    OuterConnectOutcome::Finished(Err(
                        agent_client_protocol::Error::internal_error()
                            .data("persistent ACP subprocess terminated unexpectedly"),
                    ))
                }
            },
            _ = async {
                st.task_token.cancelled().await;
                tokio::time::sleep(outer_grace).await;
            } => {
                *guard = None;
                OuterConnectOutcome::Cancelled
            }
            _ = async {
                match wall_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline + wall_outer_grace).await,
                    None => std::future::pending().await,
                }
            } => {
                *guard = None;
                OuterConnectOutcome::WallTimedOut
            }
            _ = async {
                loop {
                    if outer_budget_rx.borrow().is_some() {
                        break;
                    }
                    if outer_budget_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                tokio::time::sleep(token_outer_grace).await;
            } => {
                *guard = None;
                OuterConnectOutcome::TokenBudgetExceeded
            }
            _ = async {
                loop {
                    if outer_supervisor_rx.borrow().is_some() {
                        break;
                    }
                    if outer_supervisor_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(grace_ms.max(2_500).saturating_add(1_500))).await;
            } => {
                *guard = None;
                OuterConnectOutcome::SupervisorInterrupted
            }
        };

        if matches!(outcome, OuterConnectOutcome::Finished(Err(_))) {
            *guard = None;
        }
        outcome
    }
}

/// Cancel-race guard: a turn whose caller already cancelled must never reach
/// `session/prompt`, no matter how long it sat in the worker queue behind an
/// earlier turn. Marks the run cancelled and reports it as skipped.
fn skip_turn_if_cancelled(
    task_token: &CancellationToken,
    result_slot: &Arc<Mutex<RunResultSlot>>,
) -> bool {
    if !task_token.is_cancelled() {
        return false;
    }
    if let Ok(mut guard) = result_slot.lock() {
        guard.cancelled = true;
    }
    tracing::debug!("skipping already-cancelled persistent ACP turn before session/prompt");
    true
}

fn emit_set_model_event(
    active_sink: &Arc<Mutex<Option<ActiveTurnSink>>>,
    model: &str,
    applied: bool,
) {
    if let Ok(guard) = active_sink.lock()
        && let Some(sink) = guard.as_ref()
    {
        emit_capability_event(
            &sink.stream_tx,
            &sink.executor_id,
            json!({ "type": "set_model", "model": model, "applied": applied }),
        );
    }
}

fn emit_set_thought_level_event(
    active_sink: &Arc<Mutex<Option<ActiveTurnSink>>>,
    config_id: &str,
    effort: &str,
    value: &str,
    applied: bool,
) {
    if let Ok(guard) = active_sink.lock()
        && let Some(sink) = guard.as_ref()
    {
        emit_capability_event(
            &sink.stream_tx,
            &sink.executor_id,
            json!({
                "type": "set_thought_level",
                "config_id": config_id,
                "effort": effort,
                "value": value,
                "applied": applied,
            }),
        );
    }
}
