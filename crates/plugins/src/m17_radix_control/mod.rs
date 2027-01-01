//! `M17` (`m17_radix_control`): Cybernetic Radix Control + Active SLAM plugin.
//!
//! - Zero manual frontier tools (`tools() -> vec![]`); Layer-1 `0ms` passive extraction in
//!   `wrap_tool_call` + incremental `$QIOQIO_FRONTIER_SINK` JSONL ingestion + `RadixFrontierSinkHandle`.
//! - Layer-2 async non-blocking short-window non-reasoning semantic mapper.
//! - 4-D `(surface, vantage)` anti-distortion conditional observations with 5 typed
//!   `ReopenTrigger` transitions (`NewIdentity`, `NewVantage`, `NewSecretOrKey`, `NewArtifact`, `EnvEpochBump`).
//! - `ObjectiveMode::{Reachability, Coverage}`, compaction-fatigue `YieldSuggested`,
//!   `.qioqio/radix_trace.jsonl` telemetry, and hot/cold `PauseGate` + `compensate_paused_duration`.

pub mod advisor;
pub mod controller;
pub mod cyber_extractor;
pub(crate) mod endpoint_map;
pub(crate) mod gating;
pub mod observer;
pub mod semantic_mapper;
pub mod shared;
pub mod sink;
pub mod state;
pub mod trace;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CompactContext, CoreResult, Durability, EventId, EventLog,
    HarnessPlugin, HookDecision, LlmProvider, ModelHookContext, PluginContext, PluginMetadata,
    StopContext, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::m10_safety_guard::Redactor;
use crate::state_bridge::{
    AssetSyncProvider, CompactionFatigueCounter, DigestAnchorProvider, FactRecallProvider,
    FrontierSinkHandle, MAX_DIGEST_ANCHOR_CHARS, PauseState, clip_digest_anchor,
};

pub use controller::{ExternalSteeringDirective, ExternalSteeringKind};
pub use observer::{
    ExtractedSignals, ExtractionContext, ExtractorMode, NewIdentitySignal, NewSurfaceSignal,
    ObservationExtractor, ObservedOutcome, ReopenSignal, now_epoch_ms,
};
pub use sink::RadixFrontierSinkHandle;
pub use state::{
    AdvisorHypothesis, ConditionDim, FrontierEntry, FrontierStatus, IdentityScope, ObjectiveMode,
    OutcomeClass, ProgressTelemetry, RADIX_STATE_SCHEMA_VERSION, RadixHudSnapshot,
    RadixSharedState, RadixStage, RadixState, ReopenTrigger, ScopedObservation, SurfaceKey,
    WorkPhase, YieldReason, compensate_paused_duration, normalize_vantage,
};
pub use trace::{RADIX_TRACE_FILENAME, RadixTraceEvent, RadixTraceSink};

pub const PLUGIN_ID: &str = "m17_radix_control";

fn default_max_compactions_before_yield() -> usize {
    4
}

fn default_max_passive_fact_recalls_per_epoch() -> usize {
    4
}

fn default_passive_fact_recall_cooldown_steps() -> usize {
    2
}

fn default_stage2_milestone_secs_single() -> u64 {
    360
}

fn default_stage2_milestone_secs_multi() -> u64 {
    540
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadixControlConfig {
    pub extractor_mode: ExtractorMode,
    pub objective_mode: ObjectiveMode,
    pub state_path: Option<PathBuf>,
    pub sink_path: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
    pub target_goals: usize,
    pub initial_verified_goals: usize,
    pub mapper_enabled: bool,
    pub mapper_min_elapsed_secs: u64,
    pub mapper_min_steps: usize,
    pub mapper_interval_steps: usize,
    pub mapper_max_input_chars: usize,
    pub stagnation_steps_nudge: usize,
    pub stage2_trigger_secs_single: u64,
    pub stage2_trigger_secs_multi: u64,
    #[serde(default = "default_stage2_milestone_secs_single")]
    pub stage2_milestone_secs_single: u64,
    #[serde(default = "default_stage2_milestone_secs_multi")]
    pub stage2_milestone_secs_multi: u64,
    pub yield_stagnation_secs_single: u64,
    pub yield_stagnation_secs_multi: u64,
    pub advisor_cooldown_secs: u64,
    pub max_advisor_calls_per_stage: u32,
    pub max_stop_retries: usize,
    pub max_nudge_chars: usize,
    #[serde(default = "default_max_compactions_before_yield")]
    pub max_compactions_before_yield: usize,
    #[serde(default = "default_max_passive_fact_recalls_per_epoch")]
    pub max_passive_fact_recalls_per_epoch: usize,
    #[serde(default = "default_passive_fact_recall_cooldown_steps")]
    pub passive_fact_recall_cooldown_steps: usize,
    #[serde(default = "default_true")]
    pub trace_enabled: bool,
    /// When enabled (via `[plugins.semantic_sieve]`), extends Layer-2 SemanticMapper to emit
    /// mechanism `semantic_cues` (feeding M15) and `work_phase` (dampening read/edit false nudges).
    #[serde(default)]
    pub semantic_sieve_cues_enabled: bool,
    #[serde(default)]
    pub untrusted_repo: bool,
    pub is_subagent: bool,
}

impl Default for RadixControlConfig {
    fn default() -> Self {
        Self {
            extractor_mode: ExtractorMode::Generic,
            objective_mode: ObjectiveMode::Reachability,
            state_path: None,
            sink_path: None,
            session_dir: None,
            target_goals: 1,
            initial_verified_goals: 0,
            mapper_enabled: true,
            mapper_min_elapsed_secs: 60,
            mapper_min_steps: 10,
            mapper_interval_steps: 6,
            mapper_max_input_chars: 12_000,
            stagnation_steps_nudge: 5,
            stage2_trigger_secs_single: 240,
            stage2_trigger_secs_multi: 360,
            stage2_milestone_secs_single: default_stage2_milestone_secs_single(),
            stage2_milestone_secs_multi: default_stage2_milestone_secs_multi(),
            yield_stagnation_secs_single: 660,
            yield_stagnation_secs_multi: 1140,
            advisor_cooldown_secs: 240,
            max_advisor_calls_per_stage: 2,
            max_stop_retries: 3,
            max_nudge_chars: 1_500,
            max_compactions_before_yield: default_max_compactions_before_yield(),
            max_passive_fact_recalls_per_epoch: default_max_passive_fact_recalls_per_epoch(),
            passive_fact_recall_cooldown_steps: default_passive_fact_recall_cooldown_steps(),
            trace_enabled: true,
            semantic_sieve_cues_enabled: false,
            untrusted_repo: false,
            is_subagent: false,
        }
    }
}

pub struct RadixControlPlugin {
    metadata: PluginMetadata,
    config: RadixControlConfig,
    shared: Arc<RadixSharedState>,
    mapper_llm: Option<Arc<dyn LlmProvider>>,
    mapper_model: Option<String>,
    advisor_llm: Option<Arc<dyn LlmProvider>>,
    advisor_model: Option<String>,
    fact_recall: Option<Arc<dyn FactRecallProvider>>,
    pause_rx: Option<watch::Receiver<PauseState>>,
    compaction_counter: Option<CompactionFatigueCounter>,
    asset_sync: Option<Arc<dyn AssetSyncProvider>>,
    redactor: Option<Arc<Redactor>>,
    extractors: Vec<Arc<dyn ObservationExtractor>>,
    sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>>,
}

impl RadixControlPlugin {
    pub fn new(config: RadixControlConfig) -> Self {
        let initial_state = RadixState::new(
            now_epoch_ms(),
            config.target_goals,
            config.initial_verified_goals,
        );
        let state_path = config.state_path.clone();
        let mut extractors: Vec<Arc<dyn ObservationExtractor>> = Vec::new();
        if config.extractor_mode == ExtractorMode::Cyber {
            extractors.push(Arc::new(cyber_extractor::CyberObservationExtractor));
        }
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "Radix Control & Active SLAM".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Zero-ceremony passive observation, conditional identity/vantage reopening, KV-cache-preserving tail nudging, async strategic advisor, PauseGate, and Active SLAM stop gate.".to_owned(),
            },
            config,
            shared: Arc::new(RadixSharedState::new(initial_state, state_path)),
            mapper_llm: None,
            mapper_model: None,
            advisor_llm: None,
            advisor_model: None,
            fact_recall: None,
            pause_rx: None,
            compaction_counter: None,
            asset_sync: None,
            redactor: None,
            extractors,
            sink_cursors: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Attaches an additional Layer-1 `0ms` [`ObservationExtractor`] adapter.
    /// Attached extractors propagate automatically to ACP `observe_external_tool`
    /// and `clone_for_subagent()`.
    pub fn with_extractor(mut self, extractor: Arc<dyn ObservationExtractor>) -> Self {
        self.extractors.push(extractor);
        self
    }

    pub fn extractor_names(&self) -> Vec<&'static str> {
        self.extractors.iter().map(|e| e.name()).collect()
    }

    pub fn with_fact_recall(mut self, provider: Arc<dyn FactRecallProvider>) -> Self {
        self.fact_recall = Some(provider);
        self
    }

    pub fn has_fact_recall(&self) -> bool {
        self.fact_recall.is_some()
    }

    pub fn with_pause_receiver(mut self, rx: watch::Receiver<PauseState>) -> Self {
        self.pause_rx = Some(rx);
        self
    }

    pub fn with_compaction_counter(mut self, counter: CompactionFatigueCounter) -> Self {
        self.compaction_counter = Some(counter);
        self
    }

    pub fn with_asset_sync(mut self, provider: Arc<dyn AssetSyncProvider>) -> Self {
        self.asset_sync = Some(provider);
        self
    }

    pub fn has_asset_sync(&self) -> bool {
        self.asset_sync.is_some()
    }

    /// Passive shadow-observation entry point for external (ACP) executors.
    /// Feeds a completed external tool call directly into the same Layer-1 observer
    /// and Layer-2 async SemanticMapper used by Native `wrap_tool_call`.
    pub async fn observe_external_tool(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: &ToolCallSpec,
        output: &ToolOutput,
    ) {
        if !self.config.is_subagent {
            self.sync_head_event_id(ctx).await;
        }
        observer::observe_tool_call(
            &self.shared,
            &self.sink_cursors,
            self.config.extractor_mode,
            &self.extractors,
            self.config.sink_path.as_ref(),
            self.config.is_subagent,
            tool_ctx,
            call,
            output,
        );
        semantic_mapper::maybe_spawn_mapper(
            &self.config,
            &self.shared,
            self.mapper_llm.as_ref(),
            self.mapper_model.as_deref(),
        );
    }

    /// Evaluates whether M17 currently has a steering/nudge, passive-read validation pivot,
    /// strategic advisor directive, or M15 semantic-cue recall to inject into an external
    /// (ACP) session, reusing the exact `controller::handle_before_model` state machine.
    pub async fn evaluate_external_steering(
        &self,
        ctx: &PluginContext,
        user_goal: &str,
    ) -> CoreResult<Option<String>> {
        Ok(self
            .evaluate_external_steering_typed(ctx, user_goal, None)
            .await?
            .map(|d| d.message))
    }

    /// Typed variant of [`Self::evaluate_external_steering`] returning the structured
    /// [`ExternalSteeringKind`] and supporting a higher minimum stagnation threshold for
    /// interruptive external-agent turns without mutating M17 backoff prematurely.
    pub async fn evaluate_external_steering_typed(
        &self,
        ctx: &PluginContext,
        user_goal: &str,
        min_stagnation_steps: Option<usize>,
    ) -> CoreResult<Option<ExternalSteeringDirective>> {
        if self.config.is_subagent {
            return Ok(None);
        }
        self.sync_head_event_id(ctx).await;
        let mut messages = vec![qioqio_core::ChatMessage::user(user_goal.to_owned())];
        let tools = Vec::new();
        let mut visible_tool_mask = None;
        let pinned_constraints = Vec::new();
        let step = self.shared.read_state(|s| s.telemetry.total_steps);
        let mut model_ctx = ModelHookContext {
            step,
            static_system_prefix: "",
            messages: &mut messages,
            tools: &tools,
            visible_tool_mask: &mut visible_tool_mask,
            pinned_constraints: &pinned_constraints,
            role: "worker",
        };
        let (decision, kind_opt) = controller::handle_before_model_classified(
            &self.config,
            &self.shared,
            self.advisor_llm.as_ref(),
            self.advisor_model.as_deref(),
            self.fact_recall.as_ref(),
            self.pause_rx.as_ref(),
            self.compaction_counter.as_ref(),
            self.asset_sync.as_ref(),
            ctx,
            &mut model_ctx,
            min_stagnation_steps,
        )
        .await?;
        let injected: Vec<String> = messages
            .into_iter()
            .skip(1)
            .map(|m| m.content)
            .filter(|c| !c.trim().is_empty())
            .collect();
        if !injected.is_empty() {
            return Ok(Some(ExternalSteeringDirective {
                kind: kind_opt.unwrap_or(ExternalSteeringKind::StagnationNudge {
                    stagnation_steps: self.shared.read_state(|s| s.telemetry.stagnation_steps),
                    repeat_count: 0,
                }),
                message: injected.join("\n\n"),
            }));
        }
        if let HookDecision::Block { reason } = decision {
            return Ok(Some(ExternalSteeringDirective {
                kind: ExternalSteeringKind::StopBlock,
                message: format!("[Radix M17 Stop/Block] {reason}"),
            }));
        }
        Ok(None)
    }

    pub fn with_redactor(mut self, redactor: Arc<Redactor>) -> Self {
        self.redactor = Some(redactor);
        self
    }

    pub fn with_mapper_llm(
        mut self,
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
    ) -> Self {
        self.mapper_llm = Some(provider);
        self.mapper_model = Some(model.into());
        self
    }

    pub fn with_advisor_llm(
        mut self,
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
    ) -> Self {
        self.advisor_llm = Some(provider);
        self.advisor_model = Some(model.into());
        self
    }

    /// Returns a compact summary of heavily-attempted surfaces and recently delivered
    /// strategic advisor hypotheses so external supervisors (e.g. M09 reasoning supervisor)
    /// avoid steering the agent back into already-exhausted directions.
    pub fn supervisor_context_summary(&self) -> Option<String> {
        self.shared
            .read_state(|s| s.format_supervisor_constraints(1_200))
    }

    /// Attaches an optional `SemanticSieve` handle: enables extended `semantic_cues` +
    /// `work_phase` mapping in Layer-2 `SemanticMapper` and uses the sieve LLM as fallback
    /// `mapper_llm` if no dedicated mapper provider was configured.
    pub fn with_semantic_sieve(
        mut self,
        handle: crate::semantic_sieve::SemanticSieveHandle,
        enable_mapper_cues: bool,
    ) -> Self {
        self.config.semantic_sieve_cues_enabled = enable_mapper_cues;
        if enable_mapper_cues && self.mapper_llm.is_none() {
            self.mapper_llm = Some(handle.llm);
            self.mapper_model = Some(handle.model);
        }
        self
    }

    /// Returns a [`FrontierSinkHandle`] wired directly to this plugin's shared state, trace sink,
    /// and optional `M16` [`AssetSyncProvider`].
    pub fn frontier_sink_handle(&self) -> Arc<dyn FrontierSinkHandle> {
        Arc::new(RadixFrontierSinkHandle::new(
            Arc::clone(&self.shared),
            self.asset_sync.clone(),
        ))
    }

    /// Creates a subagent handle sharing the parent's live `Arc<RadixSharedState>` and
    /// `$QIOQIO_FRONTIER_SINK` cursor, while disabling leaf advisor spawning and stop gating.
    pub fn clone_for_subagent(&self) -> Self {
        let mut cfg = self.config.clone();
        cfg.is_subagent = true;
        Self {
            metadata: self.metadata.clone(),
            config: cfg,
            shared: Arc::clone(&self.shared),
            mapper_llm: self.mapper_llm.clone(),
            mapper_model: self.mapper_model.clone(),
            advisor_llm: None,
            advisor_model: None,
            fact_recall: None,
            pause_rx: self.pause_rx.clone(),
            compaction_counter: None,
            asset_sync: None,
            redactor: self.redactor.clone(),
            extractors: self.extractors.clone(),
            sink_cursors: Arc::clone(&self.sink_cursors),
        }
    }

    pub fn config(&self) -> &RadixControlConfig {
        &self.config
    }

    pub fn shared_state(&self) -> Arc<RadixSharedState> {
        Arc::clone(&self.shared)
    }

    pub fn hud_snapshot(&self) -> RadixHudSnapshot {
        self.shared.hud_snapshot()
    }

    pub fn abort_background_tasks(&self) {
        self.shared.set_cancelled(true);
    }

    fn resolve_state_path(&self, ctx: &PluginContext, start_env: &BTreeMap<String, String>) -> PathBuf {
        if let Some(val) = start_env
            .get("QIOQIO_RADIX_STATE_PATH")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(val);
        }
        if let Some(p) = self
            .config
            .state_path
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return p.clone();
        }
        if let Some(val) = std::env::var_os("QIOQIO_RADIX_STATE_PATH").filter(|v| !v.is_empty()) {
            return PathBuf::from(val);
        }
        if let Some(sdir) = self.resolve_session_dir(start_env) {
            return sdir.join("radix_state.json");
        }
        if self.config.untrusted_repo {
            return std::env::temp_dir()
                .join("qioqio-radix-untrusted")
                .join(format!("{}.json", ctx.session_id));
        }
        ctx.workspace_root.join(".qioqio").join("radix_state.json")
    }

    fn resolve_session_dir(&self, start_env: &BTreeMap<String, String>) -> Option<PathBuf> {
        if let Some(val) = start_env
            .get("QIOQIO_SESSION_DIR")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(val));
        }
        self.config
            .session_dir
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .cloned()
    }

    async fn sync_head_event_id(&self, ctx: &PluginContext) {
        if let Ok(Some(head)) = ctx.event_log.head().await {
            let head_str = head.as_str().to_owned();
            self.shared.write_state(|state| {
                state.last_head_event_id = Some(head_str);
            });
        }
    }
}

fn archive_rolled_back_state_file(state_path: &Path, now_ms: u64) -> Option<PathBuf> {
    if !state_path.is_file() {
        return None;
    }
    let parent = state_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = state_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("radix_state");
    let ext = state_path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("json");
    let backup = parent.join(format!("{stem}.pre_rollback.{now_ms}.{ext}"));
    match std::fs::rename(state_path, &backup) {
        Ok(()) => Some(backup),
        Err(err) => {
            tracing::warn!(
                path = %state_path.display(),
                error = %err,
                "failed archiving rolled-back radix state file"
            );
            None
        }
    }
}

async fn is_lineage_rolled_back(
    event_log: &dyn EventLog,
    prev_head_id: &str,
    current_head: Option<&EventId>,
) -> bool {
    match current_head {
        Some(curr) => {
            if curr.as_str() == prev_head_id {
                return false;
            }
            match event_log.lineage(curr).await {
                Ok(lineage) => !lineage.iter().any(|ev| ev.id.as_str() == prev_head_id),
                Err(_) => false,
            }
        }
        None => event_log
            .all_events()
            .await
            .map(|all| !all.is_empty())
            .unwrap_or(false),
    }
}

fn parse_env_usize(env: &BTreeMap<String, String>, key: &str) -> Option<usize> {
    env.get(key)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
}

fn parse_env_u32(env: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    env.get(key)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
        })
}

fn parse_env_string(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
}

fn parse_primary_hosts_env(env: &BTreeMap<String, String>) -> Vec<String> {
    parse_env_string(env, "QIOQIO_RADIX_PRIMARY_HOSTS")
        .map(|raw| {
            raw.split([',', ';', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_metadata_usize(meta: &BTreeMap<String, Value>, key: &str) -> Option<usize> {
    meta.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

#[async_trait]
impl HarnessPlugin for RadixControlPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if self.config.is_subagent {
            return Ok(HookDecision::Continue);
        }

        let state_path = self.resolve_state_path(ctx, &start.env);
        self.shared.set_state_path(state_path.clone());
        self.shared.set_plugin_context(Some(ctx.clone()));

        let session_dir = self.resolve_session_dir(&start.env);
        let trace_sink = trace::resolve_trace_path(
            self.config.trace_enabled,
            self.config.untrusted_repo,
            session_dir.as_deref(),
            Some(&state_path),
            &ctx.workspace_root,
            &ctx.work_dir,
        )
        .map(|p| RadixTraceSink::new(p, self.redactor.clone()));
        self.shared.set_trace_sink(trace_sink);

        let target_goals = parse_env_usize(&start.env, "QIOQIO_RADIX_TARGET_GOALS")
            .or_else(|| parse_metadata_usize(&start.metadata, "target_flags"))
            .or_else(|| parse_metadata_usize(&ctx.metadata, "target_flags"))
            .unwrap_or(self.config.target_goals);
        let initial_verified = parse_env_usize(&start.env, "QIOQIO_RADIX_INITIAL_VERIFIED_GOALS")
            .unwrap_or(self.config.initial_verified_goals);
        let env_requeue = parse_env_u32(&start.env, "QIOQIO_RADIX_REQUEUE_COUNT");
        let primary_hosts = parse_primary_hosts_env(&start.env);
        let env_epoch = parse_env_string(&start.env, "QIOQIO_RADIX_ENV_EPOCH")
            .or_else(|| parse_env_string(&start.env, "QIOQIO_ENV_EPOCH"));
        let now_ms = self.shared.now_ms();

        let current_head = ctx.event_log.head().await.ok().flatten();
        let current_head_str = current_head.as_ref().map(|h| h.as_str().to_owned());

        let mut loaded = match RadixState::load_if_exists(&state_path) {
            Ok(opt) => opt,
            Err(err) => {
                tracing::warn!(path = %state_path.display(), error = %err, "ignoring corrupted radix_state.json");
                None
            }
        };

        let prev_head_id = loaded
            .as_ref()
            .and_then(|s| s.last_head_event_id.clone())
            .or_else(|| self.shared.read_state(|s| s.last_head_event_id.clone()));
        let mut rolled_back_from: Option<(String, Option<PathBuf>)> = None;
        if let Some(prev_head) = prev_head_id
            && is_lineage_rolled_back(ctx.event_log.as_ref(), &prev_head, current_head.as_ref())
                .await
        {
            let backup = archive_rolled_back_state_file(&state_path, now_ms);
            tracing::info!(
                previous_head = %prev_head,
                current_head = ?current_head_str,
                archived_state = ?backup,
                "M17 detected event-log lineage rollback; archived stale radix state and reset cleanly"
            );
            loaded = None;
            rolled_back_from = Some((prev_head, backup));
        }
        let was_rolled_back = rolled_back_from.is_some();

        let trigger_requeue_advisor = self.shared.write_state(|state| {
            if let Some(prev) = loaded {
                let restarted_prior = prev.telemetry.total_steps > 0;
                let prev_env_epoch = prev.telemetry.last_env_epoch.clone();
                let was_suspended = prev.telemetry.suspend_requested;
                let has_restored_progress =
                    !prev.observations.is_empty() || !prev.frontier.is_empty();
                let preserve_active_stage = matches!(
                    prev.telemetry.stage,
                    RadixStage::Stage1Fast | RadixStage::Stage2AdvisorActive
                ) && (was_suspended
                    || (env_requeue.is_none() && has_restored_progress));

                *state = prev;
                state.telemetry.suspend_requested = false;

                if let Some(rq) = env_requeue {
                    state.telemetry.requeue_count = state.telemetry.requeue_count.max(rq);
                } else if !was_suspended && restarted_prior {
                    state.telemetry.requeue_count = state.telemetry.requeue_count.saturating_add(1);
                }

                let same_env_epoch = env_epoch.is_some() && prev_env_epoch == env_epoch;
                let env_epoch_changed =
                    env_epoch.is_some() && prev_env_epoch.is_some() && prev_env_epoch != env_epoch;
                if env_epoch_changed || (!was_suspended && restarted_prior && !same_env_epoch) {
                    state.mark_ephemeral_identities_stale();
                    state.local_tunnels.clear();
                }

                if preserve_active_stage {
                    // Exact-lineage resume: preserve Stage1Fast | Stage2AdvisorActive and compensate
                    // any elapsed cold-suspend duration so stagnation/advisor clocks stay accurate.
                    if let Some(paused_at) = state.telemetry.paused_at_ms.take() {
                        let delta_ms = now_ms.saturating_sub(paused_at);
                        compensate_paused_duration(state, delta_ms);
                    }
                    state.ensure_milestone_clock(now_ms);
                    state.telemetry.stagnation_steps = 0;
                    state.telemetry.stagnation_secs =
                        now_ms.saturating_sub(state.telemetry.last_progress_ms) / 1000;
                    state.telemetry.milestone_stagnation_secs =
                        now_ms.saturating_sub(state.telemetry.last_milestone_ms) / 1000;
                    state.telemetry.consecutive_goal_rejections = 0;
                    state.telemetry.consecutive_transient_errors = 0;
                    state.telemetry.yield_requested = false;
                    state.telemetry.yield_reason = None;
                } else {
                    state.telemetry.stage = RadixStage::Stage1Fast;
                    state.telemetry.stage2_entered_ms = None;
                    state.telemetry.advisor_absorbed_ms = None;
                    state.telemetry.advisor_invocations = 0;
                    state.telemetry.last_advisor_call_ms = None;
                    state.telemetry.stagnation_steps = 0;
                    state.telemetry.stagnation_secs = 0;
                    state.telemetry.milestone_stagnation_secs = 0;
                    state.telemetry.consecutive_goal_rejections = 0;
                    state.telemetry.consecutive_transient_errors = 0;
                    state.telemetry.last_progress_ms = now_ms;
                    state.telemetry.last_milestone_ms = now_ms;
                    state.telemetry.started_at_ms = now_ms;
                    state.telemetry.paused_at_ms = None;
                    state.telemetry.yield_requested = false;
                    state.telemetry.yield_reason = None;
                }
            } else {
                if was_rolled_back {
                    *state = RadixState::new(now_ms, target_goals, initial_verified);
                } else if state.telemetry.total_steps == 0 {
                    state.telemetry.last_progress_ms = now_ms;
                    state.telemetry.last_milestone_ms = now_ms;
                    state.telemetry.started_at_ms = now_ms;
                } else {
                    state.ensure_milestone_clock(now_ms);
                }
                if let Some(rq) = env_requeue {
                    state.telemetry.requeue_count = state.telemetry.requeue_count.max(rq);
                }
            }

            state.last_head_event_id = current_head_str.clone();
            state.set_primary_hosts(primary_hosts);
            if env_epoch.is_some() {
                state.telemetry.last_env_epoch = env_epoch;
            }

            if self.config.objective_mode == ObjectiveMode::Coverage && target_goals == 0 {
                state.telemetry.target_goals = 0;
            } else if target_goals > 0 {
                state.telemetry.target_goals = target_goals;
            }
            state.telemetry.verified_goals =
                state.telemetry.verified_goals.max(initial_verified);
            state.recompute_frontier_counts();
            state.telemetry.requeue_count >= 1
        });

        self.shared.set_cancelled(false);
        self.shared.clear_platform_hint_state();
        self.shared.reset_alert_streaks();
        self.shared.reset_recall_state();
        self.shared
            .advisor_terminal_no_items
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .stage2_notice_pending
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .fatigue_directive_emitted
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared.reset_nudge_backoff();

        if let Some(provider) = &self.asset_sync {
            match provider.pull_startup_context(ctx, 32).await {
                Ok(items) if !items.is_empty() => {
                    let count = items.len();
                    self.shared.write_state(|state| {
                        for item in items {
                            let status = match item.status.trim().to_ascii_lowercase().as_str() {
                                "verified" => FrontierStatus::Explored,
                                "deferred" => FrontierStatus::Deferred,
                                "failed" => FrontierStatus::Blocked,
                                _ => FrontierStatus::Unexplored,
                            };
                            let cond = item
                                .scope_dims
                                .first()
                                .map(String::as_str)
                                .unwrap_or("asset_sync");
                            if item.kind.eq_ignore_ascii_case("surface") {
                                state.upsert_frontier_entry_status_with_mode(
                                    &item.title,
                                    cond,
                                    &item.vantage,
                                    80,
                                    status,
                                    now_ms,
                                    false,
                                );
                            } else if status == FrontierStatus::Explored {
                                state.record_verified_asset_with_mode(&item.title, now_ms, false);
                            }
                        }
                        state.recompute_frontier_counts();
                    });
                    self.shared.emit_state_trace(
                        "asset_sync",
                        "",
                        json!({ "phase": "startup", "pulled": count }),
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "M16 pull_startup_context failed");
                }
            }
        }

        if let Some((prev_head, backup)) = rolled_back_from {
            self.shared.emit_state_trace(
                "rollback_reset",
                "",
                json!({
                    "previous_head": prev_head,
                    "current_head": current_head_str,
                    "archived_path": backup.as_ref().map(|p| p.display().to_string()),
                }),
            );
        }

        self.shared.persist();

        if trigger_requeue_advisor {
            advisor::maybe_spawn_advisor(
                &self.config,
                &self.shared,
                self.advisor_llm.as_ref(),
                self.advisor_model.as_deref(),
                true,
            );
        }

        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if !self.config.is_subagent {
            self.sync_head_event_id(ctx).await;
        }
        controller::handle_before_model(
            &self.config,
            &self.shared,
            self.advisor_llm.as_ref(),
            self.advisor_model.as_deref(),
            self.fact_recall.as_ref(),
            self.pause_rx.as_ref(),
            self.compaction_counter.as_ref(),
            self.asset_sync.as_ref(),
            ctx,
            model_ctx,
        )
        .await
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let output = next.call(call.clone()).await?;
        if !self.config.is_subagent {
            self.sync_head_event_id(ctx).await;
        }
        observer::observe_tool_call(
            &self.shared,
            &self.sink_cursors,
            self.config.extractor_mode,
            &self.extractors,
            self.config.sink_path.as_ref(),
            self.config.is_subagent,
            tool_ctx,
            &call,
            &output,
        );
        semantic_mapper::maybe_spawn_mapper(
            &self.config,
            &self.shared,
            self.mapper_llm.as_ref(),
            self.mapper_model.as_deref(),
        );
        Ok(output)
    }

    async fn pre_compact(
        &self,
        _ctx: &PluginContext,
        _compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        if !self.config.is_subagent {
            self.shared.reset_recall_epoch();
        }
        Ok(HookDecision::Continue)
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if !self.config.is_subagent {
            self.sync_head_event_id(ctx).await;
        }
        controller::handle_on_stop(&self.config, &self.shared, ctx, stop_ctx).await
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if !self.config.is_subagent {
            self.shared.set_cancelled(true);
            self.sync_head_event_id(ctx).await;
            if let Some(provider) = &self.asset_sync {
                let items = controller::collect_sync_assets(&self.shared);
                if !items.is_empty() {
                    match provider.sync_frontier_assets(ctx, &items).await {
                        Ok(rep) => {
                            self.shared.emit_state_trace(
                                "asset_sync",
                                "",
                                json!({
                                    "phase": "after_agent",
                                    "upserted": rep.upserted_ids.len(),
                                    "skipped": rep.skipped,
                                }),
                            );
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "M16 sync_frontier_assets in after_agent failed");
                        }
                    }
                }
            }
            self.shared.persist();
        }
        Ok(())
    }
}

#[async_trait]
impl DigestAnchorProvider for RadixControlPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>> {
        // Sync high-signal frontier entries, verified assets, and non-secret identities into M16
        // Asset Space right during compaction so M16's Session Anchor (and optional SemanticSieve
        // reranker) preserves structured state even when the agent has not called `asset_write`.
        if !self.config.is_subagent
            && let Some(provider) = &self.asset_sync
        {
            let items = controller::collect_sync_assets(&self.shared);
            if !items.is_empty() {
                let _ = provider.sync_frontier_assets(ctx, &items).await;
            }
        }
        let rendered = self.shared.read_state(|s| {
            if s.telemetry.total_steps == 0
                && s.frontier.is_empty()
                && s.identities.len() <= 1
                && s.verified_assets.is_empty()
            {
                return None;
            }
            let ids: Vec<&str> = s
                .identities
                .iter()
                .filter(|i| !i.stale)
                .map(|i| i.id.as_str())
                .collect();
            let mut out = format!(
                "[Radix M17 Anchor] stage={}, epoch={}, goals={}/{}, identities=[{}]",
                s.telemetry.stage.as_str(),
                s.telemetry.progress_epoch,
                s.telemetry.verified_goals,
                s.telemetry.target_goals,
                ids.join(", "),
            );
            let open = s.prioritized_open_frontier(6);
            if !open.is_empty() {
                out.push_str("\nOpen/Reopened frontier:");
                for entry in open {
                    let tag = if entry.status == FrontierStatus::Reopened {
                        "REOPENED"
                    } else {
                        "open"
                    };
                    if entry.vantage.is_empty() {
                        let _ = write!(out, "\n- [{tag} p={}] {} [{}]", entry.priority, entry.surface, entry.condition);
                    } else {
                        let _ = write!(out, "\n- [{tag} p={}] {} [{} @ {}]", entry.priority, entry.surface, entry.condition, entry.vantage);
                    }
                }
            }
            if !s.verified_assets.is_empty() {
                let tail: Vec<&str> = s
                    .verified_assets
                    .iter()
                    .rev()
                    .take(4)
                    .map(String::as_str)
                    .collect();
                let _ = write!(out, "\nVerified assets: {}", tail.join(", "));
            }
            Some(clip_digest_anchor(&out, MAX_DIGEST_ANCHOR_CHARS))
        });
        Ok(rendered)
    }
}
