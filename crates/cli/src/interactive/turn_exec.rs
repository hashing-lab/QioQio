use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::{Result, bail};
use qioqio_adapters::{NativeExecutor, NativeExecutorConfig};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, ChatMessage, EngineConfig, EventEnvelope,
    EventId, EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry,
    FinishReason, FollowUpTask, ModelStreamUpdate, PluginManager, RunTermination, SessionId,
    SessionState, TaskId, TokenUsage, ToolDispatcher, ToolRegistry, WorktreeMergeQueue,
};
use qioqio_plugins::m10_safety_guard::{HitlApprover, Redactor, SafetyGuardPlugin};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorPlugin, RosterExecutionRequest, TeamRosterPreset,
};
use qioqio_profiles::{BlackboardBackend, ProfileConfig, TopologyKind};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::interactive::history::format_external_history_prompt;
use crate::interactive::limit_gate::run_native_turn_with_limit_gate;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::stream_preview::StreamPreviews;
use crate::interactive::stream_session::{ObservedSession, SessionObservation};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{EventEnrichingSession, SecretRedactor};
use crate::progress::ProgressReporter;
use crate::wiring::llm::RoleLlmWithGuard;
use crate::wiring::{
    AcpLiveRuntime, build_acp_executor_with_runtime, build_generic_cli_executor,
    build_llm_for_role, build_llm_for_role_with_guard_and_tracker, execute_external_with_guards,
    is_external_executor, make_agent_task, run_coordinated_group_debate, run_hybrid_orchestration,
};

/// Reuse the interactive preview redaction for headless native model updates.
pub(crate) struct NativeStreamObserver(mpsc::UnboundedReceiver<SessionObservation>);

impl NativeStreamObserver {
    pub(crate) fn wrap(session: Arc<dyn SessionState>) -> (Arc<dyn SessionState>, Self) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(ObservedSession::new(session, tx)), Self(rx))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn forward_with_persisted_and_tick(
        mut self,
        mut finished: oneshot::Receiver<()>,
        redactor: &SecretRedactor,
        safety_redactor: &Redactor,
        tick_interval: Option<std::time::Duration>,
        mut emit: impl FnMut(EventId, ModelStreamUpdate) -> Result<()>,
        mut on_persisted: impl FnMut(EventEnvelope) -> Result<()>,
        mut on_tick: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut previews = StreamPreviews::default();
        let mut ticker = tick_interval.map(|dur| {
            let mut iv = tokio::time::interval(dur);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv
        });
        if let Some(iv) = &mut ticker {
            // Consume the immediate first tick so the first heartbeat waits one full interval.
            iv.tick().await;
        }
        loop {
            enum LoopEvent {
                Observation(Option<Box<SessionObservation>>),
                Tick,
            }
            let ev = tokio::select! {
                biased;
                _ = &mut finished, if !self.0.is_closed() => {
                    self.0.close();
                    continue;
                }
                observation = self.0.recv() => LoopEvent::Observation(observation.map(Box::new)),
                _ = async {
                    if let Some(iv) = &mut ticker {
                        iv.tick().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if ticker.is_some() && !self.0.is_closed() => LoopEvent::Tick,
            };
            match ev {
                LoopEvent::Observation(Some(obs)) => match *obs {
                    SessionObservation::ModelStream { request_id, update } => {
                        for update in previews
                            .redact(&request_id, update, redactor, Some(safety_redactor))
                            .await
                        {
                            emit(request_id.clone(), update)?;
                        }
                    }
                    SessionObservation::Persisted(env) => {
                        if matches!(
                            env.payload,
                            qioqio_core::EventPayload::ModelResponse { .. }
                                | qioqio_core::EventPayload::ToolCall { .. }
                        ) {
                            for (request_id, update) in
                                previews.flush_all(redactor, Some(safety_redactor)).await
                            {
                                emit(request_id, update)?;
                            }
                        }
                        on_persisted(env)?;
                    }
                },
                LoopEvent::Observation(None) => return Ok(()),
                LoopEvent::Tick => {
                    on_tick()?;
                }
            }
        }
    }
}

pub(crate) fn apply_profile_updates(
    profile: &mut ProfileConfig,
    default_model: &mut String,
    metrics: &mut crate::interactive::history::SessionMetrics,
    chosen_provider: Option<String>,
    chosen_model: Option<String>,
    chosen_scenario: Option<String>,
) {
    let prev_provider = profile.model.provider.clone();
    if let Some(prov) = chosen_provider.filter(|s| !s.trim().is_empty()) {
        profile.model.provider = prov;
        if profile.model.provider != prev_provider {
            profile.model.fallback_models.clear();
        }
    }
    if let Some(model) = chosen_model.filter(|s| !s.trim().is_empty()) {
        profile.model.default_model = model.clone();
        *default_model = model.clone();
        metrics.model = model.clone();
        for rb in profile.roles.values_mut() {
            if rb.model.is_some() {
                rb.model = Some(model.clone());
            }
        }
    } else if profile.model.provider != prev_provider
        && (profile.model.default_model.trim().is_empty()
            || profile.model.default_model
                == crate::interactive::onboarding::default_model_for_provider(&prev_provider)
            || profile.model.provider == "ollama")
    {
        let m = crate::interactive::onboarding::default_model_for_provider(&profile.model.provider)
            .to_owned();
        profile.model.default_model = m.clone();
        *default_model = m.clone();
        metrics.model = m.clone();
        for rb in profile.roles.values_mut() {
            if rb.model.is_some() {
                rb.model = Some(m.clone());
            }
        }
    }
    if let Some(scen) = chosen_scenario.filter(|s| !s.trim().is_empty()) {
        profile.scenario.id = scen.clone();
        metrics.profile_id = scen;
    }
}

pub(crate) fn resolve_effective_default_role(
    profile: &ProfileConfig,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> String {
    let default_role = &profile.scenario.default_role;
    if let Some(script) = mock_script
        && profile
            .roles
            .get(default_role)
            .is_none_or(|b| b.executor == ExecutorKindTag::Native)
        && !script.initial_has_role(default_role)
        && script.initial_has_role("worker")
    {
        "worker".to_owned()
    } else {
        default_role.clone()
    }
}

fn wrap_interactive_reasoning_guard(
    raw_llm: Arc<dyn qioqio_core::LlmProvider>,
    profile: &ProfileConfig,
    role_name: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
) -> Arc<dyn qioqio_core::LlmProvider> {
    if mock_script.is_some() {
        return raw_llm;
    }
    let guard_cfg =
        crate::wiring::model_override::effective_interactive_reasoning_guard_config_for_profile(
            profile,
        );
    if !guard_cfg.enabled {
        return raw_llm;
    }
    let mut guarded = qioqio_llm::ReasoningPhaseGuardProvider::new(raw_llm, guard_cfg);
    if let Some(trace) = llm_trace {
        guarded = guarded.with_salvage_sink(trace.salvage_sink(role_name.to_owned()));
    }
    Arc::new(guarded)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_role_executors_with_guards(
    profile: &ProfileConfig,
    default_role: &str,
    effective_default_role: &str,
    workspace_root: &Path,
    session_id: &SessionId,
    bb_path: &Path,
    bb_backend: BlackboardBackend,
    exe_path: Option<&Path>,
    engine_config: &EngineConfig,
    plugins: &Arc<PluginManager>,
    tool_registry: &Arc<StdRwLock<ToolRegistry>>,
    dispatcher: &Arc<dyn ToolDispatcher>,
    executor_registry: &Arc<ExecutorRegistry>,
    hitl: &Arc<dyn HitlApprover>,
    acp_runtime: &AcpLiveRuntime,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    role_llms: &mut BTreeMap<String, RoleLlmWithGuard>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    rate_limit_tracker: Option<&Arc<qioqio_llm::RateLimitTracker>>,
) -> Result<BTreeMap<String, Arc<dyn AgentExecutor>>> {
    let effective_cfg =
        crate::policy::telemetry::effective_engine_config_for_profile(profile, None);
    let engine_config = EngineConfig {
        compaction_token_threshold: engine_config
            .compaction_token_threshold
            .or(effective_cfg.compaction_token_threshold),
        ..engine_config.clone()
    };
    let mut active_roles: BTreeSet<String> = ["planner", "worker", "reviewer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    active_roles.insert(default_role.to_owned());
    active_roles.insert(effective_default_role.to_owned());

    let mut role_executors = BTreeMap::new();
    for role_name in active_roles {
        let binding = profile.roles.get(&role_name).cloned().unwrap_or_default();
        let exec: Arc<dyn AgentExecutor> = match binding.executor {
            ExecutorKindTag::Native => {
                let llm = if let Some((cached, _)) = role_llms.get(&role_name) {
                    Arc::clone(cached)
                } else {
                    let Ok((built, guard)) = build_llm_for_role_with_guard_and_tracker(
                        profile,
                        &role_name,
                        mock_script,
                        rate_limit_tracker.cloned(),
                    ) else {
                        continue;
                    };
                    let guarded = wrap_interactive_reasoning_guard(
                        built,
                        profile,
                        &role_name,
                        mock_script,
                        llm_trace,
                    );
                    let traced = crate::policy::TracingLlmProvider::wrap_optional(
                        guarded,
                        role_name.clone(),
                        llm_trace,
                    );
                    role_llms.insert(role_name.clone(), (Arc::clone(&traced), guard));
                    traced
                };
                let cfg = NativeExecutorConfig::new(format!("native-{role_name}"))
                    .with_supported_roles(vec![role_name.clone()])
                    .with_engine_config(engine_config.clone());
                Arc::new(NativeExecutor::with_dispatcher(
                    cfg,
                    llm,
                    Arc::clone(plugins),
                    Arc::clone(tool_registry),
                    Some(Arc::clone(dispatcher)),
                ))
            }
            ExecutorKindTag::Acp => build_acp_executor_with_runtime(
                &role_name,
                &binding,
                profile,
                workspace_root,
                session_id.clone(),
                Arc::clone(hitl),
                exe_path,
                bb_backend,
                bb_path,
                acp_runtime.clone(),
            )?,
            ExecutorKindTag::GenericCli => {
                build_generic_cli_executor(&role_name, &binding, exe_path)?
            }
        };
        let _ = executor_registry.register(Arc::clone(&exec));
        role_executors.insert(role_name, exec);
    }
    Ok(role_executors)
}

async fn forward_hitl_reply<T: Send + 'static>(
    ui_rx: oneshot::Receiver<T>,
    mut orig_reply: oneshot::Sender<T>,
) {
    tokio::select! {
        biased;
        res = ui_rx => if let Ok(resp) = res { let _ = orig_reply.send(resp); },
        _ = orig_reply.closed() => {}
    }
}

pub(crate) async fn hitl_proxy_loop(
    mut internal_rx: mpsc::Receiver<HitlUiRequest>,
    ui_tx: mpsc::Sender<HitlUiRequest>,
    hitl_state_tx: mpsc::UnboundedSender<bool>,
) {
    while let Some(req) = internal_rx.recv().await {
        let _ = hitl_state_tx.send(true);
        match req {
            HitlUiRequest::Approve { request, reply } => {
                let (tx, rx) = oneshot::channel();
                if ui_tx
                    .send(HitlUiRequest::Approve { request, reply: tx })
                    .await
                    .is_ok()
                {
                    forward_hitl_reply(rx, reply).await;
                }
            }
            HitlUiRequest::AskUser { request, reply } => {
                let (tx, rx) = oneshot::channel();
                if ui_tx
                    .send(HitlUiRequest::AskUser { request, reply: tx })
                    .await
                    .is_ok()
                {
                    forward_hitl_reply(rx, reply).await;
                }
            }
        }
        let _ = hitl_state_tx.send(false);
    }
}

pub(crate) struct TurnRuntime {
    pub profile: ProfileConfig,
    pub effective_default_role: String,
    pub base_ctx: ExecutionContext,
    pub enriching_session: Arc<EventEnrichingSession>,
    pub role_executors: BTreeMap<String, Arc<dyn AgentExecutor>>,
    pub role_llms: BTreeMap<String, RoleLlmWithGuard>,
    pub merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    pub mock_script: Option<Arc<ScriptedMockLlm>>,
    pub plan_mode_active: bool,
    pub untrusted_repo: bool,
    pub explicit_untrusted_repo: bool,
    pub orchestrator: Option<Arc<MultiAgentOrchestratorPlugin>>,
    pub active_roster: Option<TeamRosterPreset>,
    pub llm_trace: Arc<crate::policy::LlmTraceSink>,
    pub hitl: Arc<dyn HitlApprover>,
    pub safety_guard: Option<Arc<SafetyGuardPlugin>>,
    /// When `true` (non-fail-closed interactive sessions), soft execution limits (`BudgetExceeded`,
    /// `MaxStopRetriesExceeded`, and non-user-denied `HookBlocked`) pause and ask the operator via
    /// HITL before stopping.
    pub interactive_limit_gate: bool,
    /// Optional anchor metadata propagated onto persisted `EventPayload::UserInput` records
    /// (`client_msg_id`, `room_feed_seq`, `request_id`).
    pub turn_metadata: BTreeMap<String, serde_json::Value>,
    /// When `true`, forces a persistent external ACP worker to open a fresh `session/new`
    /// carrying the post-rollback `history_snapshot` instead of reusing stale remote state.
    pub acp_force_new_session: bool,
}

pub(crate) fn build_turn_task(
    rt: &TurnRuntime,
    role: &str,
    prompt: String,
    is_followup: bool,
    is_external: bool,
    history: &[ChatMessage],
) -> AgentTask {
    let raw_prompt = prompt.clone();
    let effective_prompt = if is_external && !history.is_empty() {
        format_external_history_prompt(history, &prompt)
    } else {
        prompt
    };
    let mut task = make_agent_task(&rt.profile, role, effective_prompt.clone(), None, false);
    for (k, v) in qioqio_core::extract_user_input_anchor_metadata(&rt.turn_metadata) {
        task.metadata.insert(k, v);
    }
    if is_external {
        task.metadata
            .insert("raw_user_prompt".to_owned(), json!(raw_prompt));
        if rt.acp_force_new_session {
            task.metadata
                .insert("acp_force_new_session".to_owned(), json!(true));
        }
    }
    if !is_external && !history.is_empty()
        && let Ok(serialized) = serde_json::to_value(history)
    {
        task.metadata.insert(
            qioqio_adapters::INITIAL_MESSAGES_METADATA_KEY.to_owned(),
            serialized,
        );
    }
    if is_followup {
        let mut followup = FollowUpTask::new(effective_prompt);
        followup.assigned_role = Some(role.to_owned());
        task.metadata
            .insert("followup_task_id".to_owned(), json!(followup.id.to_string()));
    }
    if rt.plan_mode_active {
        task.metadata
            .insert("skip_stop_verify".to_owned(), json!(true));
    }
    if rt.untrusted_repo {
        task.metadata.insert("untrusted_repo".to_owned(), json!(true));
    }
    if rt.explicit_untrusted_repo {
        task.metadata
            .insert("explicit_untrusted_repo".to_owned(), json!(true));
    }
    task
}

fn build_native_role_executor(rt: &TurnRuntime, role: &str) -> Result<Arc<dyn AgentExecutor>> {
    if let Some(exec) = rt.role_executors.get(role) {
        return Ok(Arc::clone(exec));
    }
    let binding = rt.profile.roles.get(role).cloned().unwrap_or_default();
    if binding.executor == ExecutorKindTag::Native {
        let llm = if let Some((cached, _)) = rt.role_llms.get(role) {
            Arc::clone(cached)
        } else {
            let raw = build_llm_for_role(&rt.profile, role, rt.mock_script.as_ref())?;
            let guarded = wrap_interactive_reasoning_guard(
                raw,
                &rt.profile,
                role,
                rt.mock_script.as_ref(),
                Some(&rt.llm_trace),
            );
            crate::policy::TracingLlmProvider::wrap(
                guarded,
                role.to_owned(),
                Arc::clone(&rt.llm_trace),
            )
        };
        if let (Some(plugins), Some(tool_registry)) =
            (&rt.base_ctx.plugin_manager, &rt.base_ctx.tool_registry)
        {
            let engine_config =
                crate::policy::telemetry::effective_engine_config_for_profile(&rt.profile, None);
            let dispatcher: Arc<dyn ToolDispatcher> = Arc::new(
                crate::policy::SafetyObservingDispatcher::new(
                    Arc::new(qioqio_tools::ToolScheduler::new()),
                    Arc::clone(&rt.base_ctx.session),
                ),
            );
            let cfg = NativeExecutorConfig::new(format!("native-{role}"))
                .with_supported_roles(vec![role.to_owned()])
                .with_engine_config(engine_config);
            return Ok(Arc::new(NativeExecutor::with_dispatcher(
                cfg,
                llm,
                Arc::clone(plugins),
                Arc::clone(tool_registry),
                Some(dispatcher),
            )));
        }
    }
    bail!("no executor configured for role '{role}'")
}

async fn resolve_or_build_role_executor(
    rt: &TurnRuntime,
    role: &str,
) -> Result<Arc<dyn AgentExecutor>> {
    build_native_role_executor(rt, role)
}

async fn run_single_role_turn(
    rt: &TurnRuntime,
    role: &str,
    prompt: String,
    is_followup: bool,
    history_snapshot: &[ChatMessage],
) -> Result<AgentRunOutcome> {
    let exec = resolve_or_build_role_executor(rt, role).await?;
    rt.enriching_session.set_current_role(role);
    let mut ctx = rt.base_ctx.clone();
    ctx.agent_id = AgentId::from_string(role.to_owned());
    let ext = is_external_executor(exec.as_ref());
    let raw_prompt = prompt.clone();
    let task = build_turn_task(rt, role, prompt, is_followup, ext, history_snapshot);
    if ext {
        if !raw_prompt.trim().is_empty() {
            let user_meta = qioqio_core::extract_user_input_anchor_metadata(&rt.turn_metadata);
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    exec.kind(),
                    EventPayload::UserInput {
                        content: raw_prompt,
                        metadata: user_meta,
                    },
                ))
                .await?;
        }
        execute_external_with_guards(
            &rt.profile,
            exec.as_ref(),
            task,
            &ctx,
            rt.merge_queue.as_ref(),
            false,
        )
        .await
    } else {
        run_native_turn_with_limit_gate(rt, &exec, role, task, &ctx).await
    }
}

pub(crate) async fn execute_turn_once(
    rt: &TurnRuntime,
    prompt: String,
    is_followup: bool,
    history_snapshot: &[ChatMessage],
) -> Result<AgentRunOutcome> {
    let silent_progress = ProgressReporter::new_stderr(false, 0);
    let ensure_role_executor = |role: &str| -> Result<Arc<dyn AgentExecutor>> {
        build_native_role_executor(rt, role)
    };
    let has_external_role = ["planner", "worker", "reviewer"]
        .into_iter()
        .chain(std::iter::once(rt.effective_default_role.as_str()))
        .any(|r| {
            rt.profile
                .roles
                .get(r)
                .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        });
    let has_pw_mock = rt.mock_script.as_ref().is_some_and(|s| {
        s.has_unconsumed_role("planner") && s.has_unconsumed_role("worker")
    });

    if rt.plan_mode_active {
        return run_single_role_turn(
            rt,
            &rt.effective_default_role,
            prompt,
            is_followup,
            history_snapshot,
        )
        .await;
    }

    if let (Some(preset), Some(m11)) = (rt.active_roster, &rt.orchestrator) {
        let should_run_roster = preset == TeamRosterPreset::CtfStrike
            || rt.mock_script.is_none()
            || has_pw_mock;
        if should_run_roster {
            let req = RosterExecutionRequest {
                preset,
                goal: prompt.clone(),
                target_files: Vec::new(),
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: rt
                    .profile
                    .plugins
                    .config
                    .m07_deterministic_verifier
                    .poc_replay_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|cmd| qioqio_plugins::m07_deterministic_verifier::VerifierCommand::new(
                        "ctf_poc",
                        "sh",
                        vec!["-c".to_owned(), cmd.to_owned()],
                    )),
            };
            match m11.run_roster(req, &rt.base_ctx).await {
                Ok(res) => {
                    let steps = res
                        .worker_outcomes
                        .iter()
                        .map(|w| w.outcome.steps)
                        .sum::<usize>()
                        .max(1);
                    let verified = res.verified_deliverable.is_some()
                        || res.worker_outcomes.iter().any(|w| w.outcome.verified);
                    let agent_id = AgentId::from_string(rt.effective_default_role.clone());
                    let model = rt.profile.model.default_model.clone();
                    let ev_head = rt
                        .base_ctx
                        .session
                        .append_event(EventEnvelope::new(
                            None,
                            agent_id.clone(),
                            ExecutorKind::Native,
                            EventPayload::ModelResponse {
                                model,
                                content: res.final_summary.clone(),
                                reasoning_content: None,
                                tool_calls: Vec::new(),
                                usage: res.total_usage,
                                finish_reason: FinishReason::Stop,
                                opaque_state: None,
                            },
                        ))
                        .await
                        .ok();
                    return Ok(AgentRunOutcome {
                        task_id: TaskId::new(),
                        agent_id,
                        executor_kind: ExecutorKind::Native,
                        final_output: res.final_summary,
                        steps,
                        usage: res.total_usage,
                        head_event_id: ev_head.or_else(|| {
                            res.worker_outcomes
                                .iter()
                                .rev()
                                .find_map(|w| w.outcome.head_event_id.clone())
                        }),
                        verified,
                        termination: RunTermination::Completed,
                    });
                }
                Err(err) => {
                    if rt.mock_script.is_none() {
                        return Err(err.into());
                    }
                }
            }
        }
    }

    let mut outcome = match rt.profile.scenario.topology {
        TopologyKind::Single => {
            run_single_role_turn(
                rt,
                &rt.effective_default_role,
                prompt,
                is_followup,
                history_snapshot,
            )
            .await?
        }
        TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm => {
            if has_external_role
                && !crate::wiring::driver_session::should_run_external_default_role_directly(
                    &rt.profile,
                    &rt.effective_default_role,
                    rt.mock_script.as_ref(),
                )
            {
                run_hybrid_orchestration(
                    &rt.profile,
                    &prompt,
                    &rt.role_executors,
                    &ensure_role_executor,
                    &rt.enriching_session,
                    &silent_progress,
                    &rt.base_ctx,
                    rt.merge_queue.as_ref(),
                    rt.mock_script.as_ref(),
                    Some(&rt.llm_trace),
                )
                .await?
            } else if has_pw_mock {
                let mut total_usage = TokenUsage::default();
                let planner = ensure_role_executor("planner")?;
                rt.enriching_session.set_current_role("planner");
                let mut p_ctx = rt.base_ctx.clone();
                p_ctx.agent_id = AgentId::from_string("planner");
                let mut p_task = make_agent_task(
                    &rt.profile,
                    "planner",
                    prompt.clone(),
                    Some("plan"),
                    true,
                );
                p_task
                    .metadata
                    .insert("skip_stop_verify".to_owned(), json!(true));
                if rt.untrusted_repo {
                    p_task
                        .metadata
                        .insert("untrusted_repo".to_owned(), json!(true));
                }
                let p_out = planner.execute(p_task, &p_ctx).await?;
                total_usage.accumulate(&p_out.usage);
                if !p_out.verified {
                    return Ok(p_out);
                }

                let worker = ensure_role_executor("worker")?;
                rt.enriching_session.set_current_role("worker");
                let mut w_ctx = rt.base_ctx.clone();
                w_ctx.agent_id = AgentId::from_string("worker");
                let w_prompt = if p_out.final_output.is_empty() {
                    prompt
                } else {
                    format!("{prompt}\n\nPlan:\n{}", p_out.final_output)
                };
                let w_task = build_turn_task(
                    rt,
                    "worker",
                    w_prompt,
                    is_followup,
                    false,
                    history_snapshot,
                );
                let mut w_out = worker.execute(w_task, &w_ctx).await?;
                total_usage.accumulate(&w_out.usage);
                w_out.steps = p_out.steps.saturating_add(w_out.steps);
                w_out.usage = total_usage;
                w_out
            } else {
                run_single_role_turn(
                    rt,
                    &rt.effective_default_role,
                    prompt,
                    is_followup,
                    history_snapshot,
                )
                .await?
            }
        }
        TopologyKind::GroupDebate => {
            if has_external_role {
                run_hybrid_orchestration(
                    &rt.profile,
                    &prompt,
                    &rt.role_executors,
                    &ensure_role_executor,
                    &rt.enriching_session,
                    &silent_progress,
                    &rt.base_ctx,
                    rt.merge_queue.as_ref(),
                    rt.mock_script.as_ref(),
                    Some(&rt.llm_trace),
                )
                .await?
            } else if has_pw_mock
                || (rt.mock_script.is_none()
                    && (rt.role_executors.len() >= 2
                        || build_llm_for_role(&rt.profile, &rt.effective_default_role, None)
                            .is_ok()))
            {
                run_coordinated_group_debate(
                    &rt.profile,
                    &prompt,
                    &rt.role_executors,
                    &ensure_role_executor,
                    &rt.enriching_session,
                    &silent_progress,
                    &rt.base_ctx,
                    rt.mock_script.as_ref(),
                    Some(&rt.llm_trace),
                )
                .await?
            } else {
                run_single_role_turn(
                    rt,
                    &rt.effective_default_role,
                    prompt,
                    is_followup,
                    history_snapshot,
                )
                .await?
            }
        }
    };
    crate::wiring::exec_run::reconcile_final_stop_verification(
        rt.base_ctx.event_log.as_ref(),
        rt.base_ctx.session.as_ref(),
        &mut outcome,
    )
    .await;
    Ok(outcome)
}
