use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use qioqio_adapters::{NativeExecutor, NativeExecutorConfig};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore, ChatMessage, CoreError,
    CoreResult, DefaultSessionState, EngineConfig, EventEnvelope, EventLog, EventPayload,
    ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask, HarnessEngine,
    HarnessPlugin, JsonlTreeEventLog, LlmProvider, LlmRequest, LlmResponse, PluginContext,
    PluginManager, SessionId, SessionState, SteeringMessage, TokenUsage, ToolDispatcher,
    ToolRegistry, WorktreeMergeQueue,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{BlackboardBackend, ProfileConfig, TopologyKind};
use qioqio_tools::ToolScheduler;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

use crate::commands::ChatArgs;
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, compute_lineage_metrics,
    event_to_transcript_entry, format_external_history_prompt, resolve_session_paths,
    restore_session_from_log, rollback_session_tree, sync_history_after_turn,
    validate_event_log_integrity,
};
pub use crate::interactive::history::{RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind};
use crate::interactive::hitl::{ChannelHitlApprover, HitlUiRequest};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_readonly_slash, parse_slash_command};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    EventEnrichingSession, RubricNormalizingLlm, SafetyObservingDispatcher,
    collect_workspace_env_secrets, ensure_qioqio_git_excluded,
};
use crate::progress::ProgressReporter;
use crate::wiring::{
    assemble_plugins_and_tools, build_acp_executor, build_generic_cli_executor,
    build_llm_for_role, build_m06_sandbox_config, build_sandbox_provider, effective_model_for_role,
    execute_external_with_guards, is_external_executor, is_offline_env, make_agent_task,
    open_blackboard_store, run_coordinated_group_debate, run_hybrid_orchestration,
};

#[derive(Clone, Debug)]
pub struct ControllerConfig {
    pub profile: ProfileConfig,
    pub workdir: PathBuf,
    pub session_dir: Option<PathBuf>,
    pub resume: Option<PathBuf>,
    pub initial_prompt: Option<String>,
    pub mock_script: Option<PathBuf>,
    pub run_stop_without_writes: bool,
}

impl ControllerConfig {
    pub fn from_chat_args(args: &ChatArgs, profile: ProfileConfig) -> Self {
        Self {
            profile, workdir: args.workdir.clone(), session_dir: args.session_dir.clone(),
            resume: args.resume.clone(), initial_prompt: args.prompt.clone(), mock_script: args.mock_script.clone(),
            run_stop_without_writes: true,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ControllerCommand { SubmitInput(String), CancelTurn, Shutdown }

#[derive(Clone, Debug)]
pub enum ControllerEvent {
    StatusChanged(RunUiState),
    TranscriptAdded(TranscriptEntry),
    EventObserved(EventEnvelope),
    MetricsUpdated(SessionMetrics),
    HistoryReplaced(Vec<TranscriptEntry>),
    SystemNotice(String),
    ErrorNotice(String),
    ShutdownComplete,
}

enum ActorMessage {
    Command(ControllerCommand),
    Slash { cmd: SlashCommand, reply: oneshot::Sender<Result<SlashOutcome>> },
}

struct CompactPlaceholderLlm;

#[async_trait]
impl LlmProvider for CompactPlaceholderLlm {
    fn provider_id(&self) -> &str { "compact-placeholder" }
    async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
        Err(CoreError::InvalidState("compact placeholder LLM cannot execute model turns".to_owned()))
    }
}

/// Shared UI-agnostic controller handle driving multi-turn interactive `chat` sessions.
#[derive(Clone)]
pub struct InteractiveSessionController {
    actor_tx: mpsc::UnboundedSender<ActorMessage>,
    shutdown_rx: watch::Receiver<bool>,
    session_id: SessionId,
    session_dir: PathBuf,
    log_path: PathBuf,
    bb_path: PathBuf,
    event_log: Arc<dyn EventLog>,
    blackboard: Arc<dyn BlackboardStore>,
    session: Arc<dyn SessionState>,
    history_plugin: Arc<InteractiveHistoryPlugin>,
    persistent_sandbox: Arc<PersistentSandboxPlugin>,
    metrics_snapshot: Arc<StdRwLock<SessionMetrics>>,
}

impl InteractiveSessionController {
    pub async fn spawn(
        config: ControllerConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControllerEvent>, mpsc::Receiver<HitlUiRequest>)> {
        if !config.workdir.exists() || !config.workdir.is_dir() {
            bail!("chat workdir '{}' does not exist or is not a directory", config.workdir.display());
        }
        let workspace_root = std::fs::canonicalize(&config.workdir).unwrap_or_else(|_| config.workdir.clone());
        ensure_qioqio_git_excluded(&workspace_root);

        let profile = config.profile;
        let bb_backend = profile.plugins.config.m04_state_blackboard.backend;
        let session_id = SessionId::new();
        let (session_dir, log_path, bb_path, is_resumed) = resolve_session_paths(
            &workspace_root, &session_id, config.session_dir.as_deref(), config.resume.as_deref(), bb_backend,
        )?;

        let event_log: Arc<dyn EventLog> = Arc::new(JsonlTreeEventLog::open(&log_path)?);
        if is_resumed {
            validate_event_log_integrity(event_log.as_ref(), &log_path).await?;
        }
        let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            session_id.clone(), Arc::clone(&event_log),
            profile.safety.budget.to_budget_limits(), profile.safety.pinned_constraints.clone(),
        ));
        let mock_script = config.mock_script.as_ref().map(|p| ScriptedMockLlm::from_file(p)).transpose()?;
        let default_role = profile.scenario.default_role.clone();
        let effective_default_role = resolve_effective_default_role(&profile, mock_script.as_ref());
        let default_model = effective_model_for_role(&profile, &effective_default_role)
            .unwrap_or_else(|| profile.model.default_model.clone());

        let (initial_history, initial_transcript, initial_metrics, initial_turn_index) = if is_resumed {
            let r = restore_session_from_log(
                event_log.as_ref(), base_session.as_ref(), &profile.scenario.id, &effective_default_role, &default_model,
            ).await?;
            (r.active_history, r.transcript, r.metrics, usize::from(r.head_event_id.is_some()))
        } else {
            let m = SessionMetrics {
                profile_id: profile.scenario.id.clone(), role: effective_default_role.clone(),
                model: default_model.clone(), ..SessionMetrics::default()
            };
            (Vec::new(), Vec::new(), m, 0usize)
        };

        let workspace_secrets = if profile.plugins.effective_enabled().iter().any(|id| id == "m10_safety_guard")
            && profile.plugins.config.m10_safety_guard.redact_secrets_in_output
        {
            collect_workspace_env_secrets(&workspace_root)
        } else {
            Vec::new()
        };

        let (obs_tx, obs_rx) = mpsc::unbounded_channel();
        let enriching_session = Arc::new(
            EventEnrichingSession::new(base_session, &profile, &effective_default_role, workspace_secrets.clone())
                .with_event_observer(obs_tx),
        );
        let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;
        let blackboard = open_blackboard_store(bb_backend, &bb_path)?;
        let (sandbox_provider, merge_queue) = build_sandbox_provider(&profile);
        let executor_registry = Arc::new(ExecutorRegistry::new());
        let exe_path = std::env::current_exe().ok();

        let (internal_hitl_tx, internal_hitl_rx) = mpsc::channel(16);
        let (ui_hitl_tx, ui_hitl_rx) = mpsc::channel(16);
        let hitl: Arc<dyn HitlApprover> = Arc::new(ChannelHitlApprover::new(internal_hitl_tx));
        let persistent_sandbox = Arc::new(PersistentSandboxPlugin::new(
            build_m06_sandbox_config(&profile, &workspace_root, false), sandbox_provider.clone(), merge_queue.clone(),
        ));
        let history_plugin = Arc::new(InteractiveHistoryPlugin::new(initial_history));
        let reviewer_llm = (mock_script.is_some() || !is_offline_env())
            .then(|| build_llm_for_role(&profile, "reviewer", mock_script.as_ref()).ok().map(|p| Arc::new(RubricNormalizingLlm::new(p)) as Arc<dyn LlmProvider>))
            .flatten();

        let (plugins, tool_registry) = assemble_plugins_and_tools(
            &profile, &workspace_root, Arc::clone(&session), Arc::clone(&blackboard),
            sandbox_provider.clone(), merge_queue.clone(), Arc::clone(&executor_registry),
            mock_script.as_ref(), reviewer_llm, workspace_secrets, Arc::clone(&hitl),
            false, config.run_stop_without_writes, Some(Arc::clone(&persistent_sandbox) as Arc<dyn HarnessPlugin>),
        )?;
        plugins.mount(
            Arc::clone(&history_plugin) as Arc<dyn HarnessPlugin>,
            &mut *tool_registry.write().map_err(|_| anyhow!("tool registry lock poisoned"))?,
        )?;

        let m05 = &profile.plugins.config.m05_context_hygiene;
        let engine_config = EngineConfig {
            compaction_message_threshold: m05.compaction_message_threshold,
            compaction_keep_recent: m05.compaction_keep_recent,
            compaction_target_tokens: m05.compaction_target_tokens,
        };
        let dispatcher: Arc<dyn ToolDispatcher> = Arc::new(SafetyObservingDispatcher::new(Arc::new(ToolScheduler::new()), Arc::clone(&session)));
        let role_executors = build_role_executors(
            &profile, &default_role, &effective_default_role, &workspace_root, &session_id,
            &bb_path, bb_backend, exe_path.as_deref(), &engine_config, &plugins, &tool_registry,
            &dispatcher, &executor_registry, &hitl, mock_script.as_ref(),
        )?;
        if !role_executors.contains_key(&effective_default_role) {
            let _ = build_llm_for_role(&profile, &effective_default_role, mock_script.as_ref())?;
            bail!("no executor configured for role '{effective_default_role}'");
        }
        let compact_llm = build_llm_for_role(&profile, &effective_default_role, mock_script.as_ref())
            .unwrap_or_else(|_| Arc::new(CompactPlaceholderLlm));
        let compact_engine = Arc::new(HarnessEngine::new(compact_llm, Arc::clone(&plugins), Arc::clone(&tool_registry), dispatcher).with_config(engine_config));

        let mut base_env = BTreeMap::new();
        if let Some(exe) = &exe_path { base_env.insert("QIOQIO_HARNESS_BIN".to_owned(), exe.display().to_string()); }
        base_env.insert("QIOQIO_BLACKBOARD_PATH".to_owned(), bb_path.display().to_string());
        let base_ctx = ExecutionContext {
            session_id: session_id.clone(), agent_id: AgentId::from_string(effective_default_role.clone()),
            workspace_root: workspace_root.clone(), work_dir: workspace_root, session: Arc::clone(&session),
            event_log: Arc::clone(&event_log), blackboard: Arc::clone(&blackboard), sandbox: sandbox_provider,
            sandbox_handle: None, plugin_manager: Some(plugins), tool_registry: Some(tool_registry),
            blackboard_path: Some(bb_path.clone()), env: base_env, cancel_rx: None,
        };

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (actor_tx, actor_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (hitl_state_tx, hitl_state_rx) = mpsc::unbounded_channel();
        let metrics_snapshot = Arc::new(StdRwLock::new(initial_metrics.clone()));
        let _ = event_tx.send(ControllerEvent::MetricsUpdated(initial_metrics.clone()));
        if !initial_transcript.is_empty() { let _ = event_tx.send(ControllerEvent::HistoryReplaced(initial_transcript)); }

        tokio::spawn(hitl_proxy_loop(internal_hitl_rx, ui_hitl_tx, hitl_state_tx));
        tokio::spawn(run_actor(
            ActorState {
                profile, effective_default_role, default_model, base_ctx, enriching_session,
                history_plugin: Arc::clone(&history_plugin), persistent_sandbox: Arc::clone(&persistent_sandbox),
                compact_engine, role_executors, merge_queue, mock_script, metrics: initial_metrics,
                metrics_snapshot: Arc::clone(&metrics_snapshot), turn_index: initial_turn_index,
                event_tx, shutdown_tx,
            },
            actor_rx, obs_rx, hitl_state_rx,
        ));

        let handle = Self {
            actor_tx, shutdown_rx, session_id, session_dir, log_path, bb_path,
            event_log, blackboard, session, history_plugin, persistent_sandbox, metrics_snapshot,
        };
        if let Some(prompt) = config.initial_prompt && !prompt.trim().is_empty() {
            handle.submit_input(prompt).await?;
        }
        Ok((handle, event_rx, ui_hitl_rx))
    }

    pub fn send(&self, cmd: ControllerCommand) -> Result<()> {
        self.actor_tx.send(ActorMessage::Command(cmd)).map_err(|_| anyhow!("controller already shut down"))
    }
    pub async fn submit_input(&self, input: impl Into<String>) -> Result<()> { self.send(ControllerCommand::SubmitInput(input.into())) }
    pub async fn cancel_turn(&self) -> Result<()> { self.send(ControllerCommand::CancelTurn) }

    pub async fn shutdown(&self) -> Result<()> {
        let mut rx = self.shutdown_rx.clone();
        if *rx.borrow() { return Ok(()); }
        let _ = self.actor_tx.send(ActorMessage::Command(ControllerCommand::Shutdown));
        while !*rx.borrow() {
            if rx.changed().await.is_err() { break; }
        }
        Ok(())
    }

    pub async fn execute_slash(&self, cmd: SlashCommand) -> Result<SlashOutcome> {
        let (reply, rx) = oneshot::channel();
        self.actor_tx.send(ActorMessage::Slash { cmd, reply }).map_err(|_| anyhow!("controller already shut down"))?;
        rx.await.map_err(|_| anyhow!("controller dropped slash reply"))?
    }

    pub fn session_id(&self) -> &SessionId { &self.session_id }
    pub fn session_dir(&self) -> &Path { &self.session_dir }
    pub fn log_path(&self) -> &Path { &self.log_path }
    pub fn bb_path(&self) -> &Path { &self.bb_path }
    pub fn event_log(&self) -> &Arc<dyn EventLog> { &self.event_log }
    pub fn blackboard(&self) -> &Arc<dyn BlackboardStore> { &self.blackboard }
    pub fn session(&self) -> &Arc<dyn SessionState> { &self.session }
    pub fn history_plugin(&self) -> &Arc<InteractiveHistoryPlugin> { &self.history_plugin }
    pub fn persistent_sandbox(&self) -> &Arc<PersistentSandboxPlugin> { &self.persistent_sandbox }
    pub fn metrics_snapshot(&self) -> SessionMetrics {
        self.metrics_snapshot.read().map(|g| g.clone()).unwrap_or_default()
    }
    pub async fn active_history_snapshot(&self) -> Vec<ChatMessage> {
        self.history_plugin.history_handle().read().await.clone()
    }
}

fn resolve_effective_default_role(profile: &ProfileConfig, mock_script: Option<&Arc<ScriptedMockLlm>>) -> String {
    let default_role = &profile.scenario.default_role;
    if let Some(script) = mock_script
        && profile.roles.get(default_role).is_none_or(|b| b.executor == ExecutorKindTag::Native)
        && !script.initial_has_role(default_role)
        && script.initial_has_role("worker")
    {
        "worker".to_owned()
    } else {
        default_role.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_role_executors(
    profile: &ProfileConfig, default_role: &str, effective_default_role: &str, workspace_root: &Path,
    session_id: &SessionId, bb_path: &Path, bb_backend: BlackboardBackend, exe_path: Option<&Path>,
    engine_config: &EngineConfig, plugins: &Arc<PluginManager>, tool_registry: &Arc<StdRwLock<ToolRegistry>>,
    dispatcher: &Arc<dyn ToolDispatcher>, executor_registry: &Arc<ExecutorRegistry>,
    hitl: &Arc<dyn HitlApprover>, mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<BTreeMap<String, Arc<dyn AgentExecutor>>> {
    let mut active_roles: BTreeSet<String> = ["planner", "worker", "reviewer"].into_iter().map(str::to_owned).collect();
    active_roles.insert(default_role.to_owned());
    active_roles.insert(effective_default_role.to_owned());

    let mut role_executors = BTreeMap::new();
    for role_name in active_roles {
        let binding = profile.roles.get(&role_name).cloned().unwrap_or_default();
        let exec: Arc<dyn AgentExecutor> = match binding.executor {
            ExecutorKindTag::Native => {
                let Ok(llm) = build_llm_for_role(profile, &role_name, mock_script) else { continue; };
                let cfg = NativeExecutorConfig::new(format!("native-{role_name}"))
                    .with_supported_roles(vec![role_name.clone()])
                    .with_engine_config(engine_config.clone());
                Arc::new(NativeExecutor::with_dispatcher(cfg, llm, Arc::clone(plugins), Arc::clone(tool_registry), Some(Arc::clone(dispatcher))))
            }
            ExecutorKindTag::Acp => build_acp_executor(
                &role_name, &binding, profile, workspace_root, session_id.clone(),
                Arc::clone(hitl), exe_path, bb_backend, bb_path,
            )?,
            ExecutorKindTag::GenericCli => build_generic_cli_executor(&role_name, &binding, exe_path)?,
        };
        let _ = executor_registry.register(Arc::clone(&exec));
        role_executors.insert(role_name, exec);
    }
    Ok(role_executors)
}

async fn forward_hitl_reply<T: Send + 'static>(ui_rx: oneshot::Receiver<T>, mut orig_reply: oneshot::Sender<T>) {
    tokio::select! {
        biased;
        res = ui_rx => if let Ok(resp) = res { let _ = orig_reply.send(resp); },
        _ = orig_reply.closed() => {}
    }
}

async fn hitl_proxy_loop(mut internal_rx: mpsc::Receiver<HitlUiRequest>, ui_tx: mpsc::Sender<HitlUiRequest>, hitl_state_tx: mpsc::UnboundedSender<bool>) {
    while let Some(req) = internal_rx.recv().await {
        let _ = hitl_state_tx.send(true);
        match req {
            HitlUiRequest::Approve { request, reply } => {
                let (tx, rx) = oneshot::channel();
                if ui_tx.send(HitlUiRequest::Approve { request, reply: tx }).await.is_ok() { forward_hitl_reply(rx, reply).await; }
            }
            HitlUiRequest::AskUser { request, reply } => {
                let (tx, rx) = oneshot::channel();
                if ui_tx.send(HitlUiRequest::AskUser { request, reply: tx }).await.is_ok() { forward_hitl_reply(rx, reply).await; }
            }
        }
        let _ = hitl_state_tx.send(false);
    }
}

struct ActiveTurn {
    cancel_tx: watch::Sender<bool>,
    done_rx: oneshot::Receiver<Result<AgentRunOutcome>>,
}

struct ActorState {
    profile: ProfileConfig,
    effective_default_role: String,
    default_model: String,
    base_ctx: ExecutionContext,
    enriching_session: Arc<EventEnrichingSession>,
    history_plugin: Arc<InteractiveHistoryPlugin>,
    persistent_sandbox: Arc<PersistentSandboxPlugin>,
    compact_engine: Arc<HarnessEngine>,
    role_executors: BTreeMap<String, Arc<dyn AgentExecutor>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    mock_script: Option<Arc<ScriptedMockLlm>>,
    metrics: SessionMetrics,
    metrics_snapshot: Arc<StdRwLock<SessionMetrics>>,
    turn_index: usize,
    event_tx: mpsc::UnboundedSender<ControllerEvent>,
    shutdown_tx: watch::Sender<bool>,
}

impl ActorState {
    fn emit(&self, ev: ControllerEvent) { let _ = self.event_tx.send(ev); }

    fn sync_metrics_snapshot(&self) {
        if let Ok(mut guard) = self.metrics_snapshot.write() { *guard = self.metrics.clone(); }
    }

    fn handle_observed_event(&mut self, env: EventEnvelope) {
        self.metrics.head_event_id = Some(env.id.as_str().to_owned());
        let mut metrics_changed = false;
        match &env.payload {
            EventPayload::ModelRequest { model, .. } if !model.trim().is_empty() => {
                self.metrics.model = model.clone();
                metrics_changed = true;
            }
            EventPayload::ModelResponse { model, usage, .. } => {
                self.metrics.step_count = self.metrics.step_count.saturating_add(1);
                self.metrics.usage.accumulate(usage);
                self.metrics.cache_hit_rate = if self.metrics.usage.input_tokens == 0 { 0.0 }
                    else { self.metrics.usage.cached_tokens as f64 / self.metrics.usage.input_tokens as f64 };
                if !model.trim().is_empty() { self.metrics.model = model.clone(); }
                metrics_changed = true;
            }
            _ => {}
        }
        self.sync_metrics_snapshot();
        self.emit(ControllerEvent::EventObserved(env.clone()));
        if let Some(entry) = event_to_transcript_entry(&env) { self.emit(ControllerEvent::TranscriptAdded(entry)); }
        if metrics_changed { self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone())); }
    }

    fn drain_observed(&mut self, obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>) {
        while let Ok(env) = obs_rx.try_recv() { self.handle_observed_event(env); }
    }

    async fn run_compact(&mut self) -> Result<String> {
        let history_handle = self.history_plugin.history_handle();
        let mut msgs = history_handle.read().await.clone();
        if msgs.is_empty() { return Ok("Nothing to compact (active history is empty).".to_owned()); }
        let before_len = msgs.len();
        let head_before = self.base_ctx.event_log.head().await?;
        let sandbox_handle = self.persistent_sandbox.current_handle(&self.base_ctx.session_id).await;
        let work_dir = sandbox_handle.as_ref().map(|h| h.work_dir.clone()).unwrap_or_else(|| self.base_ctx.work_dir.clone());
        let plugin_ctx = PluginContext {
            session_id: self.base_ctx.session_id.clone(),
            agent_id: AgentId::from_string(self.effective_default_role.clone()),
            executor_kind: ExecutorKind::Native, workspace_root: self.base_ctx.workspace_root.clone(), work_dir,
            session: Arc::clone(&self.base_ctx.session), event_log: Arc::clone(&self.base_ctx.event_log),
            blackboard: Arc::clone(&self.base_ctx.blackboard), sandbox: self.base_ctx.sandbox.clone(),
            sandbox_handle, metadata: BTreeMap::new(),
        };
        self.compact_engine.compact_messages(&plugin_ctx, self.base_ctx.session.as_ref(), &mut msgs).await?;
        if self.base_ctx.event_log.head().await? == head_before {
            return Ok(format!(
                "Nothing to compact (active history has {before_len} message(s), keep_recent={}).",
                self.profile.plugins.config.m05_context_hygiene.compaction_keep_recent
            ));
        }
        *history_handle.write().await = msgs.clone();
        let pinned_count = self.base_ctx.session.pinned_constraints().await.len();
        Ok(format!("Compacted history from {before_len} to {} message(s) (preserved {pinned_count} pinned constraint(s)).", msgs.len()))
    }

    async fn run_slash(&mut self, cmd: SlashCommand, has_active_turn: bool) -> Result<SlashOutcome> {
        if let Some(res) = execute_readonly_slash(&cmd, self.base_ctx.event_log.as_ref(), self.base_ctx.blackboard.as_ref()).await {
            return res;
        }
        if has_active_turn {
            bail!("cannot run mutating slash command while a turn is running; cancel the active turn first");
        }
        match cmd {
            SlashCommand::TreeRollback(target) => {
                let res = rollback_session_tree(
                    self.base_ctx.session.as_ref(), &self.history_plugin.history_handle(), &target,
                    &self.profile.scenario.id, &self.effective_default_role, &self.default_model,
                ).await?;
                self.metrics = res.metrics.clone();
                self.sync_metrics_snapshot();
                Ok(SlashOutcome::HistorySynced {
                    notice: format!("Rolled back .head to event '{}'.", res.target_id),
                    entries: res.entries, metrics: res.metrics,
                })
            }
            SlashCommand::Compact => Ok(SlashOutcome::Output(self.run_compact().await?)),
            _ => unreachable!("readonly slash handled above"),
        }
    }

    fn spawn_turn(&mut self, prompt: String) -> ActiveTurn {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = oneshot::channel();
        let is_followup = self.turn_index > 0;
        self.turn_index = self.turn_index.saturating_add(1);
        let mut base_ctx = self.base_ctx.clone();
        base_ctx.cancel_rx = Some(cancel_rx);
        let rt = TurnRuntime {
            profile: self.profile.clone(),
            effective_default_role: self.effective_default_role.clone(),
            base_ctx,
            enriching_session: Arc::clone(&self.enriching_session),
            role_executors: self.role_executors.clone(),
            merge_queue: self.merge_queue.clone(),
            mock_script: self.mock_script.clone(),
        };
        let history_handle = self.history_plugin.history_handle();
        tokio::spawn(async move {
            let history_snapshot = history_handle.read().await.clone();
            let _ = done_tx.send(execute_turn_once(&rt, prompt, is_followup, &history_snapshot).await);
        });
        ActiveTurn { cancel_tx, done_rx }
    }
}

async fn run_actor(
    mut state: ActorState,
    mut actor_rx: mpsc::UnboundedReceiver<ActorMessage>,
    mut obs_rx: mpsc::UnboundedReceiver<EventEnvelope>,
    mut hitl_state_rx: mpsc::UnboundedReceiver<bool>,
) {
    let mut active_turn: Option<ActiveTurn> = None;
    loop {
        if let Some(active) = active_turn.as_mut() {
            tokio::select! {
                biased;
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs { state.handle_observed_event(env); },
                maybe_hitl = hitl_state_rx.recv() => if let Some(awaiting) = maybe_hitl {
                    state.emit(ControllerEvent::StatusChanged(if awaiting { RunUiState::AwaitingApproval } else { RunUiState::Running }));
                },
                done = &mut active.done_rx => {
                    active_turn = None;
                    finish_active_turn(&mut state, &mut obs_rx, done).await;
                },
                maybe_msg = actor_rx.recv() => match maybe_msg {
                    Some(msg) => if handle_actor_msg(&mut state, &mut active_turn, &mut obs_rx, msg).await { break; },
                    None => break,
                }
            }
        } else {
            tokio::select! {
                biased;
                maybe_obs = obs_rx.recv() => if let Some(env) = maybe_obs { state.handle_observed_event(env); },
                _ = hitl_state_rx.recv() => {},
                maybe_msg = actor_rx.recv() => match maybe_msg {
                    Some(msg) => if handle_actor_msg(&mut state, &mut active_turn, &mut obs_rx, msg).await { break; },
                    None => break,
                }
            }
        }
    }

    state.drain_observed(&mut obs_rx);
    if let Err(err) = state.persistent_sandbox.teardown_session(true).await {
        state.emit(ControllerEvent::ErrorNotice(format!("Sandbox teardown error: {err}")));
    }
    let _ = state.shutdown_tx.send(true);
    state.emit(ControllerEvent::ShutdownComplete);
}

async fn finish_active_turn(
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    done: std::result::Result<Result<AgentRunOutcome>, oneshot::error::RecvError>,
) {
    state.drain_observed(obs_rx);
    if let Err(err) = sync_history_after_turn(
        state.base_ctx.event_log.as_ref(), state.base_ctx.session.as_ref(), &state.history_plugin.history_handle(),
    ).await {
        state.emit(ControllerEvent::ErrorNotice(format!("History sync failed: {err}")));
    }
    if let Ok(head) = state.base_ctx.event_log.head().await {
        if let Some(hid) = &head && let Ok(lineage) = state.base_ctx.event_log.lineage(hid).await {
            state.metrics = compute_lineage_metrics(&lineage, &state.profile.scenario.id, &state.effective_default_role, &state.default_model);
        } else {
            state.metrics.head_event_id = None;
        }
        state.sync_metrics_snapshot();
    }
    let leftover = state.base_ctx.session.drain_steering().await.unwrap_or_default();
    match done {
        Ok(Ok(outcome)) => {
            if !outcome.verified {
                state.emit(ControllerEvent::SystemNotice(format!("Turn finished without verification: {:?}", outcome.termination)));
            }
            if !leftover.is_empty() {
                state.emit(ControllerEvent::SystemNotice(format!("{} unconsumed steering message(s) cleared.", leftover.len())));
            }
        }
        Ok(Err(err)) => {
            if matches!(err.downcast_ref::<CoreError>(), Some(CoreError::Cancelled)) {
                state.emit(ControllerEvent::SystemNotice("Turn cancelled.".to_owned()));
            } else {
                state.emit(ControllerEvent::ErrorNotice(err.to_string()));
            }
        }
        Err(_) => state.emit(ControllerEvent::ErrorNotice("Turn task terminated unexpectedly.".to_owned())),
    }
    state.emit(ControllerEvent::MetricsUpdated(state.metrics.clone()));
    state.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
}

async fn cancel_and_drain(
    active_turn: &mut Option<ActiveTurn>,
    state: &mut ActorState,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
) {
    if let Some(active) = active_turn.take() {
        let _ = active.cancel_tx.send(true);
        let _ = active.done_rx.await;
        state.drain_observed(obs_rx);
    }
}

async fn handle_actor_msg(
    state: &mut ActorState,
    active_turn: &mut Option<ActiveTurn>,
    obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>,
    msg: ActorMessage,
) -> bool {
    match msg {
        ActorMessage::Slash { cmd, reply } => {
            let res = state.run_slash(cmd, active_turn.is_some()).await;
            state.drain_observed(obs_rx);
            let _ = reply.send(res);
            false
        }
        ActorMessage::Command(ControllerCommand::CancelTurn) => {
            if let Some(active) = active_turn { let _ = active.cancel_tx.send(true); }
            false
        }
        ActorMessage::Command(ControllerCommand::Shutdown) => {
            cancel_and_drain(active_turn, state, obs_rx).await;
            true
        }
        ActorMessage::Command(ControllerCommand::SubmitInput(raw)) => {
            if raw.trim().is_empty() { return false; }
            match parse_slash_command(&raw) {
                Err(msg) => { state.emit(ControllerEvent::ErrorNotice(msg)); false }
                Ok(Some(cmd)) => match state.run_slash(cmd, active_turn.is_some()).await {
                    Ok(SlashOutcome::Exit) => { cancel_and_drain(active_turn, state, obs_rx).await; true }
                    Ok(SlashOutcome::Output(text)) => {
                        state.drain_observed(obs_rx);
                        state.emit(ControllerEvent::MetricsUpdated(state.metrics.clone()));
                        state.emit(ControllerEvent::SystemNotice(text));
                        false
                    }
                    Ok(SlashOutcome::ClearView) => {
                        state.emit(ControllerEvent::HistoryReplaced(Vec::new()));
                        state.emit(ControllerEvent::SystemNotice("View cleared (events.jsonl preserved).".to_owned()));
                        false
                    }
                    Ok(SlashOutcome::ToggleMouse) => {
                        state.emit(ControllerEvent::SystemNotice("Mouse capture toggle requested.".to_owned()));
                        false
                    }
                    Ok(SlashOutcome::HistorySynced { notice, entries, metrics }) => {
                        state.emit(ControllerEvent::HistoryReplaced(entries));
                        state.emit(ControllerEvent::MetricsUpdated(metrics));
                        state.emit(ControllerEvent::SystemNotice(notice));
                        false
                    }
                    Err(err) => { state.emit(ControllerEvent::ErrorNotice(err.to_string())); false }
                },
                Ok(None) => {
                    if active_turn.is_some() {
                        if let Err(err) = state.base_ctx.session.push_steering(SteeringMessage::new(raw, "user")).await {
                            state.emit(ControllerEvent::ErrorNotice(err.to_string()));
                        }
                    } else {
                        state.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                        *active_turn = Some(state.spawn_turn(raw));
                    }
                    false
                }
            }
        }
    }
}

struct TurnRuntime {
    profile: ProfileConfig,
    effective_default_role: String,
    base_ctx: ExecutionContext,
    enriching_session: Arc<EventEnrichingSession>,
    role_executors: BTreeMap<String, Arc<dyn AgentExecutor>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    mock_script: Option<Arc<ScriptedMockLlm>>,
}

fn build_turn_task(
    profile: &ProfileConfig, role: &str, prompt: String, is_followup: bool, is_external: bool, history: &[ChatMessage],
) -> AgentTask {
    let effective_prompt = if is_external && !history.is_empty() { format_external_history_prompt(history, &prompt) } else { prompt };
    let mut task = make_agent_task(profile, role, effective_prompt.clone(), None, false);
    if is_followup {
        let mut followup = FollowUpTask::new(effective_prompt);
        followup.assigned_role = Some(role.to_owned());
        task.metadata.insert("followup_task_id".to_owned(), json!(followup.id.to_string()));
    }
    task
}

async fn run_single_role_turn(
    rt: &TurnRuntime, role: &str, prompt: String, is_followup: bool, history_snapshot: &[ChatMessage],
) -> Result<AgentRunOutcome> {
    let exec = if let Some(exec) = rt.role_executors.get(role) { Arc::clone(exec) } else {
        let _ = build_llm_for_role(&rt.profile, role, rt.mock_script.as_ref())?;
        bail!("no executor configured for role '{role}'")
    };
    rt.enriching_session.set_current_role(role);
    let mut ctx = rt.base_ctx.clone();
    ctx.agent_id = AgentId::from_string(role.to_owned());
    let ext = is_external_executor(exec.as_ref());
    let task = build_turn_task(&rt.profile, role, prompt, is_followup, ext, history_snapshot);
    if ext {
        execute_external_with_guards(&rt.profile, exec.as_ref(), task, &ctx, rt.merge_queue.as_ref(), false).await
    } else {
        Ok(exec.execute(task, &ctx).await?)
    }
}

async fn execute_turn_once(rt: &TurnRuntime, prompt: String, is_followup: bool, history_snapshot: &[ChatMessage]) -> Result<AgentRunOutcome> {
    let silent_progress = ProgressReporter::new_stderr(false, 0);
    let ensure_role_executor = |role: &str| -> Result<Arc<dyn AgentExecutor>> {
        if let Some(exec) = rt.role_executors.get(role) { return Ok(Arc::clone(exec)); }
        let _ = build_llm_for_role(&rt.profile, role, rt.mock_script.as_ref())?;
        bail!("no executor configured for role '{role}'")
    };
    let has_external_role = ["planner", "worker", "reviewer"]
        .into_iter()
        .chain(std::iter::once(rt.effective_default_role.as_str()))
        .any(|r| rt.profile.roles.get(r).is_some_and(|b| b.executor != ExecutorKindTag::Native));
    let has_pw_mock = rt.mock_script.as_ref().is_some_and(|s| s.has_unconsumed_role("planner") && s.has_unconsumed_role("worker"));

    match rt.profile.scenario.topology {
        TopologyKind::Single => run_single_role_turn(rt, &rt.effective_default_role, prompt, is_followup, history_snapshot).await,
        TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm => {
            if has_external_role {
                run_hybrid_orchestration(
                    &rt.profile, &prompt, &rt.role_executors, &ensure_role_executor, &rt.enriching_session,
                    &silent_progress, &rt.base_ctx, rt.merge_queue.as_ref(), rt.mock_script.as_ref(),
                ).await
            } else if has_pw_mock {
                let mut total_usage = TokenUsage::default();
                let planner = ensure_role_executor("planner")?;
                rt.enriching_session.set_current_role("planner");
                let mut p_ctx = rt.base_ctx.clone();
                p_ctx.agent_id = AgentId::from_string("planner");
                let mut p_task = make_agent_task(&rt.profile, "planner", prompt.clone(), Some("plan"), true);
                p_task.metadata.insert("skip_stop_verify".to_owned(), json!(true));
                let p_out = planner.execute(p_task, &p_ctx).await?;
                total_usage.accumulate(&p_out.usage);
                if !p_out.verified { return Ok(p_out); }

                let worker = ensure_role_executor("worker")?;
                rt.enriching_session.set_current_role("worker");
                let mut w_ctx = rt.base_ctx.clone();
                w_ctx.agent_id = AgentId::from_string("worker");
                let w_prompt = if p_out.final_output.is_empty() { prompt } else { format!("{prompt}\n\nPlan:\n{}", p_out.final_output) };
                let w_task = build_turn_task(&rt.profile, "worker", w_prompt, is_followup, false, history_snapshot);
                let mut w_out = worker.execute(w_task, &w_ctx).await?;
                total_usage.accumulate(&w_out.usage);
                w_out.steps = p_out.steps.saturating_add(w_out.steps);
                w_out.usage = total_usage;
                Ok(w_out)
            } else {
                run_single_role_turn(rt, &rt.effective_default_role, prompt, is_followup, history_snapshot).await
            }
        }
        TopologyKind::GroupDebate => {
            if has_external_role {
                run_hybrid_orchestration(
                    &rt.profile, &prompt, &rt.role_executors, &ensure_role_executor, &rt.enriching_session,
                    &silent_progress, &rt.base_ctx, rt.merge_queue.as_ref(), rt.mock_script.as_ref(),
                ).await
            } else if has_pw_mock || (rt.mock_script.is_none() && rt.role_executors.len() >= 2) {
                run_coordinated_group_debate(
                    &rt.profile, &prompt, &rt.role_executors, &ensure_role_executor, &rt.enriching_session,
                    &silent_progress, &rt.base_ctx, rt.mock_script.as_ref(),
                ).await
            } else {
                run_single_role_turn(rt, &rt.effective_default_role, prompt, is_followup, history_snapshot).await
            }
        }
    }
}
