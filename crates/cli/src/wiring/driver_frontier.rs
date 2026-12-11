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
    FrontierPump, FrontierWaveOptions, FrontierWaveResult, ProbeFactInput, ProbeInvariantInput,
};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceRecord, EvidenceWriteInput, FRONTIER_SINK_ENV_VAR, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierSummary, FrontierWavePhase, M14FrontierSinkHandle,
    count_interesting_primitives, count_verified_deliverables, ingest_frontier_records,
    load_active_evidence, load_protocol_invariants, record_evidence, register_protocol_invariant,
};
use qioqio_profiles::ProfileConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::progress::ProgressReporter;

use super::DEFAULT_STATIC_PREFIX;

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
    pub anneal_budget_remaining_pct: u8,
    pub synthesizer_plateau_waves: u32,
    pub synthesizer_primitive_threshold: usize,
    pub default_sink_dimensions: Vec<String>,
    pub budget: BudgetLimits,
    pub auto_seed_code_surfaces: bool,
}

impl FrontierDriverConfig {
    pub fn from_profile(profile: &ProfileConfig) -> Self {
        let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
        let m14 = &profile.plugins.config.m14_frontier_ledger;
        let m07 = &profile.plugins.config.m07_deterministic_verifier;
        let budget = profile.safety.budget.to_budget_limits();
        let max_steps_per_probe = m11.frontier_pump_max_steps.clamp(6, 12);
        let max_waves = (budget.max_steps / max_steps_per_probe.max(1)).clamp(4, 64);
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
            anneal_budget_remaining_pct: m14.anneal_budget_remaining_pct.clamp(1, 50),
            synthesizer_plateau_waves: m14.synthesizer_plateau_waves.max(1),
            synthesizer_primitive_threshold: m14.synthesizer_primitive_threshold.max(1),
            default_sink_dimensions: m14.default_sink_dimensions.clone(),
            budget,
            auto_seed_code_surfaces: profile.scenario.id == "code-audit",
        }
    }
}

/// Structured output expected from the 0-history cold Seed Probe.
#[derive(Clone, Debug, Default, Deserialize)]
struct SeedProbePayload {
    #[serde(default)]
    surfaces: Vec<FrontierSinkRecord>,
    #[serde(default)]
    invariants: Vec<ProbeInvariantInput>,
    #[serde(default)]
    evidence: Vec<ProbeFactInput>,
    #[serde(default)]
    goal_complete: bool,
    #[serde(default)]
    summary: String,
}

/// Structured output expected from the 0-history stateless `Synthesizer`.
#[derive(Clone, Debug, Default, Deserialize)]
struct SynthesizerDirective {
    #[serde(default)]
    new_slices: Vec<FrontierSinkRecord>,
    #[serde(default)]
    new_invariants: Vec<ProbeInvariantInput>,
    #[serde(default)]
    goal_complete: bool,
    #[serde(default)]
    final_summary: Option<String>,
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
                if seed_complete {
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
            }
        }

        let mut zero_gain_waves: u32 = 0;
        let mut last_synthesized_primitives: usize = 0;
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
                // Frontier exhausted: run one final synthesis check if evidence exists and not yet synthesized.
                let ev_count = load_active_evidence(base_ctx.blackboard.as_ref())
                    .await
                    .map(|v| v.len())
                    .unwrap_or(0);
                if ev_count > 0 && telemetry.synthesizer_invocations == 0 {
                    let (synth_usage, directive) = self
                        .invoke_stateless_synthesizer(
                            goal_prompt,
                            base_ctx,
                            "frontier_exhausted_final_synthesis",
                        )
                        .await?;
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
                    let post_synth = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                    if post_synth.high_priority_remaining > 0 || post_synth.uncovered > 0 {
                        continue;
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
            let new_evidence_trigger = wave.verified_facts_delta > 0;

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
                let (synth_usage, directive) = self
                    .invoke_stateless_synthesizer(goal_prompt, base_ctx, trigger_reason)
                    .await?;
                telemetry.synthesizer_invocations += 1;
                total_steps = total_steps.saturating_add(1);
                total_usage.accumulate(&synth_usage);
                if let Some(s) = directive.final_summary {
                    last_synth_summary = Some(s);
                }
                if directive.goal_complete {
                    let post_s = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                    if post_s.high_priority_remaining == 0 || self.is_target_goal_satisfied(base_ctx).await? {
                        goal_reached = true;
                        break;
                    }
                }
            }
        }

        let final_summary_post = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        let verified = goal_reached
            || (matches!(termination, RunTermination::Completed)
                && final_summary_post.high_priority_remaining == 0);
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
        let m14_delivs = count_verified_deliverables(base_ctx.blackboard.as_ref()).await?;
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
        let seed_budget = BudgetLimits {
            max_steps: self.config.max_steps_per_probe.min(6),
            max_tokens: self.config.budget.max_tokens.clamp(4_000, 200_000),
            max_wall_secs: 60,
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
            if pid != "m04_state_blackboard"
                && pid != "m11_multi_agent_orchestrator"
                && pid != "m14_frontier_ledger"
            {
                let mut tmp = ToolRegistry::new();
                let _ = pm.mount(Arc::clone(base), &mut tmp);
            }
        }

        let prompt = format!(
            "<frontier_seed_probe>\ngoal: {goal_prompt}\nmax_steps: {}\ninstructions: Perform fast initial reconnaissance to enumerate concrete surfaces and target protocol invariants. Append discovered surfaces to $QIOQIO_FRONTIER_SINK as JSONL or return ONLY JSON: {{\"surfaces\":[{{\"uri\":\"...\",\"dims\":[\"access\",\"input\"],\"trust\":\"confirmed\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"evidence\":[],\"goal_complete\":false,\"summary\":\"<concise>\"}}.\n</frontier_seed_probe>",
            seed_budget.max_steps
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
            let dim_refs: Vec<&str> = self
                .config
                .default_sink_dimensions
                .iter()
                .map(String::as_str)
                .collect();
            let _ = ingest_frontier_records(
                base_ctx.blackboard.as_ref(),
                &payload.surfaces,
                &dim_refs,
                Some(ev_id.as_str()),
                &seed_agent,
            )
            .await;
        }
        for inv in &payload.invariants {
            let _ = register_protocol_invariant(
                base_ctx.blackboard.as_ref(),
                &inv.key,
                &inv.rule,
                Some(ev_id.as_str()),
                &seed_agent,
            )
            .await;
        }
        for fact in &payload.evidence {
            let _ = record_evidence(
                base_ctx.blackboard.as_ref(),
                Some(seed_log.as_ref()),
                false,
                EvidenceWriteInput {
                    kind: fact.kind,
                    key: fact.key.clone(),
                    target_surface: fact.target.clone(),
                    value: fact.value.clone(),
                    evidence_event_id: ev_id.clone(),
                    spill_path: fact.spill_path.clone(),
                    supersedes: Vec::new(),
                    author: seed_agent.clone(),
                },
            )
            .await;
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
        let invariants = load_protocol_invariants(base_ctx.blackboard.as_ref()).await?;
        let evidence = load_active_evidence(base_ctx.blackboard.as_ref()).await?;

        let mut lines = vec![
            "<frontier_synthesizer_slice>".to_owned(),
            format!("trigger: {trigger_reason}"),
            format!("goal: {goal_prompt}"),
            format!(
                "frontier_summary: covered={}/{} confirmed_uncovered={} reopen={} scoped_tried={} verified={} hard_closed={}",
                summary.covered,
                summary.total,
                summary.confirmed_uncovered,
                summary.reopen_candidates,
                summary.scoped_tried,
                summary.verified,
                summary.hard_closed
            ),
        ];
        if !invariants.is_empty() {
            lines.push("protocol_invariants:".to_owned());
            for inv in &invariants {
                lines.push(format!("  - {}: {}", inv.key, inv.rule));
            }
        }
        if !evidence.is_empty() {
            lines.push("verified_evidence:".to_owned());
            for rec in &evidence {
                let spill = rec
                    .spill_path
                    .as_deref()
                    .map(|p| format!(" spill={p}"))
                    .unwrap_or_default();
                let val_s = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
                lines.push(format!(
                    "  - [{}] {} (ev:{}{}): {}",
                    rec.kind.as_str(),
                    rec.key,
                    rec.evidence_event_id,
                    spill,
                    val_s.chars().take(240).collect::<String>()
                ));
            }
        }
        lines.push(
            "instructions: Synthesize multi-hop relationships strictly from verified_evidence and spill pointers above. Return ONLY JSON: {\"new_slices\":[{\"uri\":\"...\",\"dims\":[\"...\"],\"trust\":\"confirmed\"}],\"new_invariants\":[{\"key\":\"...\",\"rule\":\"<=120 chars\"}],\"goal_complete\":false,\"final_summary\":\"<concise objective synthesis>\"}."
                .to_owned(),
        );
        lines.push("</frontier_synthesizer_slice>".to_owned());

        let tools = self
            .tool_registry
            .read()
            .map(|r| r.all_specs())
            .unwrap_or_default();
        let req = LlmRequest {
            model: self.config.synthesizer_model.clone(),
            static_system_prefix: self.config.static_system_prefix.clone(),
            messages: vec![ChatMessage::user(lines.join("\n"))],
            tools,
            visible_tool_mask: Some(BTreeSet::new()),
            reasoning_effort: Some(ReasoningEffort::High),
            cache_hint: Some(CacheHint {
                mode: CacheMode::Ephemeral,
                cache_key: None,
            }),
            temperature: Some(0.1),
            max_tokens: None,
            timeout_ms: Some(90_000),
        };

        let resp = self.synthesizer_llm.complete(req).await?;
        let synth_event_id = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("frontier-synthesizer"),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "frontier_synthesizer".to_owned(),
                    passed: true,
                    summary: format!("trigger={trigger_reason}"),
                    diagnostics: vec![resp.content.chars().take(280).collect()],
                },
            ))
            .await?
            .to_string();

        let directive = parse_synthesizer_directive(&resp.content);
        let synth_agent = AgentId::from_string("frontier-synthesizer");
        if !directive.new_slices.is_empty() {
            let dim_refs: Vec<&str> = self
                .config
                .default_sink_dimensions
                .iter()
                .map(String::as_str)
                .collect();
            let _ = ingest_frontier_records(
                base_ctx.blackboard.as_ref(),
                &directive.new_slices,
                &dim_refs,
                Some(synth_event_id.as_str()),
                &synth_agent,
            )
            .await;
        }
        for inv in &directive.new_invariants {
            let _ = register_protocol_invariant(
                base_ctx.blackboard.as_ref(),
                &inv.key,
                &inv.rule,
                Some(synth_event_id.as_str()),
                &synth_agent,
            )
            .await;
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
            "wave": wave_idx,
            "phase": wave.phase.as_str(),
            "dispatched": wave.dispatched,
            "serialized_mutating": wave.serialized_mutating,
            "covered_delta": wave.covered_delta,
            "verified_facts_delta": wave.verified_facts_delta,
            "high_priority_remaining": wave.high_priority_remaining,
            "annealing": annealing,
        })
        .to_string();
        let _ = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                base_ctx.agent_id.clone(),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "frontier_driver_wave".to_owned(),
                    passed: true,
                    summary: wave.compact_summary.clone(),
                    diagnostics: vec![diag],
                },
            ))
            .await;
    }

    async fn render_final_summary(
        &self,
        base_ctx: &ExecutionContext,
        telemetry: &FrontierDriverTelemetry,
        synth_summary: Option<&str>,
    ) -> Result<String> {
        let summary: FrontierSummary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
        let evidence: Vec<EvidenceRecord> =
            load_active_evidence(base_ctx.blackboard.as_ref()).await?;
        let mut out = vec![format!(
            "[FrontierDriver Summary | scenario={} | waves={} | synth_calls={} | covered={}/{} | verified={} | high_priority_remaining={}]",
            self.config.scenario_id,
            telemetry.waves_executed,
            telemetry.synthesizer_invocations,
            summary.covered,
            summary.total,
            summary.verified,
            summary.high_priority_remaining
        )];
        if let Some(s) = synth_summary.filter(|s| !s.trim().is_empty()) {
            out.push(format!("Synthesis: {}", s.trim()));
        }
        if !evidence.is_empty() {
            out.push("Verified Evidence:".to_owned());
            for rec in &evidence {
                let val_s = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
                out.push(format!(
                    "- [{}] {} (ev:{}): {}",
                    rec.kind.as_str(),
                    rec.key,
                    rec.evidence_event_id,
                    val_s.chars().take(200).collect::<String>()
                ));
            }
        }
        Ok(out.join("\n"))
    }
}

fn extract_json_slice(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end).then_some(&trimmed[start..=end])
}

fn parse_seed_payload(raw: &str) -> SeedProbePayload {
    extract_json_slice(raw)
        .and_then(|s| serde_json::from_str::<SeedProbePayload>(s).ok())
        .unwrap_or_else(|| SeedProbePayload {
            summary: raw.trim().chars().take(240).collect(),
            ..SeedProbePayload::default()
        })
}

fn parse_synthesizer_directive(raw: &str) -> SynthesizerDirective {
    extract_json_slice(raw)
        .and_then(|s| serde_json::from_str::<SynthesizerDirective>(s).ok())
        .unwrap_or_else(|| SynthesizerDirective {
            final_summary: (!raw.trim().is_empty()).then(|| raw.trim().chars().take(360).collect()),
            ..SynthesizerDirective::default()
        })
}
