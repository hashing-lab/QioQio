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

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentTask, BlackboardStore, BudgetLimits, DefaultSessionState,
    EventLog, ExecutionContext, ExecutorKind, HarnessEngine, InMemoryEventLog, LlmProvider,
    PluginManager, RunTermination, SessionId, SessionState, TaskId, TokenUsage, ToolContext,
    ToolRegistry,
};
use qioqio_plugins::m01_exact_search::surface_seed::seed_code_surfaces_via_sink;
use qioqio_plugins::m04_state_blackboard::deliverables::load_deliverables;
use qioqio_plugins::m04_state_blackboard::types::DeliverableStatus;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, FrontierPump, ProbeExpectedJson, ProbeProgressTracker,
    ProbeRuntimeGuardPlugin, SlotGear, SlotGearController, build_cold_probe_scope_plugin,
};
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, AnalysisAspect, ArtifactCommitRequest, DetachedLeaseManager, EvidenceKind,
    EvidenceRecord, EvidenceWriteInput, FRONTIER_SINK_ENV_VAR, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSummary, FrontierWavePhase, InvariantPriority, InvariantScope,
    M14FrontierSinkHandle, MAX_PROTOCOL_INVARIANTS, ObservedServiceEndpoint, ReopenScope,
    ServiceRebindReport, SinkIngestContext, apply_volatile_binding_fence, commit_artifact,
    count_externally_verified_deliverables, count_verified_deliverables, emit_m14_ledger_log,
    ensure_artifacts_dir, extract_target_host, format_evidence_log_line, ingest_frontier_records,
    ingest_frontier_sink_delta_extended, invalidate_ephemeral_leases_on_resume,
    load_active_evidence, match_and_rebind_rotated_services, normalize_host_key, record_evidence,
    recover_orphaned_in_progress_cells, register_protocol_invariant_scoped,
    resolve_persistent_artifacts_dir,
};
use qioqio_profiles::ProfileConfig;
use serde::{Deserialize, Serialize};

use crate::progress::ProgressReporter;

use super::DEFAULT_STATIC_PREFIX;
use super::driver_frontier_helpers::{
    DEFAULT_SEED_TIMEOUT_SECS, DEFAULT_SYNTH_FINAL_TIMEOUT_SECS, DEFAULT_SYNTH_MAX_CELLS,
    DEFAULT_SYNTH_MAX_EVIDENCE, DEFAULT_SYNTH_TIMEOUT_SECS, extract_fallback_root_surfaces,
    extract_goal_endpoints, normalize_relative_records_for_goal, parse_seed_payload,
};
use super::driver_frontier_pool::run_continuous_frontier_pool;
use super::timeout_scale::{
    effective_probe_max_steps, effective_seed_timeout_secs, effective_wall_secs_override,
};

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
    pub synthesizer_effort: Option<qioqio_core::ReasoningEffort>,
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
    pub synth_max_evidence: usize,
    pub synthesizer_timeout_secs: u64,
    pub synthesizer_final_timeout_secs: u64,
    pub default_sink_dimensions: Vec<String>,
    pub budget: BudgetLimits,
    pub auto_seed_code_surfaces: bool,
    pub max_protocol_invariants: usize,
    pub async_synthesizer: bool,
    pub enable_service_rebind: bool,
}

impl Default for FrontierDriverConfig {
    fn default() -> Self {
        Self {
            scenario_id: "cyber".to_owned(),
            static_system_prefix: DEFAULT_STATIC_PREFIX.to_owned(),
            synthesizer_system_prefix: None,
            worker_model: "worker".to_owned(),
            synthesizer_model: "planner".to_owned(),
            synthesizer_effort: None,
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
            synth_max_evidence: DEFAULT_SYNTH_MAX_EVIDENCE,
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
        let max_waves = (budget.max_steps / step_divisor).clamp(4, 64);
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
        let synthesizer_model = profile
            .roles
            .get("planner")
            .or_else(|| profile.roles.get("reviewer"))
            .and_then(|r| r.model.clone())
            .unwrap_or_else(|| profile.model.default_model.clone());

        let synthesizer_effort = super::model_override::resolve_synthesizer_effort_override(
            profile,
            &super::model_override::effective_active_model_for_role(profile, "planner"),
        )
        .or_else(|| {
            super::model_override::resolve_synthesizer_effort_override(profile, &synthesizer_model)
        });

        Self {
            scenario_id: profile.scenario.id.clone(),
            static_system_prefix,
            synthesizer_system_prefix: None,
            worker_model,
            synthesizer_model,
            synthesizer_effort,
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
            synth_max_evidence: m14.synth_max_evidence.clamp(8, 128),
            synthesizer_timeout_secs: m14.synthesizer_timeout_secs.clamp(15, 1_800),
            synthesizer_final_timeout_secs: m14.synthesizer_final_timeout_secs.clamp(15, 1_800),
            default_sink_dimensions: m14.default_sink_dimensions.clone(),
            budget,
            auto_seed_code_surfaces: profile.scenario.id == "code-audit",
            max_protocol_invariants: m14.max_protocol_invariants.max(1),
            async_synthesizer: m14.enable_async_synthesizer,
            enable_service_rebind: m14.enable_service_rebind,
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
    tool_registry: Arc<RwLock<ToolRegistry>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    lease_manager: Arc<DetachedLeaseManager>,
    seed_plugins: Vec<Arc<dyn qioqio_core::HarnessPlugin>>,
    progress: Option<Arc<ProgressReporter>>,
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
            tool_registry,
            frontier_ledger,
            lease_manager,
            seed_plugins: Vec::new(),
            progress: None,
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

    pub(crate) fn synthesizer_llm(&self) -> &Arc<dyn LlmProvider> {
        &self.synthesizer_llm
    }

    pub(crate) fn tool_registry(&self) -> &Arc<RwLock<ToolRegistry>> {
        &self.tool_registry
    }

    pub(crate) fn progress(&self) -> Option<&Arc<ProgressReporter>> {
        self.progress.as_ref()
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
        let goal_endpoints = extract_goal_endpoints(goal_prompt);
        if !goal_endpoints.is_empty() {
            let rule = format!("Target endpoints: {}", goal_endpoints.join(", "));
            if let Ok(inv) = register_protocol_invariant_scoped(
                base_ctx.blackboard.as_ref(),
                "target_endpoints",
                &rule,
                InvariantScope::Global,
                InvariantPriority::Critical,
                Some("goal-endpoints"),
                self.config.max_protocol_invariants,
                &base_ctx.agent_id,
            )
            .await
            {
                emit_m14_ledger_log(
                    base_ctx.session.as_ref(),
                    &base_ctx.agent_id,
                    "m14_invariant",
                    format!("+invariant [{}]: {}", inv.key, inv.rule),
                    Vec::new(),
                )
                .await;
            }
        }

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
        let initial_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        if initial_summary.total > 0 {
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
                if seed_complete || self.is_target_goal_satisfied(base_ctx).await? {
                    let final_out = self
                        .render_final_summary(
                            base_ctx,
                            &telemetry,
                            (!seed_summary.is_empty()).then_some(seed_summary.as_str()),
                        )
                        .await?;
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

        let pool_res = run_continuous_frontier_pool(
            self,
            goal_prompt,
            base_ctx,
            &tool_ctx,
            &iron_rules,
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
        let final_output = self
            .render_final_summary(base_ctx, &telemetry, last_synth_summary.as_deref())
            .await?;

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
        let seed_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let seed_sid = SessionId::new();
        let parent_reads =
            qioqio_tools::explicit_read_grants::list_session_read_grants(&base_ctx.session_id);
        let parent_writes =
            qioqio_tools::approved_write_scope::list_session_writable_roots(&base_ctx.session_id);
        if !parent_reads.is_empty() {
            qioqio_tools::explicit_read_grants::grant_session_read_paths(&seed_sid, parent_reads);
        }
        if !parent_writes.is_empty() {
            qioqio_tools::approved_write_scope::grant_session_writable_roots(
                &seed_sid,
                parent_writes,
            );
        }
        struct SeedGrantCleanup(SessionId);
        impl Drop for SeedGrantCleanup {
            fn drop(&mut self) {
                qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
                qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
            }
        }
        let _seed_grant_cleanup = SeedGrantCleanup(seed_sid.clone());
        let seed_tool_steps = if self.config.max_steps_per_probe == 0 {
            0
        } else {
            self.config.max_steps_per_probe.clamp(6, 16)
        };
        let seed_wall_secs = effective_seed_timeout_secs(DEFAULT_SEED_TIMEOUT_SECS);
        let seed_escalation = FocusEscalationConfig {
            enabled: false,
            ..FocusEscalationConfig::default()
        };
        let seed_gear = Arc::new(SlotGearController::new(
            SlotGear::Probe,
            seed_tool_steps,
            seed_wall_secs,
            0,
            0,
            0,
            seed_escalation,
            Arc::new(ProbeProgressTracker::new()),
            None,
        ));
        let seed_budget = BudgetLimits {
            max_steps: if seed_tool_steps == 0 {
                0
            } else {
                seed_tool_steps.saturating_add(3)
            },
            max_tokens: 0,
            max_wall_secs: seed_gear.deadlock_safety_cap_secs(),
        };
        let raw_seed_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            seed_sid.clone(),
            Arc::clone(&seed_log),
            seed_budget,
            iron_rules.to_vec(),
        ));
        let seed_liveness = self.pump.liveness_tracker();
        let seed_session: Arc<dyn SessionState> = match &seed_liveness {
            Some(tracker) => qioqio_plugins::LivenessObservingSession::wrap(
                raw_seed_session,
                Arc::clone(tracker),
            ),
            None => raw_seed_session,
        };
        let seed_agent = AgentId::from_string("frontier-seed-wave0");
        let pm = Arc::new(PluginManager::new(1));
        for base in &self.seed_plugins {
            let pid = base.metadata().id.as_str();
            // Exclude M02/M04/M11/M14 so Wave 0 shares the exact frozen static_system_prefix
            // with Wave 1..N cold workers and the stateless Synthesizer (PrefixStabilityGuard epoch 0).
            if pid != "m02_progressive_skills"
                && pid != "m04_state_blackboard"
                && pid != "m11_multi_agent_orchestrator"
                && pid != "m14_frontier_ledger"
            {
                let mut tmp = ToolRegistry::new();
                let _ = pm.mount(Arc::clone(base), &mut tmp);
            }
        }
        let aspect_choices = AnalysisAspect::ALL
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let wrap_up_msg = format!(
            "[FINAL WRAP-UP STEP] Wave 0 discovery tool budget ({seed_tool_steps}) reached. Do NOT call any more tools. Reserve kind=\"deliverable\" strictly for final mission deliverables (use \"verified_fact\" for observations/saved files). Reply immediately with ONLY this JSON object summarizing EVERY concrete surface/artifact, verified protocol invariant, evidence, and downloaded files/artifacts discovered above (choose dims from {aspect_choices} or concise target-matched aspect tags; use trust=\"confirmed\" ONLY for live-observed targets and \"inferred\" for guesses): {{\"surfaces\":[{{\"uri\":\"<endpoint_or_artifact_id>\",\"dims\":[\"<aspect_or_tag>\"],\"trust\":\"confirmed|inferred|isolated_noise\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\",\"host\":\"<optional>\",\"priority\":\"normal|high|critical\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"new_artifacts\":[{{\"kind\":\"source_dump|raw_spill|verified_script|binary_sample|structured_data\",\"source_path\":\"...\",\"target_host\":\"<optional>\"}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}."
        );
        {
            let mut tmp = ToolRegistry::new();
            pm.mount(build_cold_probe_scope_plugin(), &mut tmp)?;
            let mut seed_guard = ProbeRuntimeGuardPlugin::new(
                seed_tool_steps,
                wrap_up_msg,
                Some(Arc::clone(&base_ctx.session)),
            )
            .with_gear_controller(Arc::clone(&seed_gear))
            .with_inference_profiles(self.pump.pump_config().inference_profiles.clone(), None)
            .with_expected_json(ProbeExpectedJson::AnyJsonObject);
            if let Some(tracker) = &seed_liveness {
                seed_guard = seed_guard.with_liveness_tracker(Arc::clone(tracker));
            }
            pm.mount(Arc::new(seed_guard), &mut tmp)?;
        }

        let work_dir_display = base_ctx.work_dir.display();
        let seed_steps_label = if seed_tool_steps == 0 {
            "unlimited".to_owned()
        } else {
            seed_tool_steps.to_string()
        };
        let prompt = format!(
            "<mission_context>\n{goal_prompt}\n</mission_context>\n\n<frontier_seed_probe>\nwave: 0\ntool_step_budget: {seed_steps_label}\nwork_dir: {work_dir_display} (use this exact cwd for bash_pty/mux_session; do not invent /workspace)\ninstructions: Perform fast initial discovery to map concrete target surfaces or local artifacts, observed technical protocol invariants, initial evidence, and downloaded samples/source files. Stream discoveries/artifacts to $QIOQIO_FRONTIER_SINK as JSONL as you go (e.g. {{\"record_kind\":\"artifact\",\"artifact_kind\":\"binary_sample|source_dump\",\"source_path\":\"...\"}} so later cold workers reuse them via $QIOQIO_ARTIFACTS_DIR). Choose surface dims from canonical aspects ({aspect_choices}) or concise target-matched aspect tags rather than forcing HTTP access tags onto local artifacts/modules; set trust=\"confirmed\" ONLY for live-observed targets/artifacts and \"inferred\" for static/guessed candidates. Record ONLY observed target technical mechanics in invariants (NEVER restate scope or safety policies). OVERRIDE any outer output format for this Wave 0 turn — when ready (or on final wrap-up), return ONLY JSON: {{\"surfaces\":[{{\"uri\":\"<endpoint_or_artifact_id>\",\"dims\":[\"<aspect_or_tag>\"],\"trust\":\"confirmed|inferred|isolated_noise\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\",\"host\":\"<optional>\",\"priority\":\"normal|high|critical\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"new_artifacts\":[{{\"kind\":\"source_dump|raw_spill|verified_script|binary_sample|structured_data\",\"source_path\":\"...\",\"target_host\":\"<optional>\"}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}. Use kind=\"verified_fact\" for normal findings/saved files, \"interesting_primitive\" for high-value leads, and reserve kind=\"deliverable\" STRICTLY for verified final mission deliverables.\n</frontier_seed_probe>"
        );
        let task = AgentTask {
            task_id: TaskId::new(),
            prompt,
            role: "frontier_seed".to_owned(),
            static_system_prefix: self.config.static_system_prefix.clone(),
            model: self.config.worker_model.clone(),
            budget: seed_budget,
            metadata: BTreeMap::new(),
        };
        let exec_ctx = ExecutionContext {
            session_id: seed_sid,
            agent_id: seed_agent.clone(),
            workspace_root: base_ctx.workspace_root.clone(),
            work_dir: base_ctx.work_dir.clone(),
            session: seed_session,
            event_log: Arc::clone(&seed_log),
            blackboard: Arc::clone(&base_ctx.blackboard),
            sandbox: base_ctx.sandbox.clone(),
            sandbox_handle: base_ctx.sandbox_handle.clone(),
            plugin_manager: Some(Arc::clone(&pm)),
            tool_registry: Some(Arc::clone(&self.tool_registry)),
            blackboard_path: base_ctx.blackboard_path.clone(),
            env: base_ctx.env.clone(),
            cancel_rx: base_ctx.cancel_rx.clone(),
        };
        let seed_llm = self
            .pump
            .probe_llm()
            .unwrap_or_else(|| Arc::clone(&self.synthesizer_llm));
        let engine = HarnessEngine::with_default_dispatcher(
            seed_llm,
            pm,
            Arc::clone(&self.tool_registry),
        );
        let outcome = match engine.run(task, &exec_ctx).await {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Wave 0 seed probe aborted; flushing sink delta and falling back to Wave 1"
                );
                AgentRunOutcome {
                    task_id: TaskId::new(),
                    agent_id: seed_agent.clone(),
                    executor_kind: ExecutorKind::Native,
                    final_output: String::new(),
                    steps: 0,
                    usage: TokenUsage::default(),
                    verified: false,
                    termination: RunTermination::Blocked {
                        reason: err.to_string(),
                    },
                    head_event_id: seed_log.head().await.ok().flatten(),
                }
            }
        };
        let ev_id = outcome
            .head_event_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "wave0-seed".to_owned());

        let artifacts_dir: Option<std::path::PathBuf> = base_ctx
            .env
            .get(ARTIFACTS_DIR_ENV_VAR)
            .map(std::path::PathBuf::from)
            .or_else(|| {
                base_ctx
                    .blackboard_path
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| {
                        resolve_persistent_artifacts_dir(None, base_ctx.blackboard_path.as_deref(), p)
                    })
            });
        if let Some(dir) = &artifacts_dir {
            let _ = std::fs::create_dir_all(dir);
        }

        if let Some(sink_path) = base_ctx.env.get(FRONTIER_SINK_ENV_VAR)
            && let Some(m14) = &self.frontier_ledger
        {
            let dim_refs: Vec<&str> = self
                .config
                .default_sink_dimensions
                .iter()
                .map(String::as_str)
                .collect();
            let _ = ingest_frontier_sink_delta_extended(
                base_ctx.blackboard.as_ref(),
                Path::new(sink_path),
                &m14.sink_cursors(),
                &dim_refs,
                Some(ev_id.as_str()),
                &seed_agent,
                SinkIngestContext {
                    event_log: Some(seed_log.as_ref()),
                    artifacts_dir: artifacts_dir.as_deref(),
                    work_dir: Some(&base_ctx.work_dir),
                    tool_exit_code: Some(0),
                    lease_manager: self.pump.lease_manager().as_deref(),
                    converge_dimensions: m14.config().enable_dimension_convergence,
                },
            )
            .await;
        }

        let mut payload = parse_seed_payload(&outcome.final_output);
        normalize_relative_records_for_goal(&mut payload.surfaces, goal_prompt);
        if let Some(art_dir) = &artifacts_dir {
            for art in &payload.new_artifacts {
                if art.source_path.trim().is_empty() {
                    continue;
                }
                let raw_p = std::path::PathBuf::from(art.source_path.trim());
                let resolved = if raw_p.is_relative() {
                    base_ctx.work_dir.join(&raw_p)
                } else {
                    raw_p
                };
                if let Ok(saved) = commit_artifact(
                    base_ctx.blackboard.as_ref(),
                    Some(seed_log.as_ref()),
                    art_dir,
                    ArtifactCommitRequest {
                        kind: art.kind,
                        source_path: resolved,
                        target_host: art.target_host.clone(),
                        label: art.label.clone(),
                        evidence_event_id: ev_id.clone(),
                        tool_exit_code: Some(0),
                        author: seed_agent.clone(),
                    },
                )
                .await
                {
                    emit_m14_ledger_log(
                        base_ctx.session.as_ref(),
                        &seed_agent,
                        "m14_artifact",
                        format!("wave0 committed shared artifact {}", saved.rel_path),
                        Vec::new(),
                    )
                    .await;
                }
            }
        }
        if !payload.surfaces.is_empty() {
            let dim_refs: Vec<&str> = self.config.default_sink_dimensions.iter().map(String::as_str).collect();
            if let Ok(rep) = ingest_frontier_records(base_ctx.blackboard.as_ref(), &payload.surfaces, &dim_refs, Some(ev_id.as_str()), &seed_agent).await {
                let sample: Vec<String> = payload.surfaces.iter().take(6).map(|s| s.uri.clone()).collect();
                emit_m14_ledger_log(base_ctx.session.as_ref(), &seed_agent, "m14_seed", format!("wave0 seeded +{} cells ({} surfaces)", rep.cells_created, payload.surfaces.len()), sample).await;
            }
        }
        for inv in &payload.invariants {
            if let Ok(saved) = register_protocol_invariant_scoped(
                base_ctx.blackboard.as_ref(),
                &inv.key,
                &inv.rule,
                inv.effective_scope(),
                inv.priority,
                Some(ev_id.as_str()),
                self.config.max_protocol_invariants,
                &seed_agent,
            )
            .await
            {
                emit_m14_ledger_log(base_ctx.session.as_ref(), &seed_agent, "m14_invariant", format!("+invariant [{}]: {}", saved.key, saved.rule), Vec::new()).await;
            }
        }
        for fact in &payload.evidence {
            let effective_kind = if fact.kind == EvidenceKind::Deliverable && !payload.goal_complete
            {
                EvidenceKind::VerifiedFact
            } else {
                fact.kind
            };
            let reopen_scope = if fact.is_credential_or_pivot == Some(true) {
                ReopenScope::CrossSurface
            } else if fact.reopen_scope != ReopenScope::None {
                fact.reopen_scope
            } else if fact.target.is_some() {
                ReopenScope::Target
            } else {
                ReopenScope::None
            };
            if let Ok(ev_out) = record_evidence(
                base_ctx.blackboard.as_ref(),
                Some(seed_log.as_ref()),
                false,
                EvidenceWriteInput {
                    kind: effective_kind,
                    key: fact.key.clone(),
                    target_surface: fact.target.clone(),
                    value: fact.value.clone(),
                    evidence_event_id: ev_id.clone(),
                    spill_path: fact.spill_path.clone(),
                    supersedes: Vec::new(),
                    reopen_scope,
                    author: seed_agent.clone(),
                },
            ).await {
                emit_m14_ledger_log(base_ctx.session.as_ref(), &seed_agent, "m14_evidence", format_evidence_log_line(&ev_out.record), Vec::new()).await;
            }
        }

        Ok((
            outcome.steps,
            outcome.usage,
            payload.goal_complete,
            payload.summary,
        ))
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
