use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Instant;

use anyhow::{Result, anyhow};
use qioqio_core::{
    AgentExecutor, AgentRunOutcome, BlackboardStore, ChatMessage, EventEnvelope, EventId, EventLog,
    EventPayload, ExecutionContext, ExecutorRegistry, HarnessEngine, LlmProvider, SessionId,
    SessionState, SnapshotCapable, SnapshotId, ToolDispatcher, WorktreeMergeQueue,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_plugins::m10_safety_guard::{HitlApprover, SafetyGuardPlugin};
use qioqio_plugins::m11_multi_agent_orchestrator::MultiAgentOrchestratorPlugin;
use qioqio_plugins::m13_output_compressor::OutputCompressorPlugin;
use qioqio_profiles::{BlackboardBackend, ProfileConfig, UserAuxConfig};
use qioqio_sandbox::{BlockedNetEvent, ScopedNetProxy};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::commands::ChatArgs;
use crate::i18n::Locale;
use crate::interactive::backend_hook::ControllerBackendHook;
use crate::interactive::curate::CuratorPlan;
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::distill_patch::PendingSkillPatch;
pub use crate::interactive::history::{RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind};
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, ProxyObserverTx, close_interrupted_tools,
    event_to_transcript_entry,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::hud::SwarmHudState;
use crate::interactive::interception::{InterceptionBanner, InterceptionChoice};
use crate::interactive::live_backend_hook::LiveEngineBackendHook;
use crate::interactive::mode_switch::{InteractionMode, Turn05Banner, Turn05RollbackSnapshot};
use crate::interactive::plan_lease::{PlanModePlugin, TaskScopedLeaseManager};
use crate::interactive::rewind::RewindTurnNode;
use crate::interactive::settings::SettingScope;
use crate::interactive::slash::{SlashCommand, SlashOutcome};
use crate::interactive::stream_preview::StreamPreviews;
use crate::interactive::stream_session::SessionObservation;
use crate::interactive::turn_exec::{TurnRuntime, execute_turn_once};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    EventEnrichingSession, HarnessTelemetryCollector, HarnessTelemetrySnapshot,
    RuntimePolicyPlugin, ScenarioSwitchController, SecretRedactor,
};
use crate::wiring::SandboxProxySource;
use crate::wiring::llm::RoleLlmWithGuard;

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
        let mut profile = profile;
        // Sandbox mode: CLI overrides win (`--no-sandbox` → off, `--untrusted-repo` →
        // strict_untrusted), else the profile's `sandbox.mode` (denylist default guard).
        crate::wiring::plugin_configs::apply_sandbox_mode_override(
            &mut profile,
            args.untrusted_repo,
            args.no_sandbox,
        );
        Self {
            profile, workdir: args.workdir.clone(), session_dir: args.session_dir.clone(),
            resume: args.resume.clone(),
            initial_prompt: args.prompt.clone().or_else(|| args.positional_prompt.clone()),
            mock_script: args.mock_script.clone(),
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
    pub add_dirs: Vec<PathBuf>,
    pub session_id: Option<SessionId>,
    pub resume_continue: bool,
}

impl Default for ControllerSpawnOptions {
    fn default() -> Self {
        Self {
            user_aux: None,
            backend_hook: Arc::new(LiveEngineBackendHook::new()),
            untrusted_repo: false,
            explicit_profile: false,
            add_dirs: Vec::new(),
            session_id: None,
            resume_continue: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ControllerCommand {
    SubmitInput(String),
    ResumeContinue,
    CancelTurn,
    Shutdown,
    CycleMode,
    SwitchMode(InteractionMode),
    UndoTurn05,
    FocusHud(Option<String>),
    /// User answer to the content-policy repair prompt: `accept` rolls the conversation
    /// back to the pre-turn head (files untouched), `!accept` keeps the history as-is.
    ResolveRepair { accept: bool },
}

#[derive(Clone, Debug)]
pub enum ControllerEvent {
    StatusChanged(RunUiState),
    TranscriptAdded(TranscriptEntry),
    EventObserved(EventEnvelope),
    ModelStream {
        request_id: qioqio_core::EventId,
        update: qioqio_core::ModelStreamUpdate,
    },
    MetricsUpdated(SessionMetrics),
    HistoryReplaced(Vec<TranscriptEntry>),
    LocaleChanged(Locale),
    ModeChanged {
        mode: InteractionMode,
        scenario_id: String,
        plan_active: bool,
    },
    ScenarioSwitched {
        from: String,
        to: String,
        reason: String,
        by_user: bool,
        plan_active: bool,
    },
    Turn05AutoSwitched(Option<Turn05Banner>),
    SettingsSynced {
        profile: Box<ProfileConfig>,
        user_aux: Box<UserAuxConfig>,
        scope: SettingScope,
        explicit_untrusted: bool,
    },
    NlDiffConfirmRequested(crate::interactive::settings::PendingSettingsDiff),
    DistillConfirmRequested(PendingDistillSkill),
    CurateConfirmRequested(CuratorPlan),
    SkillPatchConfirmRequested(PendingSkillPatch),
    /// Non-blocking idle suggestion to run `/curate` (`None` clears it).
    CurateHint(Option<String>),
    InterceptionRequested(InterceptionBanner),
    /// Consecutive content-policy failures suggest a repair rollback; asks the user
    /// whether to roll the conversation back to `target_event_id` (files untouched).
    RepairConfirmRequested(crate::interactive::session_repair::PendingRepair),
    /// Sandbox tier/backend snapshot for the HUD badge and `/sandbox` display.
    SandboxStatusChanged(qioqio_plugins::m06_sandbox_isolation::SandboxStatus),
    HudUpdated(SwarmHudState),
    RewindTimelineUpdated(Vec<RewindTurnNode>),
    NotifyIdle(String),
    Osc52Sequence(String),
    ContextInspectorReady(Box<crate::ui_core::ContextInspectorData>),
    DiffReportReady(Box<crate::interactive::git_diff::WorkspaceDiffReport>),
    TodoProgressUpdated(Option<(usize, usize)>),
    SystemNotice(String),
    ErrorNotice(String),
    HostedTurnFinished(Result<qioqio_core::AgentRunOutcome, String>),
    ShutdownComplete,
}

pub(super) enum ActorMessage {
    Command(ControllerCommand),
    HostedPrompt {
        prompt: String,
        metadata: BTreeMap<String, serde_json::Value>,
    },
    RollbackToHead {
        target: Option<EventId>,
        reply: oneshot::Sender<Result<crate::interactive::history::RollbackResult>>,
    },
    Slash { cmd: SlashCommand, reply: oneshot::Sender<Result<SlashOutcome>> },
    CompactStructured {
        target_tokens: Option<usize>,
        keep_recent: Option<usize>,
        request_id: Option<String>,
        reply: oneshot::Sender<Result<qioqio_daemon::DaemonCompactOutcome>>,
    },
    ResolveInterception {
        banner: InterceptionBanner,
        choice: InterceptionChoice,
        reply: oneshot::Sender<Result<String>>,
    },
    ReloadMcp {
        reply: oneshot::Sender<Result<String>>,
    },
}

/// Shared UI-agnostic controller handle driving multi-turn interactive `chat` sessions.
#[derive(Clone)]
pub struct InteractiveSessionController {
    pub(super) actor_tx: mpsc::UnboundedSender<ActorMessage>,
    pub(super) shutdown_rx: watch::Receiver<bool>,
    pub(super) session_id: SessionId,
    pub(super) session_dir: PathBuf,
    pub(super) log_path: PathBuf,
    pub(super) bb_path: PathBuf,
    pub(super) event_log: Arc<dyn EventLog>,
    pub(super) blackboard: Arc<dyn BlackboardStore>,
    pub(super) session: Arc<dyn SessionState>,
    pub(super) history_plugin: Arc<InteractiveHistoryPlugin>,
    pub(super) plan_plugin: Arc<PlanModePlugin>,
    pub(super) lease_manager: Arc<TaskScopedLeaseManager>,
    pub(super) persistent_sandbox: Arc<PersistentSandboxPlugin>,
    pub(super) metrics_snapshot: Arc<StdRwLock<SessionMetrics>>,
    pub(super) shared_locale: Arc<StdRwLock<Locale>>,
    pub(super) shared_mode: Arc<StdRwLock<InteractionMode>>,
    pub(super) shared_guards: Arc<StdRwLock<Vec<Arc<PrefixStabilityGuard>>>>,
    pub(super) shared_telemetry: Arc<StdRwLock<Arc<HarnessTelemetryCollector>>>,
    pub(super) shared_mux: Arc<StdRwLock<Arc<qioqio_tools::MuxSessionManager>>>,
    pub(super) backend_hook: Arc<dyn ControllerBackendHook>,
    pub(super) shared_untrusted: Arc<AtomicBool>,
    pub(super) shared_explicit_untrusted: Arc<AtomicBool>,
    pub(super) shared_redactor: SecretRedactor,
    pub(super) shared_compaction_supported: Arc<AtomicBool>,
    pub(super) shared_context_window: Arc<StdRwLock<Option<u64>>>,
    pub(super) shared_write_lock: Arc<StdRwLock<Option<Arc<qioqio_core::SessionWriteLock>>>>,
    pub(super) hosted_scenario_switch: Option<Arc<ScenarioSwitchController>>,
    pub(super) qioqio_home: PathBuf,
    pub(super) workdir: PathBuf,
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
        crate::interactive::controller_spawn::spawn_controller_with_options(config, options).await
    }

    pub fn send(&self, cmd: ControllerCommand) -> Result<()> {
        self.actor_tx.send(ActorMessage::Command(cmd)).map_err(|_| anyhow!("controller already shut down"))
    }
    pub async fn submit_input(&self, input: impl Into<String>) -> Result<()> { self.send(ControllerCommand::SubmitInput(input.into())) }
    pub async fn resume_continue(&self) -> Result<()> { self.send(ControllerCommand::ResumeContinue) }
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

    pub async fn compact_structured(
        &self,
        target_tokens: Option<usize>,
        keep_recent: Option<usize>,
        request_id: Option<String>,
    ) -> Result<qioqio_daemon::DaemonCompactOutcome> {
        let (reply, rx) = oneshot::channel();
        self.actor_tx
            .send(ActorMessage::CompactStructured {
                target_tokens,
                keep_recent,
                request_id,
                reply,
            })
            .map_err(|_| anyhow!("controller already shut down"))?;
        rx.await.map_err(|_| anyhow!("controller dropped compact reply"))?
    }

    pub async fn rollback_to_head(
        &self,
        target: Option<EventId>,
    ) -> Result<crate::interactive::history::RollbackResult> {
        let (reply, rx) = oneshot::channel();
        self.actor_tx
            .send(ActorMessage::RollbackToHead { target, reply })
            .map_err(|_| anyhow!("controller already shut down"))?;
        rx.await.map_err(|_| anyhow!("controller dropped rollback reply"))?
    }

    pub fn write_lock(&self) -> Option<Arc<qioqio_core::SessionWriteLock>> {
        self.shared_write_lock
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub async fn resolve_interception(&self, banner: InterceptionBanner, choice: InterceptionChoice) -> Result<String> {
        let (reply, rx) = oneshot::channel();
        self.actor_tx.send(ActorMessage::ResolveInterception { banner, choice, reply }).map_err(|_| anyhow!("controller already shut down"))?;
        rx.await.map_err(|_| anyhow!("controller dropped interception reply"))?
    }

    /// Answers a [`ControllerEvent::RepairConfirmRequested`] prompt.
    pub fn resolve_repair(&self, accept: bool) -> Result<()> {
        self.send(ControllerCommand::ResolveRepair { accept })
    }

    /// Manually reloads managed Global + trusted Project MCP servers between turns.
    pub async fn reload_mcp(&self) -> Result<String> {
        let (tx, rx) = oneshot::channel();
        self.actor_tx
            .send(ActorMessage::ReloadMcp { reply: tx })
            .map_err(|_| anyhow!("interactive controller actor has exited"))?;
        rx.await
            .map_err(|_| anyhow!("controller dropped reload_mcp reply"))?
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
    /// Synchronously updates the shared work mode for hosted Desktop sessions so mid-turn
    /// switches (e.g. clicking "No Approvals / Full Access" while a tool is paused on HITL)
    /// take effect immediately without blocking on the active turn actor.
    pub fn set_shared_work_mode(&self, mode: qioqio_daemon::local_session::LocalWorkMode) {
        let next = match mode {
            qioqio_daemon::local_session::LocalWorkMode::Act => InteractionMode::Normal,
            qioqio_daemon::local_session::LocalWorkMode::Plan => InteractionMode::PlanMode,
            qioqio_daemon::local_session::LocalWorkMode::Auto => InteractionMode::Auto,
            qioqio_daemon::local_session::LocalWorkMode::FullAccess => InteractionMode::FullAccess,
        };
        let is_plan = matches!(mode, qioqio_daemon::local_session::LocalWorkMode::Plan);
        self.plan_plugin.set_active(is_plan);
        if let Ok(mut guard) = self.shared_mode.write() {
            *guard = next.clone();
        }
        if let Ok(telemetry) = self.shared_telemetry.read() {
            telemetry.set_plan_mode(is_plan);
            telemetry.set_work_mode(next.to_work_mode().as_str());
        }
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
    pub fn supports_local_compaction(&self) -> bool {
        self.shared_compaction_supported.load(Ordering::Relaxed)
    }
    pub fn context_window_tokens(&self) -> Option<u64> {
        self.shared_context_window
            .read()
            .ok()
            .and_then(|g| *g)
    }
    pub fn is_untrusted_repo(&self) -> bool {
        self.shared_untrusted.load(Ordering::Relaxed)
    }
    pub fn is_explicit_untrusted_repo(&self) -> bool {
        self.shared_explicit_untrusted.load(Ordering::Relaxed)
    }
    pub fn secret_redactor(&self) -> SecretRedactor {
        self.shared_redactor.clone()
    }
    pub fn prefix_guard_epochs(&self) -> Vec<u64> {
        self.shared_guards
            .read()
            .map(|g| g.iter().map(|guard| guard.epoch()).collect())
            .unwrap_or_default()
    }
    pub async fn collect_telemetry(&self) -> HarnessTelemetrySnapshot {
        let collector = self
            .shared_telemetry
            .read()
            .map(|g| Arc::clone(&g))
            .ok();
        match collector {
            Some(c) => c.collect(None).await,
            None => unreachable!("shared_telemetry is always initialized"),
        }
    }
    pub fn mux_manager(&self) -> Arc<qioqio_tools::MuxSessionManager> {
        self.shared_mux
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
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
    pub(super) stream_previews: StreamPreviews,
    pub(super) obs_tx: mpsc::UnboundedSender<SessionObservation>,
    pub(super) locale: Locale,
    pub(super) shared_locale: Arc<StdRwLock<Locale>>,
    pub(super) interaction_mode: InteractionMode,
    pub(super) pre_plan_mode: InteractionMode,
    pub(super) cli_settings: Option<super::hosted_state::HostedSessionState>,
    pub(super) hosted_assembly: Option<crate::wiring::assembly::HostedAssembly>,
    pub(super) shared_mode: Arc<StdRwLock<InteractionMode>>,
    pub(super) explicit_profile: bool,
    pub(super) mode_manually_selected: bool,
    pub(super) turn05_attempted: bool,
    pub(super) turn05_snapshot: Option<Turn05RollbackSnapshot>,
    pub(super) qioqio_home: PathBuf,
    /// True when `$QIOQIO_HOME` was supplied explicitly (gates skill telemetry persistence).
    pub(super) qioqio_home_explicit: bool,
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
    pub(super) pyrit_redteam: Option<Arc<qioqio_plugins::PyritRedteamPlugin>>,
    pub(super) context_hygiene: Option<Arc<qioqio_plugins::m05_context_hygiene::ContextHygienePlugin>>,
    pub(super) telemetry: Arc<HarnessTelemetryCollector>,
    pub(super) shared_telemetry: Arc<StdRwLock<Arc<HarnessTelemetryCollector>>>,
    pub(super) shared_mux: Arc<StdRwLock<Arc<qioqio_tools::MuxSessionManager>>>,
    pub(super) scenario_switch: Arc<ScenarioSwitchController>,
    pub(super) scenario_tx: mpsc::UnboundedSender<crate::policy::ScenarioSwitchEvent>,
    pub(super) harness_mcp_bridge: Option<Arc<crate::wiring::harness_mcp::HarnessMcpBridge>>,
    pub(super) tool_registry: Arc<StdRwLock<qioqio_core::ToolRegistry>>,
    pub(super) managed_mcp_manager: Option<qioqio_adapters::McpClientManager>,
    pub(super) managed_mcp_tools: Vec<String>,
    pub(super) proxy_source: SandboxProxySource,
    pub(super) proxy_reg_tx: ProxyObserverTx,
    pub(super) active_proxy: Option<Arc<ScopedNetProxy>>,
    pub(super) active_proxy_rx: Option<broadcast::Receiver<BlockedNetEvent>>,
    pub(super) last_m10_block: Option<(String, String)>,
    pub(super) last_turn_verified: Option<bool>,
    /// Expanded prompt of the most recently spawned turn (self-heal re-drive source).
    pub(super) last_turn_prompt: Option<String>,
    /// Event-log head captured before the most recently spawned turn; rolling back to it
    /// drops that turn's dangling `UserInput`/`ModelRequest` without touching files.
    pub(super) pre_turn_head: Option<EventId>,
    /// Armed self-heal retry for a quota-failed turn (see `session_repair`).
    pub(super) heal: Option<crate::interactive::session_repair::HealState>,
    /// Consecutive content-policy turn failures (reset on any non-policy outcome).
    pub(super) consecutive_policy_failures: u32,
    /// Head before the FIRST turn of the current policy-failure streak: the repair rollback
    /// target that guarantees none of the streak's poisoned inputs are re-sent.
    pub(super) policy_streak_target: Option<EventId>,
    pub(super) secret_redactor: SecretRedactor,
    pub(super) llm_trace: Arc<crate::policy::LlmTraceSink>,
    pub(super) persist_user_config: bool,
    pub(super) user_aux: UserAuxConfig,
    pub(super) active_scope: SettingScope,
    pub(super) run_stop_without_writes: bool,
    pub(super) snapshot_provider: Arc<dyn SnapshotCapable>,
    pub(super) has_real_snapshot_provider: bool,
    pub(super) turn_snapshots: BTreeMap<String, SnapshotId>,
    pub(super) pending_bang_outputs: Vec<String>,
    pub(super) allow_resume_continue: bool,
    pub(super) turn_started_at: Option<Instant>,
    pub(super) hud: SwarmHudState,
    pub(super) active_team_roles: Vec<String>,
    pub(super) backend_hook: Arc<dyn ControllerBackendHook>,
    pub(super) untrusted_repo: bool,
    pub(super) cli_or_env_untrusted: bool,
    pub(super) explicit_untrusted: bool,
    pub(super) profile_implied_untrusted: bool,
    pub(super) shared_untrusted: Arc<AtomicBool>,
    pub(super) shared_explicit_untrusted: Arc<AtomicBool>,
    pub(super) shared_compaction_supported: Arc<AtomicBool>,
    pub(super) shared_context_window: Arc<StdRwLock<Option<u64>>>,
    pub(super) shared_write_lock: Arc<StdRwLock<Option<Arc<qioqio_core::SessionWriteLock>>>>,
    pub(super) rate_limit_tracker: Arc<qioqio_llm::RateLimitTracker>,
    /// Set after `/rewind`, `/tree rollback`, or `RollbackToHead` so a persistent external ACP
    /// worker forces `session/new` on its next turn instead of retaining rolled-back remote memory.
    pub(super) acp_needs_session_reset: bool,
}

impl ActorState {
    pub(super) fn sync_untrusted_repo(&mut self) {
        self.explicit_untrusted =
            self.cli_or_env_untrusted || is_untrusted_user_aux(&self.user_aux);
        self.profile_implied_untrusted = is_untrusted_profile(&self.profile);
        self.untrusted_repo = self.explicit_untrusted || self.profile_implied_untrusted;
        self.shared_explicit_untrusted
            .store(self.explicit_untrusted, Ordering::Relaxed);
        self.shared_untrusted
            .store(self.untrusted_repo, Ordering::Relaxed);
        if let Some(m02) = &self.progressive_skills {
            m02.set_untrusted_repo(self.untrusted_repo);
        }
        if let Some(m10) = &self.safety_guard {
            m10.set_untrusted_repo(self.untrusted_repo);
        }
    }

    pub(super) fn emit(&self, ev: ControllerEvent) { let _ = self.event_tx.send(ev); }

    pub(super) async fn register_secrets(&self, secrets: Vec<String>) {
        if secrets.is_empty() {
            return;
        }
        self.secret_redactor.register_explicit_secrets(secrets.clone());
        if let Some(sg) = &self.safety_guard {
            sg.redactor().register_explicit_secrets(secrets).await;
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

    pub(super) async fn handle_observation(&mut self, observation: SessionObservation) -> bool {
        match observation {
            SessionObservation::Persisted(env) => {
                if matches!(
                    env.payload,
                    EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
                ) {
                    for (request_id, update) in self
                        .stream_previews
                        .flush_all(
                            &self.secret_redactor,
                            self.safety_guard.as_ref().map(|guard| guard.redactor()),
                        )
                        .await
                    {
                        self.emit(ControllerEvent::ModelStream { request_id, update });
                    }
                }
                self.handle_observed_event(env)
            }
            SessionObservation::ModelStream { request_id, update } => {
                for update in self
                    .stream_previews
                    .redact(
                        &request_id,
                        update,
                        &self.secret_redactor,
                        self.safety_guard.as_ref().map(|guard| guard.redactor()),
                    )
                    .await
                {
                    self.emit(ControllerEvent::ModelStream {
                        request_id: request_id.clone(),
                        update,
                    });
                }
                false
            }
        }
    }

    pub(super) async fn drain_observed(
        &mut self,
        obs_rx: &mut mpsc::UnboundedReceiver<SessionObservation>,
    ) {
        while let Ok(observation) = obs_rx.try_recv() {
            self.handle_observation(observation).await;
        }
    }

    pub(super) fn spawn_turn(&mut self, prompt: String) -> ActiveTurn {
        self.spawn_turn_with_metadata(prompt, BTreeMap::new())
    }

    pub(super) fn spawn_turn_with_metadata(
        &mut self,
        prompt: String,
        turn_metadata: BTreeMap<String, serde_json::Value>,
    ) -> ActiveTurn {
        let now = Instant::now();
        self.turn_started_at = Some(now);
        self.stream_previews.clear();
        self.enriching_session.set_turn_clock(Some(now));
        self.telemetry.set_active_role(self.effective_default_role.clone());
        self.telemetry.set_plan_mode(self.plan_plugin.is_active());
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = oneshot::channel();
        let is_followup = self.turn_index > 0;
        self.turn_index = self.turn_index.saturating_add(1);
        let acp_force_new_session = std::mem::take(&mut self.acp_needs_session_reset);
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
            explicit_untrusted_repo: self.explicit_untrusted,
            orchestrator: self.orchestrator.clone(),
            active_roster: self.backend_hook.active_roster(),
            llm_trace: Arc::clone(&self.llm_trace),
            hitl: Arc::clone(&self.hitl),
            safety_guard: self.safety_guard.clone(),
            interactive_limit_gate: !self.untrusted_repo
                && !self.profile.plugins.config.m10_safety_guard.fail_closed,
            turn_metadata,
            acp_force_new_session,
        };
        let history_handle = self.history_plugin.history_handle();
        tokio::spawn(async move {
            let session = rt.base_ctx.session.as_ref();
            let result = async {
                let before_turn = session.head_event().await?;
                let history_snapshot = history_handle.read().await.clone();
                let outcome = execute_turn_once(&rt, prompt, is_followup, &history_snapshot).await;
                let cancelled = rt.base_ctx.is_cancelled() || match &outcome {
                    Ok(outcome) => matches!(outcome.termination, qioqio_core::RunTermination::Cancelled),
                    Err(err) => matches!(err.downcast_ref(), Some(qioqio_core::CoreError::Cancelled)),
                };
                if outcome.is_err() || cancelled {
                    close_interrupted_tools(session, before_turn.as_ref(), cancelled).await?;
                }
                outcome
            }.await;
            let _ = done_tx.send(result);
        });
        ActiveTurn { cancel_tx, done_rx }
    }
}

pub(super) type ProxyObserverRx = mpsc::UnboundedReceiver<(Arc<ScopedNetProxy>, broadcast::Receiver<BlockedNetEvent>)>;
