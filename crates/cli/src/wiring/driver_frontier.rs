//! Pure Inversion-of-Control Rust state-machine driver (`FrontierDriver`) for `M14`.
//!
//! Replaces persistent long-context planner loops in exploration scenarios (`cyber`,
//! `cyber-container`, `cyber-tsecbench`, `code-audit`) with deterministic Rust scheduling:
//! - Every wave pops high-priority slices from `M14::FrontierMatrix` (read-only concurrent `K`,
//!   state-mutating serial `K = 1`) and spawns 0-history cold workers sharing the exact
//!   `static_system_prefix` + `tools` schema (`PrefixStabilityGuard` epoch 0, zero alerts).
//! - Each worker runs for `6..=12` steps, writes structured evidence/invariants/outcomes back to
//!   `M14`, and is destroyed immediately (zero cross-turn narrative anchoring, zero `M05`
//!   compaction).
//! - Enforces two-phase progression (`BreadthFirst` -> `DeepeningRecall`) + `< 20%` remaining
//!   budget annealing (`freeze_inferred = true`, high-reasoning escalation).
//! - Wakes a 0-history stateless `Synthesizer` strictly on demand (new `EvidenceRecord`,
//!   weak-primitive threshold, or 3 consecutive zero-gain plateau waves) to compose multi-hop
//!   findings from `M14` + `.spills/` pointers and inject new frontier slices.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardStore, BudgetLimits, ExecutionContext, ExecutorKind,
    LlmProvider, RunTermination, TaskId, TokenUsage, ToolContext, ToolRegistry,
};
use qioqio_plugins::m01_exact_search::surface_seed::seed_code_surfaces_via_sink;
use qioqio_plugins::m04_state_blackboard::deliverables::load_deliverables;
use qioqio_plugins::m04_state_blackboard::types::DeliverableStatus;
use qioqio_plugins::m11_multi_agent_orchestrator::FrontierPump;
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, AnalysisAspect, DetachedLeaseManager, EvidenceRecord,
    FrontierLedgerPlugin, FrontierMatrix, FrontierSummary, FrontierWavePhase,
    M14FrontierSinkHandle, MAX_PROTOCOL_INVARIANTS, ObservedServiceEndpoint, ServiceRebindReport,
    SurfaceCanonicalizationMode, apply_volatile_binding_fence,
    count_externally_verified_deliverables, count_verified_deliverables, emit_m14_ledger_log,
    ensure_artifacts_dir, extract_target_host, format_evidence_log_line, ingest_frontier_records,
    invalidate_ephemeral_leases_on_resume, load_active_evidence, match_and_rebind_rotated_services,
    normalize_host_key, recover_orphaned_in_progress_cells, resolve_persistent_artifacts_dir,
    set_surface_canonicalization_mode,
};
use qioqio_profiles::{FinalSynthesisMode, ProfileConfig};
use serde::{Deserialize, Serialize};

use crate::progress::ProgressReporter;

#[path = "driver_frontier_report.rs"]
mod driver_frontier_report;

use super::DEFAULT_STATIC_PREFIX;
use super::driver_frontier_council::CouncilConsultant;
use super::driver_frontier_helpers::{
    DEFAULT_SYNTH_FINAL_TIMEOUT_SECS, DEFAULT_SYNTH_INCREMENTAL_MAX_CELLS, DEFAULT_SYNTH_MAX_CELLS,
    DEFAULT_SYNTH_MAX_EVIDENCE, DEFAULT_SYNTH_TIMEOUT_SECS, SynthesizerGear,
    extract_fallback_root_surfaces, extract_goal_endpoints,
};
use super::driver_frontier_pool::run_continuous_frontier_pool;
use super::driver_frontier_seed::run_cold_seed_probe;
use super::model_override::SynthesizerGearProfiles;
use super::timeout_scale::{effective_probe_max_steps, effective_wall_secs_override};

/// Configuration for [`FrontierDriver`] derived from `ProfileConfig` (`M11` + `M14` + `M07`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontierDriverConfig {
    pub scenario_id: String,
    pub static_system_prefix: String,
    /// Optional dedicated planning-only static prefix for the tool-less `Synthesizer` so baked
    /// worker bash/tool skill playbooks never nudge the Synthesizer into emitting code blocks
    /// instead of compact JSON. Defaults to `static_system_prefix` when `None`.
    pub synthesizer_system_prefix: Option<String>,
    pub worker_model: String,
    pub synthesizer_model: String,
    /// Optional dedicated model ID for `SynthesizerGear::DeepReplan` (e.g. from
    /// `QIOQIO_DEEP_REPLAN_LLM_MODEL`), falling back to `synthesizer_model` when `None`.
    pub deep_replan_model: Option<String>,
    /// Per-consultant wall timeout budget (ms) for `DeepReplan` multi-model consultation.
    pub council_timeout_ms: u64,
    pub synthesizer_effort: Option<qioqio_core::ReasoningEffort>,
    pub synthesizer_gears: SynthesizerGearProfiles,
    pub concurrency: usize,
    pub max_steps_per_probe: usize,
    pub max_waves: usize,
    pub target_flags: usize,
    pub allow_unverified_deliverable_early_exit: bool,
    pub anneal_budget_remaining_pct: u8,
    pub synthesizer_plateau_waves: u32,
    pub synthesizer_primitive_threshold: usize,
    pub max_slices_per_synthesis: usize,
    pub synth_max_cells: usize,
    pub synth_incremental_max_cells: usize,
    pub synth_max_evidence: usize,
    pub aspect_exhaustion_waves: u32,
    pub aspect_exhaustion_invocations: usize,
    pub synthesizer_timeout_secs: u64,
    pub synthesizer_final_timeout_secs: u64,
    pub default_sink_dimensions: Vec<String>,
    pub budget: BudgetLimits,
    pub auto_seed_code_surfaces: bool,
    pub max_protocol_invariants: usize,
    pub async_synthesizer: bool,
    pub enable_service_rebind: bool,
    /// Optional opaque identifier of the live external environment instance (`QIOQIO_ENV_EPOCH`).
    /// When unchanged across resumed invocations, skips volatile fencing to preserve live handles.
    pub environment_epoch: Option<String>,
    /// Opt-in capability flag (`QIOQIO_ENV_RESETTABLE=1`) advertising to the Synthesizer that the
    /// outer orchestrator supports resetting a corrupted/locked environment on demand.
    pub environment_resettable: bool,
    /// When `true` (default), auto-focuses single-carrier frontiers onto 1 dedicated Focus slot;
    /// when `false`, allows parallel workers across multiple exact-document URIs on the same host.
    pub single_carrier_auto_focus: bool,
    /// Final convergence synthesis mode (`DiagnosticSummary` default vs `DeliverableReport`).
    pub final_synthesis_mode: FinalSynthesisMode,
    /// Optional explicit output path for `DeliverableReport` mode (defaults to session-isolated
    /// `<work_dir>/.qioqio/research/<sanitized_session_id>/report.md`).
    pub deliverable_report_path: Option<PathBuf>,
}

impl Default for FrontierDriverConfig {
    fn default() -> Self {
        Self {
            scenario_id: "cyber".to_owned(),
            static_system_prefix: DEFAULT_STATIC_PREFIX.to_owned(),
            synthesizer_system_prefix: None,
            worker_model: "worker".to_owned(),
            synthesizer_model: "planner".to_owned(),
            deep_replan_model: None,
            council_timeout_ms: super::llm_chain::DEFAULT_COUNCIL_TIMEOUT_MS,
            synthesizer_effort: None,
            synthesizer_gears: SynthesizerGearProfiles::default(),
            concurrency: 3,
            max_steps_per_probe: 6,
            max_waves: 16,
            target_flags: 0,
            allow_unverified_deliverable_early_exit: true,
            anneal_budget_remaining_pct: 20,
            synthesizer_plateau_waves: 3,
            synthesizer_primitive_threshold: 2,
            max_slices_per_synthesis: 6,
            synth_max_cells: DEFAULT_SYNTH_MAX_CELLS,
            synth_incremental_max_cells: DEFAULT_SYNTH_INCREMENTAL_MAX_CELLS,
            synth_max_evidence: DEFAULT_SYNTH_MAX_EVIDENCE,
            aspect_exhaustion_waves: qioqio_plugins::m14_frontier_ledger::DEFAULT_ASPECT_EXHAUSTION_WAVES,
            aspect_exhaustion_invocations: qioqio_plugins::m14_frontier_ledger::DEFAULT_ASPECT_EXHAUSTION_INVOCATIONS,
            synthesizer_timeout_secs: DEFAULT_SYNTH_TIMEOUT_SECS,
            synthesizer_final_timeout_secs: DEFAULT_SYNTH_FINAL_TIMEOUT_SECS,
            default_sink_dimensions: vec![
                AnalysisAspect::StateAndIdentity.as_str().to_owned(),
                AnalysisAspect::DataflowAndInput.as_str().to_owned(),
            ],
            budget: BudgetLimits::default(),
            auto_seed_code_surfaces: false,
            max_protocol_invariants: MAX_PROTOCOL_INVARIANTS,
            async_synthesizer: true,
            enable_service_rebind: true,
            environment_epoch: None,
            environment_resettable: false,
            single_carrier_auto_focus: true,
            final_synthesis_mode: FinalSynthesisMode::DiagnosticSummary,
            deliverable_report_path: None,
        }
    }
}

impl FrontierDriverConfig {
    pub fn from_profile(profile: &ProfileConfig) -> Self {
        let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
        let m14 = &profile.plugins.config.m14_frontier_ledger;
        let m07 = &profile.plugins.config.m07_deterministic_verifier;
        let mut budget = profile.safety.budget.to_budget_limits();
        if let Some(wall_override) = effective_wall_secs_override() {
            budget.max_wall_secs = wall_override;
        }
        let max_steps_per_probe = effective_probe_max_steps(m11.frontier_pump_max_steps);
        let step_divisor = if max_steps_per_probe == 0 {
            8
        } else {
            max_steps_per_probe
        };
        let max_waves = if budget.max_steps == 0 {
            64
        } else {
            (budget.max_steps / step_divisor).clamp(4, 64)
        };
        let static_system_prefix = profile
            .model
            .static_system_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned());
        let worker_model = profile
            .roles
            .get("worker")
            .and_then(|r| r.model.clone())
            .or_else(|| profile.model.classifier_model.clone())
            .unwrap_or_else(|| profile.model.default_model.clone());
        let mut synthesizer_model = profile
            .roles
            .get("planner")
            .or_else(|| profile.roles.get("reviewer"))
            .and_then(|r| r.model.clone())
            .unwrap_or_else(|| profile.model.default_model.clone());
        let mut active_planner_model =
            super::model_override::effective_active_model_for_role(profile, "planner");
        if let Some(synth_chain) = super::llm_chain::resolve_synth_env_llm_chain() {
            synthesizer_model = synth_chain.primary().model.clone();
            active_planner_model = synthesizer_model.clone();
        }
        let mut synthesizer_gears =
            super::model_override::resolve_synthesizer_gear_profiles(profile, &active_planner_model);
        if synthesizer_gears == SynthesizerGearProfiles::default() {
            synthesizer_gears =
                super::model_override::resolve_synthesizer_gear_profiles(profile, &synthesizer_model);
        }
        let deep_replan_model = super::llm_chain::resolve_deep_replan_env_llm_chain()
            .map(|chain| chain.primary().model.clone());
        if let Some(deep_model) = deep_replan_model.as_deref() {
            let deep_gears =
                super::model_override::resolve_synthesizer_gear_profiles(profile, deep_model);
            if deep_gears != SynthesizerGearProfiles::default() {
                synthesizer_gears.deep = deep_gears.deep;
            }
        }
        let synthesizer_effort = synthesizer_gears.incremental.effort.or_else(|| {
            super::model_override::resolve_synthesizer_effort_override(
                profile,
                &active_planner_model,
            )
            .or_else(|| {
                super::model_override::resolve_synthesizer_effort_override(
                    profile,
                    &synthesizer_model,
                )
            })
        });

        Self {
            scenario_id: profile.scenario.id.clone(),
            static_system_prefix,
            synthesizer_system_prefix: None,
            worker_model,
            synthesizer_model,
            deep_replan_model,
            council_timeout_ms: super::llm_chain::resolve_council_timeout_ms(),
            synthesizer_effort,
            synthesizer_gears,
            concurrency: m11.frontier_pump_concurrency.max(1),
            max_steps_per_probe,
            max_waves,
            target_flags: m07.target_flags,
            allow_unverified_deliverable_early_exit: m07.allow_unverified_deliverable_early_exit,
            anneal_budget_remaining_pct: m14.anneal_budget_remaining_pct.clamp(1, 50),
            synthesizer_plateau_waves: m14.synthesizer_plateau_waves.max(1),
            synthesizer_primitive_threshold: m14.synthesizer_primitive_threshold.max(1),
            max_slices_per_synthesis: m14.max_slices_per_synthesis.clamp(1, 20),
            synth_max_cells: m14.synth_max_cells.clamp(8, 200),
            synth_incremental_max_cells: m14.synth_incremental_max_cells.clamp(6, 200),
            synth_max_evidence: m14.synth_max_evidence.clamp(8, 128),
            aspect_exhaustion_waves: m14.aspect_exhaustion_waves,
            aspect_exhaustion_invocations: m14.aspect_exhaustion_invocations,
            synthesizer_timeout_secs: m14.synthesizer_timeout_secs.clamp(15, 1_800),
            synthesizer_final_timeout_secs: m14.synthesizer_final_timeout_secs.clamp(15, 1_800),
            default_sink_dimensions: m14.default_sink_dimensions.clone(),
            budget,
            auto_seed_code_surfaces: profile.scenario.id == "code-audit",
            max_protocol_invariants: m14.max_protocol_invariants.max(1),
            async_synthesizer: m14.enable_async_synthesizer,
            enable_service_rebind: m14.enable_service_rebind,
            environment_epoch: std::env::var("QIOQIO_ENV_EPOCH")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            environment_resettable: std::env::var("QIOQIO_ENV_RESETTABLE")
                .ok()
                .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            single_carrier_auto_focus: m14.single_carrier_auto_focus.unwrap_or(true),
            final_synthesis_mode: m14.final_synthesis_mode,
            deliverable_report_path: profile
                .scenario
                .deliverable_artifact_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        }
    }

    pub(crate) fn synthesizer_model_for_gear(&self, gear: SynthesizerGear) -> &str {
        match gear {
            SynthesizerGear::DeepReplan => self
                .deep_replan_model
                .as_deref()
                .unwrap_or(&self.synthesizer_model),
            SynthesizerGear::Incremental => &self.synthesizer_model,
        }
    }
}

/// Objective diagnostic report produced alongside `AgentRunOutcome`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierDriverTelemetry {
    pub waves_executed: usize,
    pub synthesizer_invocations: usize,
    #[serde(default)]
    pub stale_retirements_skipped: usize,
    pub annealing_activated: bool,
    pub seed_probe_ran: bool,
    pub phases_visited: Vec<FrontierWavePhase>,
}

/// Summary of resume preparation (orphaned recovery, ephemeral lease invalidation, service rebinding).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierResumeSummary {
    pub recovered_in_progress: usize,
    pub stale_leases_invalidated: usize,
    pub services_rebound: Vec<ServiceRebindReport>,
}

/// Pure Rust IoC driver for `DriverKind::Frontier`.
pub struct FrontierDriver {
    config: FrontierDriverConfig,
    pump: FrontierPump,
    synthesizer_llm: Arc<dyn LlmProvider>,
    deep_replan_llm: Option<Arc<dyn LlmProvider>>,
    council_consultants: Vec<CouncilConsultant>,
    tool_registry: Arc<RwLock<ToolRegistry>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    lease_manager: Arc<DetachedLeaseManager>,
    seed_plugins: Vec<Arc<dyn qioqio_core::HarnessPlugin>>,
    progress: Option<Arc<ProgressReporter>>,
    rate_limit_tracker: Option<Arc<qioqio_llm::RateLimitTracker>>,
    external_wrapup_epoch: Option<Arc<std::sync::atomic::AtomicU64>>,
}

impl FrontierDriver {
    pub fn new(
        config: FrontierDriverConfig,
        pump: FrontierPump,
        synthesizer_llm: Arc<dyn LlmProvider>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
        frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    ) -> Self {
        let lease_manager = pump
            .lease_manager()
            .unwrap_or_else(|| Arc::new(DetachedLeaseManager::new()));
        let pump = pump.with_lease_manager(Arc::clone(&lease_manager));
        Self {
            config,
            pump,
            synthesizer_llm,
            deep_replan_llm: None,
            council_consultants: Vec::new(),
            tool_registry,
            frontier_ledger,
            lease_manager,
            seed_plugins: Vec::new(),
            progress: None,
            rate_limit_tracker: None,
            external_wrapup_epoch: None,
        }
    }

    pub fn with_lease_manager(mut self, lease_manager: Arc<DetachedLeaseManager>) -> Self {
        self.pump = self.pump.with_lease_manager(Arc::clone(&lease_manager));
        self.lease_manager = lease_manager;
        self
    }

    pub fn lease_manager(&self) -> Arc<DetachedLeaseManager> {
        Arc::clone(&self.lease_manager)
    }

    pub(crate) fn config(&self) -> &FrontierDriverConfig {
        &self.config
    }

    pub(crate) fn effective_synthesizer_prefix(&self) -> &str {
        self.config
            .synthesizer_system_prefix
            .as_deref()
            .unwrap_or(&self.config.static_system_prefix)
    }

    pub(crate) fn pump(&self) -> &FrontierPump {
        &self.pump
    }

    pub fn with_deep_replan_llm(mut self, llm: Arc<dyn LlmProvider>) -> Self {
        self.deep_replan_llm = Some(llm);
        self
    }

    pub fn with_council_consultants(mut self, consultants: Vec<CouncilConsultant>) -> Self {
        self.council_consultants = consultants;
        self
    }

    pub(crate) fn council_consultants(&self) -> &[CouncilConsultant] {
        &self.council_consultants
    }

    pub(crate) fn synthesizer_llm(&self) -> &Arc<dyn LlmProvider> {
        &self.synthesizer_llm
    }

    pub(crate) fn synthesizer_llm_for_gear(&self, gear: SynthesizerGear) -> &Arc<dyn LlmProvider> {
        match gear {
            SynthesizerGear::DeepReplan => self
                .deep_replan_llm
                .as_ref()
                .unwrap_or(&self.synthesizer_llm),
            SynthesizerGear::Incremental => &self.synthesizer_llm,
        }
    }

    pub(crate) fn tool_registry(&self) -> &Arc<RwLock<ToolRegistry>> {
        &self.tool_registry
    }

    pub(crate) fn progress(&self) -> Option<&Arc<ProgressReporter>> {
        self.progress.as_ref()
    }

    pub fn with_external_wrapup_epoch(
        mut self,
        epoch: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        self.external_wrapup_epoch = Some(epoch);
        self
    }

    pub(crate) fn external_wrapup_epoch(&self) -> Option<Arc<std::sync::atomic::AtomicU64>> {
        self.external_wrapup_epoch.clone()
    }

    pub(crate) fn frontier_ledger(&self) -> Option<&Arc<FrontierLedgerPlugin>> {
        self.frontier_ledger.as_ref()
    }

    pub(crate) fn seed_plugins(&self) -> &[Arc<dyn qioqio_core::HarnessPlugin>] {
        &self.seed_plugins
    }

    /// Prepares a resumed `M14` ledger across container/round restarts: recovers orphaned
    /// `InProgress` cells, marks prior-round ephemeral tunnel/session leases `Stale`, and
    /// atomically rebinds any rotated service endpoints matched by structural fingerprint.
    pub async fn prepare_resume(
        store: &dyn BlackboardStore,
        observed_services: &[ObservedServiceEndpoint],
        author: &AgentId,
    ) -> Result<FrontierResumeSummary> {
        let recovered_in_progress = recover_orphaned_in_progress_cells(store, author).await?;
        let stale_leases_invalidated = invalidate_ephemeral_leases_on_resume(store, author).await?;
        let services_rebound =
            match_and_rebind_rotated_services(store, observed_services, author).await?;
        Ok(FrontierResumeSummary {
            recovered_in_progress,
            stale_leases_invalidated,
            services_rebound,
        })
    }

    pub fn with_seed_plugins(
        mut self,
        plugins: Vec<Arc<dyn qioqio_core::HarnessPlugin>>,
    ) -> Self {
        self.seed_plugins = plugins;
        self
    }

    pub fn with_progress(mut self, progress: Arc<ProgressReporter>) -> Self {
        self.progress = Some(progress);
        self
    }

    pub fn with_rate_limit_tracker(
        mut self,
        tracker: Arc<qioqio_llm::RateLimitTracker>,
    ) -> Self {
        self.rate_limit_tracker = Some(tracker);
        self
    }

    pub(crate) fn rate_limit_tracker(&self) -> Option<&Arc<qioqio_llm::RateLimitTracker>> {
        self.rate_limit_tracker.as_ref()
    }

    /// Executes the pure Rust IoC cold-instance exploration loop and returns an objective
    /// `AgentRunOutcome` together with structured [`FrontierDriverTelemetry`].
    pub async fn run_with_telemetry(
        &self,
        goal_prompt: &str,
        base_ctx: &ExecutionContext,
    ) -> Result<(AgentRunOutcome, FrontierDriverTelemetry)> {
        let started = Instant::now();
        let mut telemetry = FrontierDriverTelemetry::default();
        let mut total_usage = TokenUsage::default();
        let mut total_steps = 0usize;

        struct LeaseShutdownGuard(Arc<DetachedLeaseManager>);
        impl Drop for LeaseShutdownGuard {
            fn drop(&mut self) {
                self.0.shutdown_all();
            }
        }
        let _lease_shutdown = LeaseShutdownGuard(Arc::clone(&self.lease_manager));

        let iron_rules = base_ctx.session.pinned_constraints().await;
        let tool_ctx = self.build_tool_context(base_ctx);
        if let Some(m14) = &self.frontier_ledger
            && m14.config().surface_canonicalization
                != SurfaceCanonicalizationMode::EndpointStructural
        {
            set_surface_canonicalization_mode(
                base_ctx.blackboard.as_ref(),
                m14.config().surface_canonicalization,
                &base_ctx.agent_id,
            )
            .await?;
        }
        // Extract explicit mission endpoints strictly for internal routing/volatile-fence
        // plumbing (never pollute global ProtocolInvariants with raw prompt regex extracts).
        let goal_endpoints = extract_goal_endpoints(goal_prompt);

        // Recover any cells orphaned in `InProgress` by a previously killed/timed-out round.
        if let Ok(recovered) =
            recover_orphaned_in_progress_cells(base_ctx.blackboard.as_ref(), &base_ctx.agent_id)
                .await
            && recovered > 0
        {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &base_ctx.agent_id,
                "m14_cell",
                format!("recovered {recovered} orphaned in_progress cells on resume"),
                Vec::new(),
            )
            .await;
        }

        // Wave 0: Objective resume OR deterministic static seed OR single cold seed probe.
        let same_environment_epoch = qioqio_plugins::m14_frontier_ledger::check_and_update_environment_epoch(
            base_ctx.blackboard.as_ref(),
            self.config.environment_epoch.as_deref(),
            &base_ctx.agent_id,
        )
        .await
        .unwrap_or(false);
        let initial_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        if initial_summary.total > 0 {
            if same_environment_epoch {
                emit_m14_ledger_log(
                    base_ctx.session.as_ref(),
                    &base_ctx.agent_id,
                    "m14_volatile_fence",
                    format!(
                        "skipped volatile fence (same environment_epoch={})",
                        self.config.environment_epoch.as_deref().unwrap_or("")
                    ),
                    Vec::new(),
                )
                .await;
            } else {
                let static_hosts: BTreeSet<String> = goal_endpoints
                    .iter()
                    .filter_map(|ep| extract_target_host(ep))
                    .map(|h| normalize_host_key(&h))
                    .filter(|h| !h.is_empty())
                    .collect();
                if let Ok(fence) = apply_volatile_binding_fence(
                    base_ctx.blackboard.as_ref(),
                    &static_hosts,
                    &base_ctx.agent_id,
                )
                .await
                    && (fence.cells_fenced > 0 || fence.leases_invalidated > 0)
                {
                    emit_m14_ledger_log(
                        base_ctx.session.as_ref(),
                        &base_ctx.agent_id,
                        "m14_volatile_fence",
                        format!(
                            "fenced {} volatile cells across {} hosts (invalidated {} prior ephemeral leases)",
                            fence.cells_fenced,
                            fence.fenced_hosts.len(),
                            fence.leases_invalidated
                        ),
                        Vec::new(),
                    )
                    .await;
                }
            }
        }
        if initial_summary.total == 0 {
            if self.config.auto_seed_code_surfaces {
                let _ = seed_code_surfaces_via_sink(
                    base_ctx.blackboard.as_ref(),
                    &M14FrontierSinkHandle,
                    &base_ctx.work_dir,
                    256,
                    Some("wave0-m01-seed"),
                    &base_ctx.agent_id,
                )
                .await;
            }
            let after_static = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
            if after_static.total == 0 {
                telemetry.seed_probe_ran = true;
                let (seed_steps, seed_usage, seed_complete, seed_summary) =
                    self.run_cold_seed_probe(goal_prompt, base_ctx, &iron_rules).await?;
                total_steps = total_steps.saturating_add(seed_steps);
                total_usage.accumulate(&seed_usage);
                let target_satisfied = self.is_target_goal_satisfied(base_ctx).await?;
                if target_satisfied || (self.config.target_flags == 0 && seed_complete) {
                    let final_out = match self.config.final_synthesis_mode {
                        FinalSynthesisMode::DeliverableReport => {
                            driver_frontier_report::run_deliverable_report_synthesis(
                                self,
                                goal_prompt,
                                base_ctx,
                                &mut telemetry,
                                &mut total_usage,
                                &mut total_steps,
                                (!seed_summary.is_empty()).then_some(seed_summary.as_str()),
                            )
                            .await?
                        }
                        FinalSynthesisMode::DiagnosticSummary => {
                            self.render_final_summary(
                                base_ctx,
                                &telemetry,
                                (!seed_summary.is_empty()).then_some(seed_summary.as_str()),
                            )
                            .await?
                        }
                    };
                    return Ok((
                        AgentRunOutcome {
                            task_id: TaskId::new(),
                            agent_id: base_ctx.agent_id.clone(),
                            executor_kind: ExecutorKind::Native,
                            final_output: final_out,
                            steps: total_steps.max(1),
                            usage: total_usage,
                            verified: true,
                            termination: RunTermination::Completed,
                            head_event_id: base_ctx.event_log.head().await?,
                        },
                        telemetry,
                    ));
                }
                // Never stall/exit with 0/0 after Wave 0: seed concrete targets from goal prompt.
                let after_seed = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                if after_seed.total == 0 {
                    let fallback = extract_fallback_root_surfaces(
                        goal_prompt,
                        &self.config.default_sink_dimensions,
                    );
                    let dim_refs: Vec<&str> = self
                        .config
                        .default_sink_dimensions
                        .iter()
                        .map(String::as_str)
                        .collect();
                    let _ = ingest_frontier_records(
                        base_ctx.blackboard.as_ref(),
                        &fallback,
                        &dim_refs,
                        Some("wave0-fallback-seed"),
                        &base_ctx.agent_id,
                    )
                    .await;
                }
            }
        }

        let is_resumed_session = initial_summary.total > 0;
        let pool_res = run_continuous_frontier_pool(
            self,
            goal_prompt,
            base_ctx,
            &tool_ctx,
            &iron_rules,
            is_resumed_session,
            started,
            &mut telemetry,
            &mut total_usage,
            &mut total_steps,
        )
        .await?;
        let termination = pool_res.termination;
        let goal_reached = pool_res.goal_reached;
        let last_synth_summary = pool_res.last_synth_summary;

        let final_summary_post = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        let verified = if self.config.target_flags > 0 {
            goal_reached
        } else {
            goal_reached
                || (matches!(termination, RunTermination::Completed)
                    && final_summary_post.total > 0
                    && final_summary_post.high_priority_remaining == 0)
        };
        let final_output = match self.config.final_synthesis_mode {
            FinalSynthesisMode::DeliverableReport => {
                driver_frontier_report::run_deliverable_report_synthesis(
                    self,
                    goal_prompt,
                    base_ctx,
                    &mut telemetry,
                    &mut total_usage,
                    &mut total_steps,
                    last_synth_summary.as_deref(),
                )
                .await?
            }
            FinalSynthesisMode::DiagnosticSummary => {
                self.render_final_summary(base_ctx, &telemetry, last_synth_summary.as_deref())
                    .await?
            }
        };

        Ok((
            AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: base_ctx.agent_id.clone(),
                executor_kind: ExecutorKind::Native,
                final_output,
                steps: total_steps.max(1),
                usage: total_usage,
                verified,
                termination,
                head_event_id: base_ctx.event_log.head().await?,
            },
            telemetry,
        ))
    }

    pub async fn run(
        &self,
        goal_prompt: &str,
        base_ctx: &ExecutionContext,
    ) -> Result<AgentRunOutcome> {
        let (outcome, _) = self.run_with_telemetry(goal_prompt, base_ctx).await?;
        Ok(outcome)
    }

    fn build_tool_context(&self, base_ctx: &ExecutionContext) -> ToolContext {
        let mut tctx = ToolContext::new(
            base_ctx.session_id.clone(),
            base_ctx.agent_id.clone(),
            base_ctx.work_dir.clone(),
        );
        tctx.workspace_root = base_ctx.workspace_root.clone();
        tctx.sandbox = base_ctx.sandbox.clone();
        tctx.sandbox_handle = base_ctx.sandbox_handle.clone();
        tctx.env = base_ctx.env.clone();
        if !tctx.env.contains_key(ARTIFACTS_DIR_ENV_VAR) {
            let env_override = std::env::var(ARTIFACTS_DIR_ENV_VAR).ok();
            let resolved = if env_override
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
                || base_ctx
                    .blackboard_path
                    .as_deref()
                    .and_then(Path::parent)
                    .is_some_and(|p| !p.as_os_str().is_empty())
            {
                let dir = resolve_persistent_artifacts_dir(
                    env_override.as_deref(),
                    base_ctx.blackboard_path.as_deref(),
                    &base_ctx.work_dir,
                );
                let _ = std::fs::create_dir_all(&dir);
                Some(dir)
            } else {
                ensure_artifacts_dir(&base_ctx.work_dir).ok()
            };
            if let Some(art_dir) = resolved {
                tctx.env.insert(
                    ARTIFACTS_DIR_ENV_VAR.to_owned(),
                    art_dir.display().to_string(),
                );
            }
        }
        tctx.cancel = base_ctx.cancel_rx.clone();
        tctx
    }

    /// Minimum wall-clock seconds needed for a newly dispatched Probe/Focus slot to execute at
    /// least one substantive tool step before soft wrap-up.
    pub(crate) const MIN_USEFUL_SLOT_WALL_SECS: u64 = 60;

    /// Computes the Synthesizer curation headroom reserved out of `budget.max_wall_secs`.
    pub(crate) fn wall_synth_reserve_secs(&self) -> u64 {
        let max_wall = self.config.budget.max_wall_secs;
        if max_wall == 0 {
            return 0;
        }
        self.config
            .synthesizer_timeout_secs
            .clamp(45, 120)
            .min(max_wall / 6)
    }

    /// Returns `true` when any hard outer budget limit (`max_steps`, `max_tokens`, or full
    /// `max_wall_secs`) has genuinely reached zero (avoiding integer-division early abort while
    /// active slots are still finishing wrap-up).
    pub(crate) fn is_hard_budget_exhausted(&self, steps: usize, tokens: u64, elapsed: Duration) -> bool {
        (self.config.budget.max_steps > 0 && steps >= self.config.budget.max_steps)
            || (self.config.budget.max_tokens > 0 && tokens >= self.config.budget.max_tokens)
            || (self.config.budget.max_wall_secs > 0
                && elapsed.as_secs() >= self.config.budget.max_wall_secs)
    }

    /// Returns `false` once remaining wall time cannot fund both a useful cold slot and final
    /// Synthesizer curation, preventing doomed 30s zombie slots near budget exhaustion.
    pub(crate) fn has_useful_slot_wall_budget(&self, elapsed: Duration) -> bool {
        let max_wall = self.config.budget.max_wall_secs;
        if max_wall == 0 {
            return true;
        }
        let remaining = max_wall.saturating_sub(elapsed.as_secs());
        remaining
            >= self
                .wall_synth_reserve_secs()
                .saturating_add(Self::MIN_USEFUL_SLOT_WALL_SECS)
    }

    /// Computes the maximum wall-clock budget (seconds) a newly dispatched Probe/Focus slot may
    /// consume so outer `budget.max_wall_secs` always retains headroom for Synthesizer curation.
    pub(crate) fn compute_slot_wall_budget_cap(&self, elapsed: Duration) -> Option<u64> {
        let max_wall = self.config.budget.max_wall_secs;
        if max_wall == 0 {
            return None;
        }
        let remaining = max_wall.saturating_sub(elapsed.as_secs());
        let slot_cap = remaining.saturating_sub(self.wall_synth_reserve_secs());
        Some(slot_cap.max(30).min(remaining.max(1)))
    }

    pub(crate) fn remaining_wall_secs(&self, elapsed: Duration) -> Option<u64> {
        let max_wall = self.config.budget.max_wall_secs;
        (max_wall > 0).then(|| max_wall.saturating_sub(elapsed.as_secs()))
    }

    pub(crate) fn remaining_budget_pct(&self, steps: usize, tokens: u64, elapsed: Duration) -> u8 {
        let mut min_pct = 100u8;
        if self.config.budget.max_steps > 0 {
            let rem = self.config.budget.max_steps.saturating_sub(steps);
            let pct = ((rem * 100) / self.config.budget.max_steps).min(100) as u8;
            min_pct = min_pct.min(pct);
        }
        if self.config.budget.max_tokens > 0 {
            let rem = self.config.budget.max_tokens.saturating_sub(tokens);
            let pct = ((rem * 100) / self.config.budget.max_tokens).min(100) as u8;
            min_pct = min_pct.min(pct);
        }
        if self.config.budget.max_wall_secs > 0 {
            let rem = self
                .config
                .budget
                .max_wall_secs
                .saturating_sub(elapsed.as_secs());
            let pct = ((rem * 100) / self.config.budget.max_wall_secs).min(100) as u8;
            min_pct = min_pct.min(pct);
        }
        min_pct
    }

    pub(crate) async fn is_target_goal_satisfied(&self, base_ctx: &ExecutionContext) -> Result<bool> {
        if self.config.target_flags == 0 {
            return Ok(false);
        }
        let m14_delivs = if self.config.allow_unverified_deliverable_early_exit {
            count_verified_deliverables(base_ctx.blackboard.as_ref()).await?
        } else {
            count_externally_verified_deliverables(base_ctx.blackboard.as_ref()).await?
        };
        if m14_delivs >= self.config.target_flags {
            return Ok(true);
        }
        let legacy = load_deliverables(base_ctx.blackboard.as_ref()).await?;
        let count = legacy
            .iter()
            .filter(|d| d.status == DeliverableStatus::Verified)
            .count();
        Ok(count >= self.config.target_flags)
    }

    /// Wave 0 cold seed probe: discovers initial surfaces on an empty `FrontierMatrix` and
    /// immediately destroys its ephemeral context.
    async fn run_cold_seed_probe(
        &self,
        goal_prompt: &str,
        base_ctx: &ExecutionContext,
        iron_rules: &[String],
    ) -> Result<(usize, TokenUsage, bool, String)> {
        run_cold_seed_probe(self, goal_prompt, base_ctx, iron_rules).await
    }

    async fn render_final_summary(
        &self,
        base_ctx: &ExecutionContext,
        telemetry: &FrontierDriverTelemetry,
        synth_summary: Option<&str>,
    ) -> Result<String> {
        let summary: FrontierSummary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        let evidence: Vec<EvidenceRecord> = load_active_evidence(base_ctx.blackboard.as_ref()).await?;
        let mut out = vec![format!(
            "[FrontierDriver Summary | scenario={} | waves={} | synth_calls={} | covered={}/{} | verified={} | high_priority_remaining={}]",
            self.config.scenario_id, telemetry.waves_executed, telemetry.synthesizer_invocations,
            summary.covered, summary.total, summary.verified, summary.high_priority_remaining
        )];
        if let Some(s) = synth_summary.filter(|s| !s.trim().is_empty()) {
            out.push(format!("Synthesis: {}", s.trim()));
        }
        if !evidence.is_empty() {
            out.push("Verified Evidence:".to_owned());
            for rec in &evidence {
                out.push(format!("- {}", format_evidence_log_line(rec)));
            }
        }
        Ok(out.join("\n"))
    }
}
