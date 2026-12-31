//! Decentralized Rust Frontier Slice Pump (`FrontierPump`) for `M11` + `M14`.
//!
//! Deterministic IoC slice scheduler:
//! 1. Pops Top-K eligible cells from `M14::FrontierMatrix` (concurrent `K` for non-mutating
//!    probes; strictly serial `K = 1` when the top cell carries state-mutating side effects).
//! 2. Spawns 0-history stateless workers sharing the exact `static_system_prefix` (100% KV-cache
//!    hit), receiving ONLY `<frontier_probe_slice>` (target `URI × Dimension`, global
//!    `ProtocolInvariant`s, objective `EvidenceRecord`s, and `already_tried_scopes`).
//! 3. Commits structured `EvidenceRecord`s, `ProtocolInvariant`s, `$QIOQIO_FRONTIER_SINK` deltas,
//!    and zero-free-text `FrontierCellUpdate`s back to `M14`, then destroys worker context.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use qioqio_core::{
    AgentId, AgentTask, BlackboardStore, BudgetLimits, CoreError, CoreResult,
    DefaultSessionState, EventLog, ExecutionContext, ExecutorKindTag,
    ExecutorRegistry, HarnessEngine, InMemoryEventLog, PluginManager, ReasoningEffort, SessionId,
    SessionState, TaskId, TokenUsage, ToolContext,
};
use qioqio_tools::SubagentStrategy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::m02_progressive_skills::{PLUGIN_ID as M02_PLUGIN_ID, StaticSkillCommandGuardPlugin};
use crate::m04_state_blackboard::PLUGIN_ID as M04_PLUGIN_ID;
use crate::m14_frontier_ledger::alias_overlay::load_surface_alias_overlays;
use crate::m14_frontier_ledger::artifacts::{
    ARTIFACTS_DIR_ENV_VAR, ensure_artifacts_dir, load_artifacts_for_host,
};
use crate::m14_frontier_ledger::dimensions::extract_target_host;
use crate::m14_frontier_ledger::lease_host::{
    DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS, load_live_verified_assets,
};
use crate::m14_frontier_ledger::ledger::{load_active_evidence, load_protocol_invariants};
use crate::m14_frontier_ledger::matrix::{
    DEFAULT_CIRCUIT_BREAKER_STRIKES, FrontierCell, FrontierCellState, FrontierMatrix,
};
use crate::m14_frontier_ledger::policy::FrontierWavePhase;
use crate::m14_frontier_ledger::curation::{
    DEFAULT_SLICE_CURATION_LIMIT, load_curations_for_target,
};
use crate::m14_frontier_ledger::sink::DEFAULT_SINK_DIMENSIONS;
use crate::m14_frontier_ledger::{FrontierLedgerPlugin, PLUGIN_ID as M14_PLUGIN_ID};

use super::delegate::SubagentScopePlugin;
pub use super::frontier_pump_commit::PumpFrontierWaveTool;
use super::frontier_pump_commit::{
    ProbeCommitContext, commit_probe_verdict, flush_probe_sink_before_cleanup,
    load_fallback_core_facts, probe_log_has_zero_exit,
};
use super::frontier_pump_gear::{
    FocusEscalationConfig, FrontierInferenceProfiles, SlotGear, SlotGearController,
    wait_for_safe_probe_deadline,
};
pub use super::frontier_pump_slice::{
    MAX_PROBE_SLICE_CHARS, ProbeArtifactInput, ProbeExpectedJson, ProbeFactInput,
    ProbeInvariantInput, ProbeRuntimeGuardPlugin, ProbeVerdict, compute_soft_wrap_after_secs,
    has_valid_json_object, has_valid_probe_verdict_json, parse_probe_verdict,
    probe_verdict_schema_compact, render_probe_slice_prompt, render_probe_slice_prompt_for_phase,
    render_probe_slice_prompt_with_budget, render_probe_slice_prompt_with_facts,
    render_probe_slice_prompt_with_invariants, render_probe_slice_prompt_with_workdir,
};
use super::frontier_pump_slice::resolve_probe_evidence_id;
use super::reasoning_imprint::{
    SliceImprintSeedInput, apply_probe_runtime_options, build_slice_imprint_seeds,
};
use super::slice_layout::build_slice_projection_config;
use super::steering::FocusSteeringRegistry;
pub use super::slice_projection::{
    DEFAULT_EVIDENCE_CLIP_CHARS, DEFAULT_MAX_PROBE_SLICE_BYTES, DEFAULT_PROBE_EXTENSION_STEPS,
    DEFAULT_PROBE_EXTENSION_TIMEOUT_SECS, DEFAULT_PROBE_MAX_EXTENSIONS, IsolatedWorkerDir,
    ProbeExtensionState, ProbeLiveSinkHook, ProbeProgressTracker, SHARED_WORKSPACE_ENV_VAR,
    SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
    render_probe_slice_structured_bundled, render_probe_slice_structured_with_brief,
    render_probe_slice_structured_with_context, render_probe_slice_structured_with_overlays,
    render_probe_slice_structured_with_workspace, resolve_shared_workspace_dir,
};
use super::types::{MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID};

pub const DEFAULT_FRONTIER_PUMP_CONCURRENCY: usize = 3;
pub const DEFAULT_FRONTIER_PROBE_MAX_STEPS: usize = 6;
pub const DEFAULT_FRONTIER_PROBE_TIMEOUT_SECS: u64 = 60;

fn default_max_probe_slice_chars() -> usize { DEFAULT_MAX_PROBE_SLICE_BYTES }
fn default_extension_steps() -> usize { DEFAULT_PROBE_EXTENSION_STEPS }
fn default_extension_timeout_secs() -> u64 { DEFAULT_PROBE_EXTENSION_TIMEOUT_SECS }
fn default_max_extensions() -> u8 { DEFAULT_PROBE_MAX_EXTENSIONS }
fn default_true() -> bool { true }
fn default_evidence_clip_chars() -> usize { DEFAULT_EVIDENCE_CLIP_CHARS }
fn default_lease_health_timeout_ms() -> u64 { DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierPumpConfig {
    pub default_concurrency: usize,
    pub default_max_steps_per_probe: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_model: Option<String>,
    pub probe_reasoning_effort: ReasoningEffort,
    pub probe_timeout_secs: u64,
    pub circuit_breaker_strikes: u32,
    #[serde(default = "default_max_probe_slice_chars")]
    pub max_probe_slice_chars: usize,
    #[serde(default = "default_extension_steps")]
    pub extension_steps: usize,
    #[serde(default = "default_extension_timeout_secs")]
    pub extension_timeout_secs: u64,
    #[serde(default = "default_max_extensions")]
    pub max_extensions: u8,
    #[serde(default = "default_true")]
    pub isolate_worker_cwd: bool,
    #[serde(default = "default_evidence_clip_chars")]
    pub evidence_clip_chars: usize,
    #[serde(default = "default_lease_health_timeout_ms")]
    pub lease_health_check_timeout_ms: u64,
    #[serde(default)]
    pub inference_profiles: FrontierInferenceProfiles,
    #[serde(default)]
    pub focus_escalation: FocusEscalationConfig,
}

impl Default for FrontierPumpConfig {
    fn default() -> Self {
        Self {
            default_concurrency: DEFAULT_FRONTIER_PUMP_CONCURRENCY,
            default_max_steps_per_probe: DEFAULT_FRONTIER_PROBE_MAX_STEPS,
            probe_model: None,
            probe_reasoning_effort: ReasoningEffort::Low,
            probe_timeout_secs: DEFAULT_FRONTIER_PROBE_TIMEOUT_SECS,
            circuit_breaker_strikes: DEFAULT_CIRCUIT_BREAKER_STRIKES,
            max_probe_slice_chars: DEFAULT_MAX_PROBE_SLICE_BYTES,
            extension_steps: DEFAULT_PROBE_EXTENSION_STEPS,
            extension_timeout_secs: DEFAULT_PROBE_EXTENSION_TIMEOUT_SECS,
            max_extensions: DEFAULT_PROBE_MAX_EXTENSIONS,
            isolate_worker_cwd: true,
            evidence_clip_chars: DEFAULT_EVIDENCE_CLIP_CHARS,
            lease_health_check_timeout_ms: DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS,
            inference_profiles: FrontierInferenceProfiles::default(),
            focus_escalation: FocusEscalationConfig::default(),
        }
    }
}

/// Runtime options passed by `FrontierDriver` per wave (supporting annealing & escalation).
#[derive(Clone, Debug, Default)]
pub struct FrontierWaveOptions {
    pub concurrency: Option<usize>,
    pub max_steps_per_probe: Option<usize>,
    pub freeze_inferred: bool,
    pub reasoning_effort_override: Option<ReasoningEffort>,
    pub model_override: Option<String>,
    pub initial_gear: SlotGear,
    pub focus_slot_limiter: Option<Arc<Semaphore>>,
    /// Sibling ready cells on the same local cohesive carrier bundled into this Focus slot.
    pub bundled_cells: Vec<FrontierCell>,
    /// Authoritative outer mission goal / verification contract propagated to cold workers.
    pub mission_context: Option<Arc<str>>,
    /// Optional outer wall-clock ceiling (seconds) clamping Probe/Focus slot lifetimes so a single
    /// long Focus worker leaves headroom for Synthesizer curation before round budget exhaustion.
    pub max_wall_secs_cap: Option<u64>,
    /// Marks the initial resumed wave when starting from a non-empty persisted `M14` ledger so
    /// skill-declared `SessionResume` imprints activate once on resume.
    pub is_resumed_session: bool,
    /// Shared registry enabling event-driven mid-run `<steering_delta>` delivery to active slots.
    pub steering_registry: Option<Arc<FocusSteeringRegistry>>,
    /// Summaries (e.g. `"(surface_key, aspect)"`) of sibling slots currently in flight so
    /// concurrent workers avoid duplicating parallel work.
    pub active_sibling_slots: Vec<String>,
    /// Optional persistent cross-round shared workspace surfaced via `$QIOQIO_SHARED_WORKSPACE`
    /// while each worker still runs in its own ephemeral `lane-<safe_tag>/` scratch directory.
    pub shared_workspace: Option<PathBuf>,
    /// Optional lane identifier prefix (e.g. `"slot-1"`) used to create non-clobbering
    /// `lane-<safe_tag>/` scratch directories under `<base>/.qioqio/worker_scratch/`.
    pub lane_tag: Option<String>,
    /// Optional shared epoch counter incremented on external graceful wrap-up signals (`SIGUSR1`),
    /// forcing in-flight slots to commit their final JSON handoff cleanly without killing live streams.
    pub external_wrapup_epoch: Option<Arc<std::sync::atomic::AtomicU64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeSliceOutcome {
    pub surface_key: String,
    pub dimension: String,
    pub new_state: FrontierCellState,
    #[serde(default)]
    pub effective_priority: f64,
    #[serde(default)]
    pub zero_gain_streak: u32,
    pub evidence_event_id: String,
    pub verified_facts_added: usize,
    #[serde(default)]
    pub invariants_added: usize,
    pub reopened_cells: usize,
    pub circuit_broken: bool,
    #[serde(default)]
    pub rejected_duplicate_scope: bool,
    #[serde(default)]
    pub rejected_shallow_hard_close: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_scope_advisory: Option<String>,
    pub downgraded_to_env_error: bool,
    pub used_steps: usize,
    #[serde(default)]
    pub extensions_granted: u8,
    #[serde(default)]
    pub final_gear: SlotGear,
    #[serde(default)]
    pub usage: TokenUsage,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierWaveResult {
    #[serde(default)]
    pub phase: FrontierWavePhase,
    pub dispatched: usize,
    #[serde(default)]
    pub serialized_mutating: bool,
    pub covered_delta: usize,
    pub verified_facts_delta: usize,
    #[serde(default)]
    pub invariants_delta: usize,
    pub reopened_delta: usize,
    pub circuit_broken_delta: usize,
    #[serde(default)]
    pub duplicate_scopes_blocked: usize,
    pub uncovered_remaining: usize,
    pub high_priority_remaining: usize,
    #[serde(default)]
    pub expandable_remaining: usize,
    #[serde(default)]
    pub used_steps_total: usize,
    #[serde(default)]
    pub total_usage: TokenUsage,
    pub probe_reports: Vec<ProbeSliceOutcome>,
    pub compact_summary: String,
}

/// Stateless Frontier Slice Pump orchestrator.
#[derive(Clone)]
pub struct FrontierPump {
    config: MultiAgentOrchestratorConfig,
    pump_config: FrontierPumpConfig,
    executor_registry: Arc<ExecutorRegistry>,
    options: OrchestratorRuntimeOptions,
    prefer_acp_worker: bool,
}

impl FrontierPump {
    pub fn new(
        config: MultiAgentOrchestratorConfig,
        pump_config: FrontierPumpConfig,
        executor_registry: Arc<ExecutorRegistry>,
        options: OrchestratorRuntimeOptions,
    ) -> Self {
        Self {
            config,
            pump_config,
            executor_registry,
            options,
            prefer_acp_worker: false,
        }
    }

    /// When `true`, dispatches 0-history cold Frontier probe slices to a registered ACP worker
    /// executor (e.g. `acp:codebuddy`) before falling back to `native_runtime`.
    pub fn with_prefer_acp_worker(mut self, enabled: bool) -> Self {
        self.prefer_acp_worker = enabled;
        self
    }

    pub fn with_lease_manager(
        mut self,
        mgr: Arc<crate::m14_frontier_ledger::DetachedLeaseManager>,
    ) -> Self {
        self.options.lease_manager = Some(mgr);
        self
    }

    pub fn lease_manager(&self) -> Option<Arc<crate::m14_frontier_ledger::DetachedLeaseManager>> {
        self.options.lease_manager.clone()
    }

    pub fn with_liveness_tracker(
        mut self,
        tracker: Arc<crate::state_bridge::LivenessTracker>,
    ) -> Self {
        self.options.liveness_tracker = Some(tracker);
        self
    }

    pub fn liveness_tracker(&self) -> Option<Arc<crate::state_bridge::LivenessTracker>> {
        self.options.liveness_tracker.clone()
    }

    pub fn pump_config(&self) -> &FrontierPumpConfig {
        &self.pump_config
    }

    pub fn runtime_options(&self) -> &OrchestratorRuntimeOptions {
        &self.options
    }

    pub fn reasoning_prohibitions(&self) -> &[String] {
        &self.options.reasoning_prohibitions
    }

    pub fn static_skill_guard(&self) -> Option<Arc<StaticSkillCommandGuardPlugin>> {
        self.options.static_skill_guard.clone()
    }

    /// Returns the dedicated cold-probe LLM provider (sharing its `PrefixStabilityGuard` across
    /// Wave 0 seed and Wave 1..N workers) when configured on the native subagent runtime.
    pub fn probe_llm(&self) -> Option<Arc<dyn qioqio_core::LlmProvider>> {
        self.options
            .native_runtime
            .as_ref()
            .map(|rt| Arc::clone(rt.probe_llm.as_ref().unwrap_or(&rt.llm)))
    }

    pub async fn pump_wave(
        &self,
        blackboard: Arc<dyn BlackboardStore>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
        concurrency: Option<usize>,
        max_steps_per_probe: Option<usize>,
        iron_rules: &[String],
    ) -> CoreResult<FrontierWaveResult> {
        self.pump_wave_with_options(
            blackboard,
            parent_session_id,
            tool_ctx,
            FrontierWaveOptions {
                concurrency,
                max_steps_per_probe,
                ..FrontierWaveOptions::default()
            },
            iron_rules,
        )
        .await
    }

    /// Pops Top-`K` eligible cells from `M14::FrontierMatrix` (automatically serializing to `1`
    /// when a state-mutating cell is at the head of the queue), runs 0-history cold probes,
    /// commits structured evidence/invariants/verdicts, destroys probe contexts, and returns
    /// a compact wave delta.
    pub async fn pump_wave_with_options(
        &self,
        blackboard: Arc<dyn BlackboardStore>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
        wave_opts: FrontierWaveOptions,
        iron_rules: &[String],
    ) -> CoreResult<FrontierWaveResult> {
        let requested_k = wave_opts
            .concurrency
            .unwrap_or(self.pump_config.default_concurrency)
            .clamp(1, self.options.max_concurrent_workers.max(1));
        let max_steps = wave_opts
            .max_steps_per_probe
            .unwrap_or(self.pump_config.default_max_steps_per_probe);

        // Atomically pop a read-only concurrent batch (skipping lower-ranked mutating cells
        // so all K slots stay busy) or a serial K=1 batch when a mutating cell leads the queue.
        let (phase, cells, serialized_mutating) = FrontierMatrix::pop_wave_batch(
            blackboard.as_ref(),
            requested_k,
            &tool_ctx.agent_id,
            wave_opts.freeze_inferred,
        )
        .await?;

        if cells.is_empty() {
            let summary = FrontierMatrix::summary(blackboard.as_ref()).await?;
            return Ok(FrontierWaveResult {
                phase,
                dispatched: 0,
                serialized_mutating,
                covered_delta: 0,
                verified_facts_delta: 0,
                invariants_delta: 0,
                reopened_delta: 0,
                circuit_broken_delta: 0,
                duplicate_scopes_blocked: 0,
                uncovered_remaining: summary.uncovered + summary.reopen_candidates,
                high_priority_remaining: summary.high_priority_remaining,
                expandable_remaining: summary.expandable_scoped_tried,
                used_steps_total: 0,
                total_usage: TokenUsage::default(),
                probe_reports: Vec::new(),
                compact_summary: format!(
                    "Wave complete: +0 covered, +0 Verified Facts, {} uncovered remaining",
                    summary.uncovered + summary.reopen_candidates
                ),
            });
        }

        let sem = Arc::new(Semaphore::new(cells.len().max(1)));
        let parent_sid = parent_session_id.clone();

        let shared_ws_active =
            resolve_shared_workspace_dir(&tool_ctx.env, wave_opts.shared_workspace.as_deref())
                .is_some();
        let mut join_set = JoinSet::new();
        for (idx, cell) in cells.into_iter().enumerate() {
            let pump = self.clone();
            let bb = Arc::clone(&blackboard);
            let rules = iron_rules.to_vec();
            let tctx = tool_ctx.clone();
            let permit_sem = Arc::clone(&sem);
            let parent_sid = parent_sid.clone();
            let mut wopts = wave_opts.clone();
            if shared_ws_active && wopts.lane_tag.is_none() {
                wopts.lane_tag = Some(format!("slot-{}", idx + 1));
            }
            join_set.spawn(async move {
                let _permit = permit_sem
                    .acquire_owned()
                    .await
                    .map_err(|_| CoreError::InvalidState("frontier pump semaphore closed".to_owned()))?;
                let report = pump
                    .execute_single_cell_probe(
                        cell,
                        phase,
                        &rules,
                        max_steps,
                        &wopts,
                        bb,
                        &parent_sid,
                        &tctx,
                    )
                    .await?;
                Ok::<(usize, ProbeSliceOutcome), CoreError>((idx, report))
            });
        }

        let mut indexed_reports = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            let pair = joined.map_err(|err| {
                CoreError::InvalidState(format!("frontier probe task join error: {err}"))
            })??;
            indexed_reports.push(pair);
        }
        indexed_reports.sort_by_key(|(idx, _)| *idx);

        let mut probe_reports = Vec::with_capacity(indexed_reports.len());
        let mut covered_delta = 0usize;
        let mut verified_facts_delta = 0usize;
        let mut invariants_delta = 0usize;
        let mut reopened_delta = 0usize;
        let mut circuit_broken_delta = 0usize;
        let mut duplicate_scopes_blocked = 0usize;
        let mut used_steps_total = 0usize;
        let mut total_usage = TokenUsage::default();

        for (_, report) in indexed_reports {
            if report.rejected_duplicate_scope {
                duplicate_scopes_blocked += 1;
            } else if report.new_state.is_covered() {
                covered_delta += 1;
            }
            verified_facts_delta += report.verified_facts_added;
            invariants_delta += report.invariants_added;
            reopened_delta += report.reopened_cells;
            used_steps_total += report.used_steps;
            total_usage.input_tokens = total_usage.input_tokens.saturating_add(report.usage.input_tokens);
            total_usage.output_tokens = total_usage.output_tokens.saturating_add(report.usage.output_tokens);
            total_usage.cached_tokens = total_usage
                .cached_tokens
                .saturating_add(report.usage.cached_tokens);
            if report.circuit_broken {
                circuit_broken_delta += 1;
            }
            probe_reports.push(report);
        }

        let post = FrontierMatrix::summary(blackboard.as_ref()).await?;
        let retryable_env_errors = post.env_error.saturating_sub(post.env_error_exhausted);
        let remaining = post.uncovered + post.reopen_candidates + retryable_env_errors;
        let fact_lbl = if verified_facts_delta == 1 {
            "Verified Fact"
        } else {
            "Verified Facts"
        };
        let mut compact_summary = format!(
            "Wave complete: +{covered_delta} covered, +{verified_facts_delta} {fact_lbl}, {remaining} uncovered remaining"
        );
        if phase == FrontierWavePhase::DeepeningRecall {
            compact_summary.push_str(&format!(
                " [phase=deepening_recall, expandable_remaining={}]",
                post.expandable_scoped_tried
            ));
        }
        if duplicate_scopes_blocked > 0 {
            compact_summary.push_str(&format!(
                " [duplicate_scopes_blocked={duplicate_scopes_blocked}]"
            ));
        }

        Ok(FrontierWaveResult {
            phase,
            dispatched: probe_reports.len(),
            serialized_mutating,
            covered_delta,
            verified_facts_delta,
            invariants_delta,
            reopened_delta,
            circuit_broken_delta,
            duplicate_scopes_blocked,
            uncovered_remaining: remaining,
            high_priority_remaining: post.high_priority_remaining,
            expandable_remaining: post.expandable_scoped_tried,
            used_steps_total,
            total_usage,
            probe_reports,
            compact_summary,
        })
    }

    /// Executes one 0-history cold worker probe against `cell` with live lease verification,
    /// budget-reserved slice projection, shared read-only artifacts, and isolated scratch `$PWD`.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_single_cell_probe(
        &self,
        cell: FrontierCell,
        phase: FrontierWavePhase,
        iron_rules: &[String],
        max_steps: usize,
        wave_opts: &FrontierWaveOptions,
        blackboard: Arc<dyn BlackboardStore>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
    ) -> CoreResult<ProbeSliceOutcome> {
        let probe_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let probe_sid = SessionId::new();
        let probe_agent = AgentId::from_string(format!("probe-{}", cell.cell_key));
        let bb_plugin = self.options.blackboard_plugin.as_deref();
        let frontier_ledger = self.options.frontier_ledger.as_deref();

        // 1. Live pre-dispatch lease health check + relevance-ranked ledger snapshot.
        let health_timeout = Duration::from_millis(self.pump_config.lease_health_check_timeout_ms.max(20));
        let active_assets =
            load_live_verified_assets(blackboard.as_ref(), health_timeout, &probe_agent).await?;
        let invariants = load_protocol_invariants(blackboard.as_ref()).await?;
        let evidence_items = load_active_evidence(blackboard.as_ref()).await?;
        let alias_overlays = load_surface_alias_overlays(blackboard.as_ref())
            .await
            .unwrap_or_default();
        let raw_cell_host = extract_target_host(&cell.surface_key);
        let artifacts =
            load_artifacts_for_host(blackboard.as_ref(), raw_cell_host.as_deref()).await?;
        let aliases = crate::m14_frontier_ledger::ArtifactAliasIndex::from_records(&artifacts);
        let cell_host = raw_cell_host.or_else(|| {
            crate::m14_frontier_ledger::resolve_cell_carrier(&cell, &aliases, None).provenance_host
        });
        let curations = load_curations_for_target(
            blackboard.as_ref(),
            &cell.surface_key,
            cell_host.as_deref(),
            DEFAULT_SLICE_CURATION_LIMIT,
        )
        .await
        .unwrap_or_default();
        let fallback_core_facts: Vec<String> = if evidence_items.is_empty() {
            load_fallback_core_facts(blackboard.as_ref()).await
        } else {
            Vec::new()
        };

        // 2. Shared read-only `$QIOQIO_ARTIFACTS_DIR` + ephemeral isolated per-worker `$PWD`.
        let artifacts_dir: Option<PathBuf> = tool_ctx
            .env
            .get(ARTIFACTS_DIR_ENV_VAR)
            .map(PathBuf::from)
            .or_else(|| ensure_artifacts_dir(&tool_ctx.work_dir).ok());
        if let Some(dir) = &artifacts_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        // Project only artifacts backed by files present in the active `artifacts_dir`.
        let artifacts: Vec<_> = match &artifacts_dir {
            Some(dir) => artifacts
                .into_iter()
                .filter(|art| dir.join(&art.rel_path).is_file())
                .collect(),
            None => artifacts,
        };
        let prior_invocations = crate::m14_frontier_ledger::load_prior_invocations_for_carrier(
            blackboard.as_ref(),
            &cell,
            artifacts_dir.as_deref(),
            crate::m14_frontier_ledger::DEFAULT_MAX_INVOCATIONS_PER_SURFACE,
        )
        .await
        .unwrap_or_default();
        let shared_workspace =
            resolve_shared_workspace_dir(&tool_ctx.env, wave_opts.shared_workspace.as_deref());
        if !tool_ctx.read_only
            && let Some(ref sw) = shared_workspace
        {
            let _ = std::fs::create_dir_all(sw);
        }
        let use_lane_dir = shared_workspace.is_some() || wave_opts.lane_tag.is_some();
        let (isolated_dir, preexisting_cwd_files) =
            if self.pump_config.isolate_worker_cwd && !tool_ctx.read_only {
                let dir = if use_lane_dir {
                    let effective_lane_tag = match wave_opts
                        .lane_tag
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(tag) => {
                            let short_sid: String = probe_sid.as_str().chars().take(12).collect();
                            format!("{tag}-{short_sid}")
                        }
                        None => probe_sid.as_str().to_owned(),
                    };
                    IsolatedWorkerDir::create_lane(
                        &tool_ctx.work_dir,
                        &effective_lane_tag,
                        shared_workspace.clone(),
                    )
                    .unwrap_or_else(|_| {
                        IsolatedWorkerDir::passthrough_with_shared(
                            tool_ctx.work_dir.clone(),
                            shared_workspace.clone(),
                        )
                    })
                } else {
                    IsolatedWorkerDir::create(&tool_ctx.work_dir, probe_sid.as_str())
                        .unwrap_or_else(|_| {
                            IsolatedWorkerDir::passthrough(tool_ctx.work_dir.clone())
                        })
                };
                (dir, std::collections::BTreeSet::new())
            } else {
                let dir = IsolatedWorkerDir::passthrough_with_shared(
                    tool_ctx.work_dir.clone(),
                    shared_workspace.clone(),
                );
                let pre = crate::m14_frontier_ledger::snapshot_existing_files(dir.path());
                (dir, pre)
            };
        let worker_cwd = isolated_dir.path().to_path_buf();
        let mut probe_env = tool_ctx.env.clone();
        if let Some(dir) = &artifacts_dir {
            probe_env.insert(
                ARTIFACTS_DIR_ENV_VAR.to_owned(),
                dir.display().to_string(),
            );
        }
        if let Some(ref sw) = shared_workspace {
            probe_env.insert(
                SHARED_WORKSPACE_ENV_VAR.to_owned(),
                sw.display().to_string(),
            );
        }

        let base_wall_secs = self.pump_config.probe_timeout_secs.max(1);
        let max_ext = self.pump_config.max_extensions;
        let mut escalation_cfg = self.pump_config.focus_escalation.clone();
        if max_ext == 0 && wave_opts.initial_gear == SlotGear::Probe {
            escalation_cfg.enabled = false;
        }
        let progress_tracker = Arc::new(ProbeProgressTracker::new());
        let active_carriers =
            crate::m14_frontier_ledger::count_active_carriers(blackboard.as_ref(), phase)
                .await
                .unwrap_or(1)
                .max(1);
        let gear_controller = Arc::new(
            SlotGearController::new(
                wave_opts.initial_gear,
                max_steps,
                base_wall_secs,
                self.pump_config.extension_steps,
                self.pump_config.extension_timeout_secs,
                max_ext,
                escalation_cfg.clone(),
                Arc::clone(&progress_tracker),
                wave_opts.focus_slot_limiter.clone(),
            )
            .with_outer_wall_cap_secs(wave_opts.max_wall_secs_cap)
            .with_external_wrapup_epoch(wave_opts.external_wrapup_epoch.clone()),
        );
        gear_controller.set_active_carriers(active_carriers);
        let effective_max_steps = gear_controller.current_step_budget();

        let access_edges = crate::m14_frontier_ledger::load_access_edges(blackboard.as_ref())
            .await
            .unwrap_or_default();
        let services = crate::m14_frontier_ledger::load_service_identities(blackboard.as_ref())
            .await
            .unwrap_or_default();
        let resolved_access_path = crate::m14_frontier_ledger::resolve_best_access_path(
            cell_host.as_deref().unwrap_or(&cell.surface_key),
            &access_edges,
            &active_assets,
            &services,
        );

        let carrier_brief = crate::m14_frontier_ledger::load_carrier_brief(
            blackboard.as_ref(),
            cell_host.as_deref().unwrap_or(&cell.surface_key),
        )
        .await
        .ok()
        .flatten();

        let prompt = render_probe_slice_structured_with_workspace(
            SliceProjectionInput {
                cell: &cell,
                phase,
                mission_context: wave_opts.mission_context.as_deref(),
                invariants: &invariants,
                active_assets: &active_assets,
                artifacts: &artifacts,
                prior_invocations: &prior_invocations,
                evidence: &evidence_items,
                curations: &curations,
                fallback_core_facts: &fallback_core_facts,
                iron_rules,
                max_steps: effective_max_steps,
                work_dir: Some(&worker_cwd),
                artifacts_dir: artifacts_dir.as_deref(),
                active_sibling_slots: wave_opts.active_sibling_slots.clone(),
                config: build_slice_projection_config(
                    &self.pump_config,
                    &self.options,
                    gear_controller.gear(),
                ),
            },
            &wave_opts.bundled_cells,
            &alias_overlays,
            resolved_access_path.as_ref(),
            carrier_brief.as_ref(),
            shared_workspace.as_deref(),
        );

        let _probe_grant_cleanup =
            super::slice_projection::ProbeSessionGrants::install_with_shared_workspace(
                parent_session_id,
                probe_sid.clone(),
                &tool_ctx.workspace_root,
                artifacts_dir.as_deref(),
                &worker_cwd,
                shared_workspace.as_deref(),
                tool_ctx.read_only,
            );
        let hard_deadlock_secs = gear_controller.deadlock_safety_cap_secs();
        let max_steps_ceiling = if max_steps == 0
            || (escalation_cfg.enabled
                && (escalation_cfg.focus_max_steps == 0
                    || escalation_cfg.uncontested_focus_max_steps == 0))
        {
            0
        } else {
            let probe_ext_cap = max_steps.saturating_add(
                self.pump_config
                    .extension_steps
                    .saturating_mul(usize::from(max_ext)),
            );
            let focus_cap = if escalation_cfg.enabled || wave_opts.initial_gear == SlotGear::Focus {
                probe_ext_cap
                    .max(escalation_cfg.focus_max_steps)
                    .max(escalation_cfg.uncontested_focus_max_steps)
                    .saturating_add(escalation_cfg.breakthrough_extension_steps.saturating_mul(2))
            } else {
                probe_ext_cap.saturating_add(escalation_cfg.breakthrough_extension_steps)
            };
            // Headroom for wrap-up + 1 format-recovery turn so HarnessEngine never aborts before JSON wrap-up.
            focus_cap.saturating_add(3)
        };
        let probe_budget = BudgetLimits {
            max_steps: max_steps_ceiling,
            // Campaign budgets + M05 80% compaction govern long Focus token usage.
            max_tokens: 0,
            max_wall_secs: hard_deadlock_secs,
        };
        let raw_probe_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            probe_sid.clone(),
            Arc::clone(&probe_log),
            probe_budget,
            iron_rules.to_vec(),
        ));
        let probe_session: Arc<dyn SessionState> = match &self.options.liveness_tracker {
            Some(tracker) => crate::state_bridge::LivenessObservingSession::wrap(
                raw_probe_session,
                Arc::clone(tracker),
            ),
            None => raw_probe_session,
        };
        let _steering_guard = wave_opts.steering_registry.as_ref().map(|reg| {
            reg.register_slot(
                probe_sid.as_str(),
                cell.surface_key.clone(),
                cell_host.as_deref(),
                Arc::clone(&probe_session),
            )
        });
        let probe_started_at = std::time::Instant::now();

        let mut profiles = self.pump_config.inference_profiles.clone();
        if self.pump_config.probe_reasoning_effort != ReasoningEffort::Low
            && profiles.probe.reasoning_effort == ReasoningEffort::Low
        {
            profiles.probe.reasoning_effort = self.pump_config.probe_reasoning_effort;
        }
        let effort = wave_opts
            .reasoning_effort_override
            .unwrap_or(profiles.probe.reasoning_effort);
        let mut task_meta = BTreeMap::new();
        task_meta.insert("stage".to_owned(), json!("execute"));
        task_meta.insert("tier".to_owned(), json!("fast"));
        task_meta.insert("reasoning_effort".to_owned(), json!(effort));
        task_meta.insert("frontier_surface".to_owned(), json!(cell.surface_key));
        task_meta.insert("frontier_dimension".to_owned(), json!(cell.dimension));

        let model = wave_opts
            .model_override
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                self.pump_config
                    .probe_model
                    .clone()
                    .filter(|m| !m.trim().is_empty())
            })
            .unwrap_or_else(|| self.config.default_model.clone());

        let task = AgentTask {
            task_id: TaskId::new(),
            prompt,
            role: "frontier_probe".to_owned(),
            // 100% shared static system prefix for KV-cache reuse across all cold probes!
            static_system_prefix: self.config.default_static_prefix.clone(),
            model,
            budget: probe_budget,
            metadata: task_meta,
        };

        let sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>> = frontier_ledger
            .map(FrontierLedgerPlugin::sink_cursors)
            .unwrap_or_else(|| Arc::new(StdMutex::new(HashMap::new())));
        let default_sink_dims: Vec<String> = frontier_ledger
            .map(|m14| m14.config().default_sink_dimensions.clone())
            .unwrap_or_else(|| {
                DEFAULT_SINK_DIMENSIONS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect()
            });
        let converge_dims = frontier_ledger
            .map(|m14| m14.config().enable_dimension_convergence)
            .unwrap_or(true);

        let preferred_acp_exec = if self.prefer_acp_worker {
            let acps = self.executor_registry.list_by_kind(ExecutorKindTag::Acp);
            acps.iter()
                .find(|e| e.capabilities().supported_roles.iter().any(|r| r == "worker"))
                .cloned()
                .or_else(|| acps.into_iter().next())
        } else {
            None
        };

        let (final_output, used_steps, usage, head_event_str) =
            if let Some(exec) = preferred_acp_exec {
                let mut acp_task = task;
                // Frontier probe workers are strictly 0-history cold slices.
                acp_task
                    .metadata
                    .insert("persistent_session".to_owned(), json!(false));
                let ephemeral_bb: Arc<dyn BlackboardStore> =
                    Arc::new(qioqio_core::InMemoryBlackboardStore::new());
                let exec_ctx = ExecutionContext {
                    session_id: probe_sid,
                    agent_id: probe_agent.clone(),
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: worker_cwd.clone(),
                    session: probe_session,
                    event_log: Arc::clone(&probe_log),
                    blackboard: ephemeral_bb,
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    plugin_manager: None,
                    tool_registry: None,
                    blackboard_path: None,
                    env: probe_env.clone(),
                    cancel_rx: tool_ctx.cancel.clone(),
                };
                let safe_deadline = wait_for_safe_probe_deadline(
                    Arc::clone(&gear_controller),
                    hard_deadlock_secs,
                    false,
                );
                tokio::select! {
                    run_res = exec.execute(acp_task, &exec_ctx) => match run_res {
                        Ok(out) => (
                            out.final_output,
                            out.steps,
                            out.usage,
                            out.head_event_id.map(|id| id.to_string()),
                        ),
                        Err(err) => (format!("ACP probe executor error: {err}"), 0, TokenUsage::default(), None),
                    },
                    _ = safe_deadline => (
                        format!(
                            "probe timed out after {}s",
                            gear_controller.current_wall_budget_secs()
                        ),
                        0,
                        TokenUsage::default(),
                        None,
                    ),
                }
            } else if let Some(rt) = &self.options.native_runtime {
                let pm = Arc::new(PluginManager::new(1));
                for base in &rt.base_plugins {
                    let pid = base.metadata().id.as_str();
                    if pid != PLUGIN_ID
                        && pid != M04_PLUGIN_ID
                        && pid != M14_PLUGIN_ID
                        && pid != M02_PLUGIN_ID
                    {
                        let mut tmp_reg = qioqio_core::ToolRegistry::new();
                        let _ = pm.mount(Arc::clone(base), &mut tmp_reg);
                    }
                }
                {
                    let strategy = if tool_ctx.read_only {
                        SubagentStrategy::StaticSearch
                    } else {
                        SubagentStrategy::CompileExec
                    };
                    let mut scope_reg = qioqio_core::ToolRegistry::new();
                    pm.mount(Arc::new(SubagentScopePlugin::new(strategy)), &mut scope_reg)?;
                    let wrap_up = format!(
                        "[FINAL WRAP-UP STEP] Slice execution window closed for ({}, {}). Do NOT call any more tools. Reserve kind=\"deliverable\" strictly for final mission deliverables. Reply immediately with ONLY this JSON object: {}.",
                        cell.surface_key,
                        cell.dimension,
                        probe_verdict_schema_compact()
                    );
                    let mut guard = ProbeRuntimeGuardPlugin::new(
                        max_steps,
                        wrap_up,
                        self.options.parent_session.clone(),
                    )
                    .with_expected_json(ProbeExpectedJson::ProbeVerdict)
                    .with_live_sink(ProbeLiveSinkHook {
                        blackboard: Arc::clone(&blackboard),
                        sink_cursors: Arc::clone(&sink_cursors),
                        default_sink_dims: default_sink_dims.clone(),
                        artifacts_dir: artifacts_dir.clone(),
                        lease_manager: self.options.lease_manager.clone(),
                        converge_dimensions: converge_dims,
                        wave_phase: phase,
                        default_target_host: cell_host.clone(),
                        progress: Arc::clone(&progress_tracker),
                        steering_registry: wave_opts.steering_registry.clone(),
                        slot_id: Some(probe_sid.as_str().to_owned()),
                        started_at: Some(probe_started_at),
                    })
                    .with_gear_controller(Arc::clone(&gear_controller));
                    guard = apply_probe_runtime_options(
                        guard,
                        &self.options,
                        profiles,
                        wave_opts.reasoning_effort_override,
                        &task.model,
                        gear_controller.gear(),
                    );
                    let (imprint_ctx, imprint_hist) =
                        build_slice_imprint_seeds(SliceImprintSeedInput {
                            mission_context: wave_opts.mission_context.as_deref(),
                            cell: &cell,
                            bundled_cells: &wave_opts.bundled_cells,
                            invariants: &invariants,
                            active_assets: &active_assets,
                            artifacts: &artifacts,
                            evidence: &evidence_items,
                            fallback_core_facts: &fallback_core_facts,
                            curations: &curations,
                            prior_invocations: &prior_invocations,
                            artifacts_dir: artifacts_dir.as_deref(),
                        });
                    guard = guard
                        .with_initial_imprint_context(imprint_ctx)
                        .with_initial_imprint_history(imprint_hist)
                        .with_session_resume(wave_opts.is_resumed_session);
                    pm.mount(Arc::new(guard), &mut scope_reg)?;
                }

                let ephemeral_bb: Arc<dyn BlackboardStore> =
                    Arc::new(qioqio_core::InMemoryBlackboardStore::new());
                let exec_ctx = ExecutionContext {
                    session_id: probe_sid,
                    agent_id: probe_agent.clone(),
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: worker_cwd.clone(),
                    session: probe_session,
                    event_log: Arc::clone(&probe_log),
                    blackboard: ephemeral_bb,
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    plugin_manager: Some(Arc::clone(&pm)),
                    tool_registry: Some(Arc::clone(&rt.tool_registry)),
                    blackboard_path: None,
                    env: probe_env.clone(),
                    cancel_rx: tool_ctx.cancel.clone(),
                };
                let probe_llm = rt.probe_llm.as_ref().unwrap_or(&rt.llm);
                let probe_dispatcher: Arc<dyn qioqio_core::ToolDispatcher> = Arc::new(
                    super::delegate::SoftPolicyToolDispatcher::new(Arc::clone(&exec_ctx.session)),
                );
                let engine = HarnessEngine::new(
                    Arc::clone(probe_llm),
                    pm,
                    Arc::clone(&rt.tool_registry),
                    probe_dispatcher,
                )
                .with_config(rt.engine_config.clone());
                let safe_deadline = wait_for_safe_probe_deadline(
                    Arc::clone(&gear_controller),
                    hard_deadlock_secs,
                    true,
                );
                tokio::select! {
                    run_res = engine.run(task, &exec_ctx) => match run_res {
                        Ok(out) => (
                            out.final_output,
                            out.steps,
                            out.usage,
                            out.head_event_id.map(|id| id.to_string()),
                        ),
                        Err(err) => {
                            let msg = format!("probe execution error: {err}");
                            super::frontier_pump_slice::emit_llm_outage_if_matched(
                                self.options.parent_session.as_ref(),
                                &probe_agent,
                                &msg,
                            )
                            .await;
                            (msg, 0, TokenUsage::default(), None)
                        }
                    },
                    _ = safe_deadline => (
                        format!(
                            "probe timed out after {}s",
                            gear_controller.current_wall_budget_secs()
                        ),
                        0,
                        TokenUsage::default(),
                        None,
                    ),
                }
            } else if let Some(exec) = self
                .executor_registry
                .list_by_kind(ExecutorKindTag::Native)
                .into_iter()
                .next()
                .or_else(|| self.executor_registry.list().into_iter().next())
            {
                let ephemeral_bb: Arc<dyn BlackboardStore> =
                    Arc::new(qioqio_core::InMemoryBlackboardStore::new());
                let exec_ctx = ExecutionContext {
                    session_id: probe_sid,
                    agent_id: probe_agent.clone(),
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: worker_cwd.clone(),
                    session: probe_session,
                    event_log: Arc::clone(&probe_log),
                    blackboard: ephemeral_bb,
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    plugin_manager: None,
                    tool_registry: None,
                    blackboard_path: None,
                    env: probe_env.clone(),
                    cancel_rx: tool_ctx.cancel.clone(),
                };
                let safe_deadline = wait_for_safe_probe_deadline(
                    Arc::clone(&gear_controller),
                    hard_deadlock_secs,
                    false,
                );
                tokio::select! {
                    run_res = exec.execute(task, &exec_ctx) => match run_res {
                        Ok(out) => (
                            out.final_output,
                            out.steps,
                            out.usage,
                            out.head_event_id.map(|id| id.to_string()),
                        ),
                        Err(err) => (format!("probe executor error: {err}"), 0, TokenUsage::default(), None),
                    },
                    _ = safe_deadline => (
                        format!(
                            "probe timed out after {}s",
                            gear_controller.current_wall_budget_secs()
                        ),
                        0,
                        TokenUsage::default(),
                        None,
                    ),
                }
            } else {
                return Err(CoreError::plugin(
                    PLUGIN_ID,
                    "FrontierPump requires native_runtime or a registered AgentExecutor",
                ));
            };

        let verdict = parse_probe_verdict(&final_output);
        let evidence_event_id = resolve_probe_evidence_id(
            &probe_log,
            verdict.evidence_event_id.as_deref(),
            head_event_str.as_deref(),
        )
        .await;

        let probe_has_zero_exit = probe_log_has_zero_exit(probe_log.as_ref()).await;

        // Flush any remaining $QIOQIO_FRONTIER_SINK bytes before ephemeral $PWD cleanup.
        let sink_discovered = progress_tracker.surfaces_discovered() > 0
            || flush_probe_sink_before_cleanup(
                blackboard.as_ref(),
                &probe_env,
                &sink_cursors,
                &default_sink_dims,
                evidence_event_id.as_str(),
                &probe_agent,
                probe_log.as_ref(),
                artifacts_dir.as_deref(),
                &worker_cwd,
                probe_has_zero_exit,
                self.options.lease_manager.as_deref(),
                converge_dims,
                cell_host.as_deref(),
            )
            .await;

        let delta_call_ids = progress_tracker.snapshot_delta_call_ids();
        let outcome = commit_probe_verdict(ProbeCommitContext {
            cell,
            bundled_cells: &wave_opts.bundled_cells,
            cell_host,
            verdict,
            evidence_event_id,
            probe_has_zero_exit,
            sink_discovered,
            artifacts_dir: artifacts_dir.as_deref(),
            worker_cwd: &worker_cwd,
            preexisting_cwd_files: &preexisting_cwd_files,
            delta_call_ids: &delta_call_ids,
            probe_log: &probe_log,
            blackboard: &blackboard,
            bb_plugin,
            frontier_ledger,
            parent_session: self.options.parent_session.as_ref(),
            parent_session_id,
            probe_agent,
            circuit_breaker_strikes: self.pump_config.circuit_breaker_strikes,
            used_steps,
            extensions_granted: gear_controller.extensions_granted(),
            final_gear: gear_controller.gear(),
            usage,
        })
        .await;
        drop(isolated_dir);
        outcome
    }
}
