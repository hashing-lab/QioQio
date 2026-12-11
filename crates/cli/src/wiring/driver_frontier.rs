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
    AgentId, AgentRunOutcome, AgentTask, BudgetLimits, CacheHint, CacheMode, ChatMessage,
    DefaultSessionState, EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorKind,
    HarnessEngine, InMemoryEventLog, LlmProvider, LlmRequest, PluginManager, ReasoningEffort,
    RunTermination, SessionId, SessionState, TaskId, TokenUsage, ToolContext, ToolRegistry,
};
use qioqio_plugins::m01_exact_search::surface_seed::seed_code_surfaces_via_sink;
use qioqio_plugins::m04_state_blackboard::deliverables::load_deliverables;
use qioqio_plugins::m04_state_blackboard::types::DeliverableStatus;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierWaveOptions, FrontierWaveResult, ProbeExpectedJson,
    ProbeRuntimeGuardPlugin, build_cold_probe_scope_plugin, compute_soft_wrap_after_secs,
};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceKind, EvidenceRecord, EvidenceWriteInput, FRONTIER_SINK_ENV_VAR, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSummary, FrontierWavePhase, M14FrontierSinkHandle, ReopenScope,
    count_externally_verified_deliverables, count_interesting_primitives,
    count_verified_deliverables, emit_m14_ledger_log, format_evidence_log_line,
    ingest_frontier_records, load_active_evidence, load_protocol_invariants, record_evidence,
    register_protocol_invariant, retire_frontier_cells, retire_protocol_invariant,
};
use qioqio_profiles::ProfileConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::progress::ProgressReporter;

use super::DEFAULT_STATIC_PREFIX;
use super::driver_frontier_helpers::{
    SynthesizerDirective, SynthesizerPromptLimits, extract_fallback_root_surfaces,
    extract_goal_endpoints, parse_seed_payload, parse_synthesizer_directive,
    render_synthesizer_prompt,
};
use super::timeout_scale::{
    effective_probe_max_steps, effective_seed_timeout_secs, effective_synth_timeout_ms,
    effective_wall_secs_override,
};

/// Configuration for [`FrontierDriver`] derived from `ProfileConfig` (`M11` + `M14` + `M07`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontierDriverConfig {
    pub scenario_id: String,
    pub static_system_prefix: String,
    pub worker_model: String,
    pub synthesizer_model: String,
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
    pub default_sink_dimensions: Vec<String>,
    pub budget: BudgetLimits,
    pub auto_seed_code_surfaces: bool,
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

        Self {
            scenario_id: profile.scenario.id.clone(),
            static_system_prefix,
            worker_model,
            synthesizer_model,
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
            default_sink_dimensions: m14.default_sink_dimensions.clone(),
            budget,
            auto_seed_code_surfaces: profile.scenario.id == "code-audit",
        }
    }
}

/// Objective diagnostic report produced alongside `AgentRunOutcome`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierDriverTelemetry {
    pub waves_executed: usize,
    pub synthesizer_invocations: usize,
    pub annealing_activated: bool,
    pub seed_probe_ran: bool,
    pub phases_visited: Vec<FrontierWavePhase>,
}

/// Pure Rust IoC driver for `DriverKind::Frontier`.
pub struct FrontierDriver {
    config: FrontierDriverConfig,
    pump: FrontierPump,
    synthesizer_llm: Arc<dyn LlmProvider>,
    tool_registry: Arc<RwLock<ToolRegistry>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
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
        Self {
            config,
            pump,
            synthesizer_llm,
            tool_registry,
            frontier_ledger,
            seed_plugins: Vec::new(),
            progress: None,
        }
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

        let iron_rules = base_ctx.session.pinned_constraints().await;
        let tool_ctx = self.build_tool_context(base_ctx);
        let goal_endpoints = extract_goal_endpoints(goal_prompt);
        if !goal_endpoints.is_empty() {
            let rule = format!("Target endpoints: {}", goal_endpoints.join(", "));
            if let Ok(inv) = register_protocol_invariant(
                base_ctx.blackboard.as_ref(),
                "target_endpoints",
                &rule,
                Some("goal-endpoints"),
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

        // Wave 0: Objective resume OR deterministic static seed OR single cold seed probe.
        let initial_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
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

        let mut zero_gain_waves: u32 = 0;
        let mut last_synthesized_primitives: usize = 0;
        let mut last_synth_wave: usize = 0;
        let mut last_synth_summary: Option<String> = None;
        let mut termination = RunTermination::Completed;
        let mut goal_reached = false;

        for wave_idx in 1..=self.config.max_waves {
            if base_ctx
                .cancel_rx
                .as_ref()
                .is_some_and(|rx| *rx.borrow())
            {
                termination = RunTermination::Cancelled;
                break;
            }

            let remaining_pct = self.remaining_budget_pct(
                total_steps,
                total_usage.total(),
                started.elapsed(),
            );
            if remaining_pct == 0 {
                termination = RunTermination::BudgetExceeded {
                    reason: "frontier driver budget exhausted".to_owned(),
                };
                break;
            }

            let annealing = remaining_pct < self.config.anneal_budget_remaining_pct;
            if annealing {
                telemetry.annealing_activated = true;
            }

            let pre_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
            let wave_opts = FrontierWaveOptions {
                concurrency: Some(self.config.concurrency),
                max_steps_per_probe: Some(self.config.max_steps_per_probe),
                freeze_inferred: annealing,
                reasoning_effort_override: annealing.then_some(ReasoningEffort::High),
                model_override: annealing.then(|| self.config.synthesizer_model.clone()),
            };

            if let Some(prog) = &self.progress {
                prog.emit_stage(
                    &format!("frontier-wave-{wave_idx}"),
                    &ExecutorKind::Native,
                    Some(if annealing {
                        &self.config.synthesizer_model
                    } else {
                        &self.config.worker_model
                    }),
                );
            }

            let wave = self
                .pump
                .pump_wave_with_options(
                    Arc::clone(&base_ctx.blackboard),
                    &base_ctx.session_id,
                    &tool_ctx,
                    wave_opts,
                    &iron_rules,
                )
                .await?;

            telemetry.waves_executed += 1;
            if telemetry.phases_visited.last() != Some(&wave.phase) {
                telemetry.phases_visited.push(wave.phase);
            }
            total_steps = total_steps.saturating_add(wave.used_steps_total.max(1));
            total_usage.accumulate(&wave.total_usage);

            self.emit_wave_event(base_ctx, wave_idx, &wave, annealing)
                .await;

            if wave.dispatched == 0 {
                // Frontier exhausted: invoke stateless Synthesizer if evidence exists or target goal is unmet.
                let ev_count = load_active_evidence(base_ctx.blackboard.as_ref())
                    .await
                    .map(|v| v.len())
                    .unwrap_or(0);
                let unmet_goal = self.config.target_flags > 0 && !goal_reached;
                let max_exhausted_synth = if unmet_goal { 2 } else { 1 };
                if (ev_count > 0 || unmet_goal)
                    && telemetry.synthesizer_invocations < max_exhausted_synth
                {
                    match self
                        .invoke_stateless_synthesizer(
                            goal_prompt,
                            base_ctx,
                            "frontier_exhausted_final_synthesis",
                        )
                        .await
                    {
                        Ok((synth_usage, directive)) => {
                            telemetry.synthesizer_invocations += 1;
                            total_steps = total_steps.saturating_add(1);
                            total_usage.accumulate(&synth_usage);
                            if let Some(s) = directive.final_summary {
                                last_synth_summary = Some(s);
                            }
                            if directive.goal_complete {
                                goal_reached = true;
                                break;
                            }
                            let post_synth =
                                FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                            if post_synth.high_priority_remaining > 0 || post_synth.uncovered > 0 {
                                continue;
                            }
                        }
                        Err(err) => {
                            emit_m14_ledger_log(
                                base_ctx.session.as_ref(),
                                &base_ctx.agent_id,
                                "frontier_synthesizer",
                                format!("synthesizer failed (exhausted): {err}"),
                                Vec::new(),
                            )
                            .await;
                        }
                    }
                }
                break;
            }

            let post_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
            let wave_gain = wave.verified_facts_delta > 0
                || wave.reopened_delta > 0
                || wave.invariants_delta > 0
                || post_summary.total > pre_summary.total;
            if wave_gain {
                zero_gain_waves = 0;
            } else {
                zero_gain_waves = zero_gain_waves.saturating_add(1);
            }

            if self.is_target_goal_satisfied(base_ctx).await? {
                goal_reached = true;
                break;
            }

            let primitives = count_interesting_primitives(base_ctx.blackboard.as_ref())
                .await
                .unwrap_or(0);
            let primitive_trigger = primitives >= self.config.synthesizer_primitive_threshold
                && primitives > last_synthesized_primitives;
            let plateau_trigger = zero_gain_waves >= self.config.synthesizer_plateau_waves;
            let new_evidence_trigger = wave.verified_facts_delta > 0
                && (last_synth_wave == 0
                    || wave_idx >= last_synth_wave.saturating_add(2)
                    || wave.reopened_delta > 0);

            if new_evidence_trigger || primitive_trigger || plateau_trigger {
                let trigger_reason = if new_evidence_trigger {
                    "new_verified_evidence"
                } else if primitive_trigger {
                    "interesting_primitives_threshold"
                } else {
                    "plateau_zero_gain_review"
                };
                if primitive_trigger {
                    last_synthesized_primitives = primitives;
                }
                if plateau_trigger {
                    zero_gain_waves = 0;
                }
                match self
                    .invoke_stateless_synthesizer(goal_prompt, base_ctx, trigger_reason)
                    .await
                {
                    Ok((synth_usage, directive)) => {
                        last_synth_wave = wave_idx;
                        telemetry.synthesizer_invocations += 1;
                        total_steps = total_steps.saturating_add(1);
                        total_usage.accumulate(&synth_usage);
                        if let Some(s) = directive.final_summary {
                            last_synth_summary = Some(s);
                        }
                        if directive.goal_complete {
                            let post_s =
                                FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                            if post_s.high_priority_remaining == 0
                                || self.is_target_goal_satisfied(base_ctx).await?
                            {
                                goal_reached = true;
                                break;
                            }
                        }
                    }
                    Err(err) => {
                        emit_m14_ledger_log(
                            base_ctx.session.as_ref(),
                            &base_ctx.agent_id,
                            "frontier_synthesizer",
                            format!("synthesizer transient error (continuing waves): {err}"),
                            Vec::new(),
                        )
                        .await;
                    }
                }
            }
        }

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
        tctx.cancel = base_ctx.cancel_rx.clone();
        tctx
    }

    fn remaining_budget_pct(&self, steps: usize, tokens: u64, elapsed: Duration) -> u8 {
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

    async fn is_target_goal_satisfied(&self, base_ctx: &ExecutionContext) -> Result<bool> {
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
        let seed_wall_secs = effective_seed_timeout_secs(180);
        let seed_budget = BudgetLimits {
            max_steps: if seed_tool_steps == 0 {
                0
            } else {
                seed_tool_steps.saturating_add(2)
            },
            max_tokens: self.config.budget.max_tokens.clamp(4_000, 250_000),
            max_wall_secs: seed_wall_secs,
        };
        let seed_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            seed_sid.clone(),
            Arc::clone(&seed_log),
            seed_budget,
            iron_rules.to_vec(),
        ));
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
        let wrap_up_msg = format!(
            "[FINAL WRAP-UP STEP] Wave 0 discovery tool budget ({seed_tool_steps}) reached. Do NOT call any more tools. Reserve kind=\"deliverable\" strictly for final mission deliverables (use \"verified_fact\" for observations/saved files). Reply immediately with ONLY this JSON object summarizing EVERY concrete surface/endpoint, verified protocol invariant, and evidence discovered above: {{\"surfaces\":[{{\"uri\":\"METHOD /path\",\"dims\":[\"access\",\"input\"],\"trust\":\"confirmed\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}."
        );
        {
            let mut tmp = ToolRegistry::new();
            pm.mount(build_cold_probe_scope_plugin(), &mut tmp)?;
            let soft_wrap_secs = compute_soft_wrap_after_secs(seed_budget.max_wall_secs);
            pm.mount(
                Arc::new(
                    ProbeRuntimeGuardPlugin::new(
                        seed_tool_steps,
                        wrap_up_msg,
                        Some(Arc::clone(&base_ctx.session)),
                    )
                    .with_soft_wrap_after(Duration::from_secs(soft_wrap_secs))
                    .with_expected_json(ProbeExpectedJson::AnyJsonObject),
                ),
                &mut tmp,
            )?;
        }

        let work_dir_display = base_ctx.work_dir.display();
        let seed_steps_label = if seed_tool_steps == 0 {
            "unlimited".to_owned()
        } else {
            seed_tool_steps.to_string()
        };
        let prompt = format!(
            "<mission_context>\n{goal_prompt}\n</mission_context>\n\n<frontier_seed_probe>\nwave: 0\ntool_step_budget: {seed_steps_label}\nwork_dir: {work_dir_display} (use this exact cwd for bash_pty/mux_session; do not invent /workspace)\ninstructions: Perform fast initial discovery to map concrete target surfaces, observed technical protocol invariants, and initial evidence. Append discovered surfaces to $QIOQIO_FRONTIER_SINK as JSONL (or call frontier_upsert / frontier_register_invariant) as you go. Record ONLY observed target technical mechanics in invariants (NEVER restate scope or safety policies). OVERRIDE any outer output format for this Wave 0 turn — when ready (or on final wrap-up), return ONLY JSON: {{\"surfaces\":[{{\"uri\":\"METHOD /path\",\"dims\":[\"access\",\"input\"],\"trust\":\"confirmed\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}. Use kind=\"verified_fact\" for normal findings/saved files, \"interesting_primitive\" for high-value leads, and reserve kind=\"deliverable\" STRICTLY for verified final mission deliverables.\n</frontier_seed_probe>"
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
        let engine = HarnessEngine::with_default_dispatcher(
            Arc::clone(&self.synthesizer_llm),
            pm,
            Arc::clone(&self.tool_registry),
        );
        let outcome = engine.run(task, &exec_ctx).await?;
        let ev_id = outcome
            .head_event_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "wave0-seed".to_owned());

        if let Some(sink_path) = base_ctx.env.get(FRONTIER_SINK_ENV_VAR)
            && let Some(m14) = &self.frontier_ledger
        {
            let _ = m14
                .ingest_sink_path(
                    base_ctx.blackboard.as_ref(),
                    Path::new(sink_path),
                    Some(ev_id.as_str()),
                    &seed_agent,
                )
                .await;
        }

        let payload = parse_seed_payload(&outcome.final_output);
        if !payload.surfaces.is_empty() {
            let dim_refs: Vec<&str> = self.config.default_sink_dimensions.iter().map(String::as_str).collect();
            if let Ok(rep) = ingest_frontier_records(base_ctx.blackboard.as_ref(), &payload.surfaces, &dim_refs, Some(ev_id.as_str()), &seed_agent).await {
                let sample: Vec<String> = payload.surfaces.iter().take(6).map(|s| s.uri.clone()).collect();
                emit_m14_ledger_log(base_ctx.session.as_ref(), &seed_agent, "m14_seed", format!("wave0 seeded +{} cells ({} surfaces)", rep.cells_created, payload.surfaces.len()), sample).await;
            }
        }
        for inv in &payload.invariants {
            if let Ok(saved) = register_protocol_invariant(base_ctx.blackboard.as_ref(), &inv.key, &inv.rule, Some(ev_id.as_str()), &seed_agent).await {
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

    /// Invokes a 0-history strong-reasoning `Synthesizer` reading strictly objective `M14` state.
    /// Passes the exact shared `static_system_prefix` + `tools` schema (with empty
    /// `visible_tool_mask`) so `PrefixStabilityGuard` stays at epoch 0 with zero drift.
    async fn invoke_stateless_synthesizer(
        &self,
        goal_prompt: &str,
        base_ctx: &ExecutionContext,
        trigger_reason: &str,
    ) -> Result<(TokenUsage, SynthesizerDirective)> {
        let summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        let existing_cells = FrontierMatrix::load_all(base_ctx.blackboard.as_ref()).await?;
        let invariants = load_protocol_invariants(base_ctx.blackboard.as_ref()).await?;
        let evidence = load_active_evidence(base_ctx.blackboard.as_ref()).await?;
        let synth_prompt = render_synthesizer_prompt(
            goal_prompt,
            trigger_reason,
            &summary,
            &existing_cells,
            &invariants,
            &evidence,
            SynthesizerPromptLimits {
                max_cells: self.config.synth_max_cells,
                max_evidence: self.config.synth_max_evidence,
                max_slices: self.config.max_slices_per_synthesis,
            },
        );

        let is_final = trigger_reason == "frontier_exhausted_final_synthesis";
        let tools = self
            .tool_registry
            .read()
            .map(|r| r.all_specs())
            .unwrap_or_default();
        let req = LlmRequest {
            model: self.config.synthesizer_model.clone(),
            static_system_prefix: self.config.static_system_prefix.clone(),
            messages: vec![ChatMessage::user(synth_prompt)],
            tools,
            visible_tool_mask: Some(BTreeSet::new()),
            reasoning_effort: Some(if is_final {
                ReasoningEffort::Medium
            } else {
                ReasoningEffort::Low
            }),
            cache_hint: Some(CacheHint {
                mode: CacheMode::Ephemeral,
                cache_key: None,
            }),
            temperature: Some(0.1),
            max_tokens: None,
            timeout_ms: Some(effective_synth_timeout_ms(if is_final {
                180_000
            } else {
                120_000
            })),
        };

        let resp = self.synthesizer_llm.complete(req).await?;
        let mut directive = parse_synthesizer_directive(&resp.content);
        let slice_cap = self.config.max_slices_per_synthesis.max(1);
        directive.new_slices.truncate(slice_cap);
        let synth_agent = AgentId::from_string("frontier-synthesizer");
        let synth_summary = directive.final_summary.clone().unwrap_or_else(|| resp.content.chars().take(220).collect());
        let synth_event_id = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                synth_agent.clone(),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "frontier_synthesizer".to_owned(),
                    passed: true,
                    summary: format!(
                        "trigger={trigger_reason} +{} slices +{} inv -{} retire_cells -{} retire_inv | {synth_summary}",
                        directive.new_slices.len(),
                        directive.new_invariants.len(),
                        directive.retire_cells.len(),
                        directive.retire_invariants.len()
                    ),
                    diagnostics: directive.new_slices.iter().take(4).map(|s| format!("slice: {} {:?}", s.uri, s.dims)).collect(),
                },
            ))
            .await?
            .to_string();

        for key in &directive.retire_invariants {
            if let Ok(true) = retire_protocol_invariant(base_ctx.blackboard.as_ref(), key, &synth_agent).await {
                emit_m14_ledger_log(base_ctx.session.as_ref(), &synth_agent, "m14_invariant", format!("-invariant [{key}] retired"), Vec::new()).await;
            }
        }
        for rc in &directive.retire_cells {
            if let Ok(cnt) = retire_frontier_cells(base_ctx.blackboard.as_ref(), &rc.surface, &synth_event_id, &synth_agent).await
                && cnt > 0
            {
                let note = rc.reason.as_deref().unwrap_or("synthesizer_retired");
                emit_m14_ledger_log(base_ctx.session.as_ref(), &synth_agent, "m14_cell", format!("retired {cnt} cells matching {} | {note}", rc.surface), Vec::new()).await;
            }
        }
        if !directive.new_slices.is_empty() {
            let dim_refs: Vec<&str> = self.config.default_sink_dimensions.iter().map(String::as_str).collect();
            let _ = ingest_frontier_records(base_ctx.blackboard.as_ref(), &directive.new_slices, &dim_refs, Some(synth_event_id.as_str()), &synth_agent).await;
        }
        for inv in &directive.new_invariants {
            if let Ok(saved) = register_protocol_invariant(base_ctx.blackboard.as_ref(), &inv.key, &inv.rule, Some(synth_event_id.as_str()), &synth_agent).await {
                emit_m14_ledger_log(base_ctx.session.as_ref(), &synth_agent, "m14_invariant", format!("+invariant [{}]: {}", saved.key, saved.rule), Vec::new()).await;
            }
        }
        Ok((resp.usage, directive))
    }

    async fn emit_wave_event(
        &self,
        base_ctx: &ExecutionContext,
        wave_idx: usize,
        wave: &FrontierWaveResult,
        annealing: bool,
    ) {
        let diag = json!({
            "wave": wave_idx, "phase": wave.phase.as_str(), "dispatched": wave.dispatched,
            "serialized_mutating": wave.serialized_mutating, "covered_delta": wave.covered_delta,
            "verified_facts_delta": wave.verified_facts_delta,
            "high_priority_remaining": wave.high_priority_remaining, "annealing": annealing,
        })
        .to_string();
        emit_m14_ledger_log(
            base_ctx.session.as_ref(),
            &base_ctx.agent_id,
            "frontier_driver_wave",
            wave.compact_summary.clone(),
            vec![diag],
        )
        .await;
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
