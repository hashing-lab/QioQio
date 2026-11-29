use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, BlackboardStore, ChatMessage, DefaultSessionState,
    EngineConfig, EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorRegistry,
    HarnessEngine, HarnessPlugin, JsonlTreeEventLog, LlmProvider, SessionId, SessionState,
    SnapshotCapable, SnapshotId, ToolDispatcher, WorktreeMergeQueue,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_plugins::m10_safety_guard::{HitlApprover, SafetyGuardPlugin};
use qioqio_plugins::m11_multi_agent_orchestrator::MultiAgentOrchestratorPlugin;
use qioqio_plugins::m13_output_compressor::OutputCompressorPlugin;
use qioqio_profiles::{BlackboardBackend, ProfileConfig, QioqioHome, UserAuxConfig};
use qioqio_sandbox::{BlockedNetEvent, ScopedNetProxy};
use qioqio_tools::ToolScheduler;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::auth::scanner::ScannerEnv;
use crate::auth::store::collect_active_secret_literals;
use crate::commands::ChatArgs;
use crate::i18n::Locale;
use crate::interactive::backend_hook::{ControllerBackendHook, LiveBackendBinding};
use crate::interactive::live_backend_hook::LiveEngineBackendHook;
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, ProxyObserverTx, event_to_transcript_entry,
    resolve_session_paths, restore_session_from_log, validate_event_log_integrity,
};
pub use crate::interactive::history::{RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind};
use crate::interactive::hitl::{ChannelHitlApprover, HitlUiRequest};
use crate::interactive::hud::SwarmHudState;
use crate::interactive::interception::{InterceptionBanner, InterceptionChoice};
use crate::interactive::mode_switch::{
    InteractionMode, Turn05Banner, Turn05RollbackSnapshot,
    apply_scenario_overlay_preserving_prefix, read_project_default_scenario,
};
use crate::interactive::plan_lease::{PlanModePlugin, TaskScopedLeaseManager};
use crate::interactive::rewind::{
    RewindTurnNode, build_rewind_timeline, ensure_session_dir_git_excluded, init_snapshot_provider,
    load_turn_snapshots,
};
use crate::interactive::settings::{SettingScope, load_user_aux_from_home};
use crate::interactive::slash::{SlashCommand, SlashOutcome};
use crate::interactive::turn_exec::{
    TurnRuntime, build_role_executors_with_guards, execute_turn_once, hitl_proxy_loop,
    resolve_effective_default_role,
};
use crate::interactive::controller_runtime::CompactPlaceholderLlm;
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    EventEnrichingSession, RubricNormalizingLlm, RuntimePolicyPlugin, SafetyObservingDispatcher,
    SecretRedactor, collect_workspace_env_secrets, ensure_qioqio_git_excluded,
};
use crate::wiring::llm::RoleLlmWithGuard;
use crate::wiring::{
    SandboxProxySource, assemble_plugins_and_tools_with_handles, build_llm_for_role_with_guard,
    build_m06_sandbox_config, build_sandbox_provider_with_proxy, effective_model_for_role,
    is_offline_env, open_blackboard_store,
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
    pub locale: Locale,
    pub qioqio_home: Option<PathBuf>,
}

impl ControllerConfig {
    pub fn from_chat_args(args: &ChatArgs, profile: ProfileConfig) -> Self {
        Self {
            profile, workdir: args.workdir.clone(), session_dir: args.session_dir.clone(),
            resume: args.resume.clone(), initial_prompt: args.prompt.clone(), mock_script: args.mock_script.clone(),
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: None,
        }
    }
}

pub use crate::interactive::mode_switch::{
    is_untrusted_env, is_untrusted_env_value, is_untrusted_profile, is_untrusted_user_aux,
};

#[derive(Clone)]
pub struct ControllerSpawnOptions {
    pub user_aux: Option<UserAuxConfig>,
    pub backend_hook: Arc<dyn ControllerBackendHook>,
    pub untrusted_repo: bool,
    pub explicit_profile: bool,
}

impl Default for ControllerSpawnOptions {
    fn default() -> Self {
        Self {
            user_aux: None,
            backend_hook: Arc::new(LiveEngineBackendHook::new()),
            untrusted_repo: false,
            explicit_profile: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ControllerCommand {
    SubmitInput(String),
    CancelTurn,
    Shutdown,
    CycleMode,
    SwitchMode(InteractionMode),
    UndoTurn05,
    FocusHud(Option<String>),
}

#[derive(Clone, Debug)]
pub enum ControllerEvent {
    StatusChanged(RunUiState),
    TranscriptAdded(TranscriptEntry),
    EventObserved(EventEnvelope),
    MetricsUpdated(SessionMetrics),
    HistoryReplaced(Vec<TranscriptEntry>),
    LocaleChanged(Locale),
    ModeChanged {
        mode: InteractionMode,
        scenario_id: String,
        plan_active: bool,
    },
    Turn05AutoSwitched(Option<Turn05Banner>),
    SettingsSynced {
        profile: Box<ProfileConfig>,
        user_aux: Box<UserAuxConfig>,
        scope: SettingScope,
    },
    NlDiffConfirmRequested(crate::interactive::settings::PendingSettingsDiff),
    DistillConfirmRequested(PendingDistillSkill),
    InterceptionRequested(InterceptionBanner),
    HudUpdated(SwarmHudState),
    RewindTimelineUpdated(Vec<RewindTurnNode>),
    NotifyIdle(String),
    Osc52Sequence(String),
    SystemNotice(String),
    ErrorNotice(String),
    ShutdownComplete,
}

pub(super) enum ActorMessage {
    Command(ControllerCommand),
    Slash { cmd: SlashCommand, reply: oneshot::Sender<Result<SlashOutcome>> },
    ResolveInterception {
        banner: InterceptionBanner,
        choice: InterceptionChoice,
        reply: oneshot::Sender<Result<String>>,
    },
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
    plan_plugin: Arc<PlanModePlugin>,
    lease_manager: Arc<TaskScopedLeaseManager>,
    persistent_sandbox: Arc<PersistentSandboxPlugin>,
    metrics_snapshot: Arc<StdRwLock<SessionMetrics>>,
    shared_locale: Arc<StdRwLock<Locale>>,
    shared_mode: Arc<StdRwLock<InteractionMode>>,
    shared_guards: Arc<StdRwLock<Vec<Arc<PrefixStabilityGuard>>>>,
    backend_hook: Arc<dyn ControllerBackendHook>,
    shared_untrusted: Arc<AtomicBool>,
    qioqio_home: PathBuf,
    workdir: PathBuf,
}

impl InteractiveSessionController {
    pub async fn spawn(
        config: ControllerConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControllerEvent>, mpsc::Receiver<HitlUiRequest>)> {
        Self::spawn_with_options(config, ControllerSpawnOptions::default()).await
    }

    pub async fn spawn_with_user_aux(
        config: ControllerConfig,
        user_aux: UserAuxConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControllerEvent>, mpsc::Receiver<HitlUiRequest>)> {
        Self::spawn_with_options(
            config,
            ControllerSpawnOptions {
                user_aux: Some(user_aux),
                ..ControllerSpawnOptions::default()
            },
        )
        .await
    }

    pub async fn spawn_with_options(
        config: ControllerConfig,
        options: ControllerSpawnOptions,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ControllerEvent>, mpsc::Receiver<HitlUiRequest>)> {
        let explicit_home = config.qioqio_home.is_some();
        let user_aux = match options.user_aux {
            Some(aux) => aux,
            None => {
                if !cfg!(test) || explicit_home {
                    let home = config
                        .qioqio_home
                        .clone()
                        .unwrap_or_else(|| QioqioHome::resolve(None));
                    load_user_aux_from_home(&home)
                } else {
                    UserAuxConfig::default()
                }
            }
        };
        let backend_hook = options.backend_hook;
        let untrusted_forced =
            options.untrusted_repo || is_untrusted_env() || is_untrusted_user_aux(&user_aux);
        if !config.workdir.exists() || !config.workdir.is_dir() {
            bail!("chat workdir '{}' does not exist or is not a directory", config.workdir.display());
        }
        let workspace_root = std::fs::canonicalize(&config.workdir).unwrap_or_else(|_| config.workdir.clone());
        ensure_qioqio_git_excluded(&workspace_root);

        let mut profile = config.profile;
        if !options.explicit_profile
            && profile.scenario.id == "software-dev"
            && let Some(saved_scenario) = read_project_default_scenario(&workspace_root)
            && saved_scenario != "software-dev"
        {
            apply_scenario_overlay_preserving_prefix(&mut profile, &saved_scenario);
        }
        let bb_backend = profile.plugins.config.m04_state_blackboard.backend;
        let session_id = SessionId::new();
        let (session_dir, log_path, bb_path, is_resumed) = resolve_session_paths(
            &workspace_root, &session_id, config.session_dir.as_deref(), config.resume.as_deref(), bb_backend,
        )?;
        ensure_session_dir_git_excluded(&workspace_root, &session_dir);
        let (snapshot_provider, has_real_snapshot_provider) = init_snapshot_provider(&workspace_root, profile.sandbox.kind);
        let turn_snapshots = if is_resumed { load_turn_snapshots(&session_dir) } else { BTreeMap::new() };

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

        let explicit_home = config.qioqio_home.is_some();
        let qioqio_home = config.qioqio_home.unwrap_or_else(|| QioqioHome::resolve(None));
        let workspace_secrets = if profile.plugins.effective_enabled().iter().any(|id| id == "m10_safety_guard")
            && profile.plugins.config.m10_safety_guard.redact_secrets_in_output
        {
            let mut secrets = collect_workspace_env_secrets(&workspace_root);
            if !cfg!(test) || explicit_home {
                let scan_env = ScannerEnv::from_env();
                for s in collect_active_secret_literals(Some(&qioqio_home), &scan_env) {
                    if !secrets.contains(&s) {
                        secrets.push(s);
                    }
                }
            }
            secrets
        } else {
            Vec::new()
        };

        let (obs_tx, obs_rx) = mpsc::unbounded_channel();
        let enriching_session = Arc::new(
            EventEnrichingSession::new(base_session, &profile, &effective_default_role, workspace_secrets.clone())
                .with_event_observer(obs_tx.clone()),
        );
        let session_redactor = enriching_session.redactor().clone();
        let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;
        let blackboard = open_blackboard_store(bb_backend, &bb_path)?;
        let (sandbox_provider, merge_queue, proxy_source) = build_sandbox_provider_with_proxy(&profile);
        let (proxy_reg_tx, proxy_reg_rx) = mpsc::unbounded_channel();
        let executor_registry = Arc::new(ExecutorRegistry::new());
        let exe_path = std::env::current_exe().ok();

        let (internal_hitl_tx, internal_hitl_rx) = mpsc::channel(16);
        let (ui_hitl_tx, ui_hitl_rx) = mpsc::channel(16);
        let hitl: Arc<dyn HitlApprover> = Arc::new(ChannelHitlApprover::new(internal_hitl_tx));
        let persistent_sandbox = Arc::new(
            PersistentSandboxPlugin::new(
                build_m06_sandbox_config(&profile, &workspace_root, false), sandbox_provider.clone(), merge_queue.clone(),
            )
            .with_proxy_observer(proxy_source.clone(), proxy_reg_tx.clone()),
        );
        let untrusted_repo = untrusted_forced || is_untrusted_profile(&profile);
        let shared_untrusted = Arc::new(AtomicBool::new(untrusted_repo));
        let history_plugin = Arc::new(
            InteractiveHistoryPlugin::new(initial_history)
                .with_project_memory(workspace_root.clone(), Arc::clone(&shared_untrusted)),
        );
        let mut role_llms: BTreeMap<String, RoleLlmWithGuard> = BTreeMap::new();
        let mut extra_guards: Vec<Arc<PrefixStabilityGuard>> = Vec::new();
        let reviewer_llm = if mock_script.is_some() || !is_offline_env() {
            build_llm_for_role_with_guard(&profile, "reviewer", mock_script.as_ref())
                .ok()
                .map(|(p, g)| {
                    if let Some(guard) = g {
                        extra_guards.push(guard);
                    }
                    Arc::new(RubricNormalizingLlm::new(p)) as Arc<dyn LlmProvider>
                })
        } else {
            None
        };

        let assembled = assemble_plugins_and_tools_with_handles(
            &profile, &workspace_root, Arc::clone(&session), Arc::clone(&blackboard),
            sandbox_provider.clone(), merge_queue.clone(), Arc::clone(&executor_registry),
            mock_script.as_ref(), reviewer_llm.clone(), workspace_secrets, Some(session_redactor.clone()),
            Arc::clone(&hitl), false, config.run_stop_without_writes,
            Some(Arc::clone(&persistent_sandbox) as Arc<dyn HarnessPlugin>),
        )?;
        let plugins = assembled.plugins;
        let tool_registry = assembled.tool_registry;
        let safety_guard = assembled.safety_guard;
        let runtime_policy = assembled.runtime_policy;
        let progressive_skills = assembled.progressive_skills;
        let orchestrator = assembled.orchestrator;
        let output_compressor = assembled.output_compressor;
        let blackboard_plugin = assembled.blackboard_plugin;
        let plan_plugin = Arc::new(PlanModePlugin::new());
        let lease_manager = Arc::new(TaskScopedLeaseManager::new());
        {
            let mut reg_guard = tool_registry.write().map_err(|_| anyhow!("tool registry lock poisoned"))?;
            plugins.mount(Arc::clone(&history_plugin) as Arc<dyn HarnessPlugin>, &mut reg_guard)?;
            plugins.mount(Arc::clone(&plan_plugin) as Arc<dyn HarnessPlugin>, &mut reg_guard)?;
            plugins.mount(Arc::clone(&lease_manager) as Arc<dyn HarnessPlugin>, &mut reg_guard)?;
        }

        let m05 = &profile.plugins.config.m05_context_hygiene;
        let engine_config = EngineConfig {
            compaction_message_threshold: m05.compaction_message_threshold,
            compaction_keep_recent: m05.compaction_keep_recent,
            compaction_target_tokens: m05.compaction_target_tokens,
        };
        let dispatcher: Arc<dyn ToolDispatcher> = Arc::new(SafetyObservingDispatcher::new(Arc::new(ToolScheduler::new()), Arc::clone(&session)));
        let role_executors = build_role_executors_with_guards(
            &profile, &default_role, &effective_default_role, &workspace_root, &session_id,
            &bb_path, bb_backend, exe_path.as_deref(), &engine_config, &plugins, &tool_registry,
            &dispatcher, &executor_registry, &hitl, mock_script.as_ref(), &mut role_llms,
        )?;
        let has_initial_prompt = config.initial_prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
        if !role_executors.contains_key(&effective_default_role) && (has_initial_prompt || mock_script.is_some()) {
            let _ = build_llm_for_role_with_guard(&profile, &effective_default_role, mock_script.as_ref())?;
            bail!("no executor configured for role '{effective_default_role}'");
        }
        let compact_llm = role_llms
            .get(&effective_default_role)
            .map(|(p, _)| Arc::clone(p))
            .or_else(|| {
                build_llm_for_role_with_guard(&profile, &effective_default_role, mock_script.as_ref())
                    .ok()
                    .map(|(p, g)| {
                        if let Some(guard) = g {
                            extra_guards.push(guard);
                        }
                        p
                    })
            })
            .unwrap_or_else(|| Arc::new(CompactPlaceholderLlm));
        let compact_engine = Arc::new(HarnessEngine::new(compact_llm, Arc::clone(&plugins), Arc::clone(&tool_registry), Arc::clone(&dispatcher)).with_config(engine_config));

        let mut base_env = BTreeMap::new();
        if let Some(exe) = &exe_path { base_env.insert("QIOQIO_HARNESS_BIN".to_owned(), exe.display().to_string()); }
        base_env.insert("QIOQIO_BLACKBOARD_PATH".to_owned(), bb_path.display().to_string());
        let base_ctx = ExecutionContext {
            session_id: session_id.clone(), agent_id: AgentId::from_string(effective_default_role.clone()),
            workspace_root: workspace_root.clone(), work_dir: workspace_root.clone(), session: Arc::clone(&session),
            event_log: Arc::clone(&event_log), blackboard: Arc::clone(&blackboard), sandbox: sandbox_provider,
            sandbox_handle: None, plugin_manager: Some(plugins), tool_registry: Some(tool_registry),
            blackboard_path: Some(bb_path.clone()), env: base_env, cancel_rx: None,
        };

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (actor_tx, actor_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (hitl_state_tx, hitl_state_rx) = mpsc::unbounded_channel();
        let metrics_snapshot = Arc::new(StdRwLock::new(initial_metrics.clone()));
        let shared_locale = Arc::new(StdRwLock::new(config.locale));
        let interaction_mode = InteractionMode::from_scenario_id(&profile.scenario.id);
        let shared_mode = Arc::new(StdRwLock::new(interaction_mode.clone()));
        let shared_guards = Arc::new(StdRwLock::new(Vec::new()));
        let hud = SwarmHudState { enabled: user_aux.hud_enabled.unwrap_or(true), ..SwarmHudState::default() };
        let _ = event_tx.send(ControllerEvent::LocaleChanged(config.locale));
        let _ = event_tx.send(ControllerEvent::ModeChanged {
            mode: interaction_mode.clone(),
            scenario_id: profile.scenario.id.clone(),
            plan_active: false,
        });
        let _ = event_tx.send(ControllerEvent::MetricsUpdated(initial_metrics.clone()));
        let _ = event_tx.send(ControllerEvent::HudUpdated(hud.clone()));
        let _ = event_tx.send(ControllerEvent::SettingsSynced {
            profile: Box::new(profile.clone()),
            user_aux: Box::new(user_aux.clone()),
            scope: SettingScope::Session,
        });
        if is_resumed && let Some(hid) = initial_metrics.head_event_id.as_deref()
            && let Ok(lineage) = event_log.lineage(&qioqio_core::EventId::from_string(hid)).await
        {
            let _ = event_tx.send(ControllerEvent::RewindTimelineUpdated(build_rewind_timeline(&lineage, &turn_snapshots)));
        }
        if !initial_transcript.is_empty() { let _ = event_tx.send(ControllerEvent::HistoryReplaced(initial_transcript)); }

        let mut actor_state = ActorState {
            profile, effective_default_role, default_model, base_ctx, enriching_session,
            history_plugin: Arc::clone(&history_plugin),
            plan_plugin: Arc::clone(&plan_plugin),
            lease_manager: Arc::clone(&lease_manager),
            persistent_sandbox: Arc::clone(&persistent_sandbox),
            compact_engine, role_executors, role_llms, extra_guards,
            shared_guards: Arc::clone(&shared_guards),
            merge_queue, mock_script, metrics: initial_metrics,
            metrics_snapshot: Arc::clone(&metrics_snapshot), turn_index: initial_turn_index,
            event_tx, shutdown_tx, obs_tx,
            locale: config.locale,
            shared_locale: Arc::clone(&shared_locale),
            interaction_mode: interaction_mode.clone(),
            pre_plan_mode: interaction_mode,
            shared_mode: Arc::clone(&shared_mode),
            explicit_profile: options.explicit_profile,
            mode_manually_selected: false,
            turn05_attempted: is_resumed,
            turn05_snapshot: None,
            qioqio_home: qioqio_home.clone(),
            workdir: workspace_root.clone(),
            session_dir: session_dir.clone(),
            session_id: session_id.clone(),
            bb_backend,
            bb_path: bb_path.clone(),
            exe_path,
            executor_registry,
            dispatcher,
            hitl,
            reviewer_llm,
            runtime_policy,
            safety_guard,
            progressive_skills,
            orchestrator,
            output_compressor,
            proxy_source,
            proxy_reg_tx,
            active_proxy: None,
            active_proxy_rx: None,
            last_m10_block: None,
            last_turn_verified: None,
            secret_redactor: session_redactor,
            persist_user_config: !cfg!(test) || explicit_home,
            user_aux,
            active_scope: SettingScope::Session,
            run_stop_without_writes: config.run_stop_without_writes,
            snapshot_provider,
            has_real_snapshot_provider,
            turn_snapshots,
            pending_bang_outputs: Vec::new(),
            turn_started_at: None,
            hud,
            active_team_roles: Vec::new(),
            backend_hook: Arc::clone(&backend_hook),
            untrusted_repo,
            untrusted_forced,
            shared_untrusted: Arc::clone(&shared_untrusted),
        };
        actor_state.backend_hook.bind_live_runtime(LiveBackendBinding {
            orchestrator: actor_state.orchestrator.clone(),
            blackboard_plugin,
            base_ctx: actor_state.base_ctx.clone(),
            detach_tx: None,
        });
        actor_state.sync_shared_guards();
        actor_state.refresh_hud_from_blackboard().await;
        actor_state.emit_hud_updated();

        tokio::spawn(hitl_proxy_loop(internal_hitl_rx, ui_hitl_tx, hitl_state_tx));
        tokio::spawn(crate::interactive::controller_runtime::run_actor(
            actor_state, actor_rx, obs_rx, hitl_state_rx, proxy_reg_rx,
        ));

        let handle = Self {
            actor_tx, shutdown_rx, session_id, session_dir, log_path, bb_path,
            event_log, blackboard, session, history_plugin, plan_plugin, lease_manager,
            persistent_sandbox, metrics_snapshot, shared_locale, shared_mode, shared_guards,
            backend_hook, shared_untrusted, qioqio_home, workdir: workspace_root,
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

    pub async fn resolve_interception(&self, banner: InterceptionBanner, choice: InterceptionChoice) -> Result<String> {
        let (reply, rx) = oneshot::channel();
        self.actor_tx.send(ActorMessage::ResolveInterception { banner, choice, reply }).map_err(|_| anyhow!("controller already shut down"))?;
        rx.await.map_err(|_| anyhow!("controller dropped interception reply"))?
    }

    pub fn session_id(&self) -> &SessionId { &self.session_id }
    pub fn session_dir(&self) -> &Path { &self.session_dir }
    pub fn log_path(&self) -> &Path { &self.log_path }
    pub fn bb_path(&self) -> &Path { &self.bb_path }
    pub fn event_log(&self) -> &Arc<dyn EventLog> { &self.event_log }
    pub fn blackboard(&self) -> &Arc<dyn BlackboardStore> { &self.blackboard }
    pub fn session(&self) -> &Arc<dyn SessionState> { &self.session }
    pub fn history_plugin(&self) -> &Arc<InteractiveHistoryPlugin> { &self.history_plugin }
    pub fn plan_plugin(&self) -> &Arc<PlanModePlugin> { &self.plan_plugin }
    pub fn is_plan_mode(&self) -> bool { self.plan_plugin.is_active() }
    pub fn lease_manager(&self) -> &Arc<TaskScopedLeaseManager> { &self.lease_manager }
    pub async fn active_turn_leases(&self) -> Vec<String> { self.lease_manager.active_lease_ids().await }
    pub fn interaction_mode(&self) -> InteractionMode {
        self.shared_mode.read().map(|g| g.clone()).unwrap_or_default()
    }
    pub fn persistent_sandbox(&self) -> &Arc<PersistentSandboxPlugin> { &self.persistent_sandbox }
    pub fn metrics_snapshot(&self) -> SessionMetrics {
        self.metrics_snapshot.read().map(|g| g.clone()).unwrap_or_default()
    }
    pub fn locale(&self) -> Locale {
        self.shared_locale.read().map(|g| *g).unwrap_or_default()
    }
    pub fn qioqio_home(&self) -> &Path {
        &self.qioqio_home
    }
    pub fn workdir(&self) -> &Path {
        &self.workdir
    }
    pub fn backend_hook(&self) -> &Arc<dyn ControllerBackendHook> {
        &self.backend_hook
    }
    pub fn is_untrusted_repo(&self) -> bool {
        self.shared_untrusted.load(Ordering::Relaxed)
    }
    pub fn prefix_guard_epochs(&self) -> Vec<u64> {
        self.shared_guards
            .read()
            .map(|g| g.iter().map(|guard| guard.epoch()).collect())
            .unwrap_or_default()
    }
    pub async fn active_history_snapshot(&self) -> Vec<ChatMessage> {
        self.history_plugin.history_handle().read().await.clone()
    }
}

pub(super) struct ActiveTurn {
    pub(super) cancel_tx: watch::Sender<bool>,
    pub(super) done_rx: oneshot::Receiver<Result<AgentRunOutcome>>,
}

pub(super) struct ActorState {
    pub(super) profile: ProfileConfig,
    pub(super) effective_default_role: String,
    pub(super) default_model: String,
    pub(super) base_ctx: ExecutionContext,
    pub(super) enriching_session: Arc<EventEnrichingSession>,
    pub(super) history_plugin: Arc<InteractiveHistoryPlugin>,
    pub(super) plan_plugin: Arc<PlanModePlugin>,
    pub(super) lease_manager: Arc<TaskScopedLeaseManager>,
    pub(super) persistent_sandbox: Arc<PersistentSandboxPlugin>,
    pub(super) compact_engine: Arc<HarnessEngine>,
    pub(super) role_executors: BTreeMap<String, Arc<dyn AgentExecutor>>,
    pub(super) role_llms: BTreeMap<String, RoleLlmWithGuard>,
    pub(super) extra_guards: Vec<Arc<PrefixStabilityGuard>>,
    pub(super) shared_guards: Arc<StdRwLock<Vec<Arc<PrefixStabilityGuard>>>>,
    pub(super) merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    pub(super) mock_script: Option<Arc<ScriptedMockLlm>>,
    pub(super) metrics: SessionMetrics,
    pub(super) metrics_snapshot: Arc<StdRwLock<SessionMetrics>>,
    pub(super) turn_index: usize,
    pub(super) event_tx: mpsc::UnboundedSender<ControllerEvent>,
    pub(super) shutdown_tx: watch::Sender<bool>,
    pub(super) obs_tx: mpsc::UnboundedSender<EventEnvelope>,
    pub(super) locale: Locale,
    pub(super) shared_locale: Arc<StdRwLock<Locale>>,
    pub(super) interaction_mode: InteractionMode,
    pub(super) pre_plan_mode: InteractionMode,
    pub(super) shared_mode: Arc<StdRwLock<InteractionMode>>,
    pub(super) explicit_profile: bool,
    pub(super) mode_manually_selected: bool,
    pub(super) turn05_attempted: bool,
    pub(super) turn05_snapshot: Option<Turn05RollbackSnapshot>,
    pub(super) qioqio_home: PathBuf,
    pub(super) workdir: PathBuf,
    pub(super) session_dir: PathBuf,
    pub(super) session_id: SessionId,
    pub(super) bb_backend: BlackboardBackend,
    pub(super) bb_path: PathBuf,
    pub(super) exe_path: Option<PathBuf>,
    pub(super) executor_registry: Arc<ExecutorRegistry>,
    pub(super) dispatcher: Arc<dyn ToolDispatcher>,
    pub(super) hitl: Arc<dyn HitlApprover>,
    pub(super) reviewer_llm: Option<Arc<dyn LlmProvider>>,
    pub(super) runtime_policy: Option<Arc<RuntimePolicyPlugin>>,
    pub(super) safety_guard: Option<Arc<SafetyGuardPlugin>>,
    pub(super) progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    pub(super) orchestrator: Option<Arc<MultiAgentOrchestratorPlugin>>,
    pub(super) output_compressor: Option<Arc<OutputCompressorPlugin>>,
    pub(super) proxy_source: SandboxProxySource,
    pub(super) proxy_reg_tx: ProxyObserverTx,
    pub(super) active_proxy: Option<Arc<ScopedNetProxy>>,
    pub(super) active_proxy_rx: Option<broadcast::Receiver<BlockedNetEvent>>,
    pub(super) last_m10_block: Option<(String, String)>,
    pub(super) last_turn_verified: Option<bool>,
    pub(super) secret_redactor: SecretRedactor,
    pub(super) persist_user_config: bool,
    pub(super) user_aux: UserAuxConfig,
    pub(super) active_scope: SettingScope,
    pub(super) run_stop_without_writes: bool,
    pub(super) snapshot_provider: Arc<dyn SnapshotCapable>,
    pub(super) has_real_snapshot_provider: bool,
    pub(super) turn_snapshots: BTreeMap<String, SnapshotId>,
    pub(super) pending_bang_outputs: Vec<String>,
    pub(super) turn_started_at: Option<Instant>,
    pub(super) hud: SwarmHudState,
    pub(super) active_team_roles: Vec<String>,
    pub(super) backend_hook: Arc<dyn ControllerBackendHook>,
    pub(super) untrusted_repo: bool,
    pub(super) untrusted_forced: bool,
    pub(super) shared_untrusted: Arc<AtomicBool>,
}

impl ActorState {
    pub(super) fn sync_untrusted_repo(&mut self) {
        self.untrusted_repo = self.untrusted_forced
            || is_untrusted_profile(&self.profile)
            || is_untrusted_user_aux(&self.user_aux);
        self.shared_untrusted
            .store(self.untrusted_repo, Ordering::Relaxed);
    }

    pub(super) fn emit(&self, ev: ControllerEvent) { let _ = self.event_tx.send(ev); }

    pub(super) async fn register_secrets(&self, secrets: Vec<String>) {
        if secrets.is_empty() {
            return;
        }
        self.secret_redactor.add_literals(secrets.clone());
        if let Some(sg) = &self.safety_guard {
            sg.redactor().add_literals(secrets).await;
        }
    }

    pub(super) fn set_active_locale(&mut self, new_locale: Locale) {
        self.locale = new_locale;
        if let Ok(mut g) = self.shared_locale.write() {
            *g = new_locale;
        }
        self.emit(ControllerEvent::LocaleChanged(new_locale));
    }

    pub(super) fn sync_metrics_snapshot(&self) {
        if let Ok(mut guard) = self.metrics_snapshot.write() { *guard = self.metrics.clone(); }
    }

    pub(super) fn handle_observed_event(&mut self, env: EventEnvelope) -> bool {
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
        let need_bb = self.update_hud_for_observed_event(&env);
        self.maybe_emit_m10_interception(&env);
        self.sync_metrics_snapshot();
        self.emit(ControllerEvent::EventObserved(env.clone()));
        if let Some(entry) = event_to_transcript_entry(&env) { self.emit(ControllerEvent::TranscriptAdded(entry)); }
        if metrics_changed { self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone())); }
        need_bb
    }

    pub(super) fn drain_observed(&mut self, obs_rx: &mut mpsc::UnboundedReceiver<EventEnvelope>) {
        while let Ok(env) = obs_rx.try_recv() { let _ = self.handle_observed_event(env); }
    }

    pub(super) fn spawn_turn(&mut self, prompt: String) -> ActiveTurn {
        self.turn_started_at = Some(Instant::now());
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
            role_llms: self.role_llms.clone(),
            merge_queue: self.merge_queue.clone(),
            mock_script: self.mock_script.clone(),
            plan_mode_active: self.plan_plugin.is_active(),
            untrusted_repo: self.untrusted_repo,
            orchestrator: self.orchestrator.clone(),
            active_roster: self.backend_hook.active_roster(),
        };
        let history_handle = self.history_plugin.history_handle();
        tokio::spawn(async move {
            let history_snapshot = history_handle.read().await.clone();
            let _ = done_tx.send(execute_turn_once(&rt, prompt, is_followup, &history_snapshot).await);
        });
        ActiveTurn { cancel_tx, done_rx }
    }
}

pub(super) type ProxyObserverRx = mpsc::UnboundedReceiver<(Arc<ScopedNetProxy>, broadcast::Receiver<BlockedNetEvent>)>;
