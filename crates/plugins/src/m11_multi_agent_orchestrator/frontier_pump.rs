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

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    BudgetLimits, CoreError, CoreResult, DefaultSessionState, EventLog, ExecutionContext,
    ExecutorKindTag, ExecutorRegistry, HarnessEngine, InMemoryEventLog, PluginManager,
    ReasoningEffort, SessionId, SessionState, TaskId, TokenUsage, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use qioqio_tools::SubagentStrategy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::m02_progressive_skills::PLUGIN_ID as M02_PLUGIN_ID;
use crate::m04_state_blackboard::{PLUGIN_ID as M04_PLUGIN_ID, StateBlackboardPlugin};
use crate::m14_frontier_ledger::governance::{
    AssetLeaseRecord, load_active_assets, load_prefix_damping_map,
};
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceWriteInput, ProtocolInvariant, ReopenScope, emit_m14_ledger_log,
    format_evidence_log_line, load_active_evidence, load_protocol_invariants, record_evidence,
    register_protocol_invariant,
};
use crate::m14_frontier_ledger::matrix::{
    DEFAULT_CIRCUIT_BREAKER_STRIKES, FrontierCell, FrontierCellState, FrontierCellUpdate,
    FrontierMatrix, FrontierUpdateKind,
};
use crate::m14_frontier_ledger::policy::{
    FrontierWavePhase, is_mutating_frontier_cell, normalize_surface_identity,
};
use crate::m14_frontier_ledger::sink::FRONTIER_SINK_ENV_VAR;
use crate::m14_frontier_ledger::{FrontierLedgerPlugin, PLUGIN_ID as M14_PLUGIN_ID};

use super::delegate::SubagentScopePlugin;
pub use super::frontier_pump_slice::{
    MAX_PROBE_SLICE_CHARS, ProbeExpectedJson, ProbeFactInput, ProbeInvariantInput,
    ProbeRuntimeGuardPlugin, ProbeVerdict, has_valid_json_object, has_valid_probe_verdict_json,
    parse_probe_verdict, render_probe_slice_prompt, render_probe_slice_prompt_for_phase,
    render_probe_slice_prompt_with_budget, render_probe_slice_prompt_with_facts,
    render_probe_slice_prompt_with_invariants, render_probe_slice_prompt_with_workdir,
};
use super::frontier_pump_slice::resolve_probe_evidence_id;
use super::types::{MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID};

pub const DEFAULT_FRONTIER_PUMP_CONCURRENCY: usize = 3;
pub const DEFAULT_FRONTIER_PROBE_MAX_STEPS: usize = 6;
pub const DEFAULT_FRONTIER_PROBE_TIMEOUT_SECS: u64 = 60;

fn default_max_probe_slice_chars() -> usize {
    MAX_PROBE_SLICE_CHARS
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
            max_probe_slice_chars: MAX_PROBE_SLICE_CHARS,
        }
    }
}

/// Runtime options passed by `FrontierDriver` per wave (supporting annealing & escalation).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrontierWaveOptions {
    pub concurrency: Option<usize>,
    pub max_steps_per_probe: Option<usize>,
    pub freeze_inferred: bool,
    pub reasoning_effort_override: Option<ReasoningEffort>,
    pub model_override: Option<String>,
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
        }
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
                freeze_inferred: false,
                reasoning_effort_override: None,
                model_override: None,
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

        // Enforce read-only concurrent K vs mutating serial K=1.
        let (_, preview_ranked) =
            FrontierMatrix::peek_ranked_queue_with_options(blackboard.as_ref(), wave_opts.freeze_inferred)
                .await?;
        let (effective_k, serialized_mutating) = if let Some((_, first)) = preview_ranked.first() {
            if is_mutating_frontier_cell(first) {
                (1usize, true)
            } else {
                let safe_prefix = preview_ranked
                    .iter()
                    .take(requested_k)
                    .take_while(|(_, c)| !is_mutating_frontier_cell(c))
                    .count()
                    .max(1);
                (safe_prefix, false)
            }
        } else {
            (0usize, false)
        };

        let (phase, cells) = if effective_k == 0 {
            (FrontierWavePhase::Exhausted, Vec::new())
        } else {
            FrontierMatrix::pop_top_k_with_options(
                blackboard.as_ref(),
                effective_k,
                &tool_ctx.agent_id,
                wave_opts.freeze_inferred,
            )
            .await?
        };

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

        let active_assets = load_active_assets(blackboard.as_ref()).await?;
        let invariants = load_protocol_invariants(blackboard.as_ref()).await?;
        let evidence_items = load_active_evidence(blackboard.as_ref()).await?;
        let mut core_facts: Vec<String> = evidence_items
            .iter()
            .rev()
            .take(6)
            .rev()
            .map(|e| {
                let raw = serde_json::to_string(&e.value).unwrap_or_else(|_| "null".to_owned());
                let clipped: String = raw.chars().take(160).collect();
                let target = e
                    .target_surface
                    .as_deref()
                    .map(|t| format!(" on {t}"))
                    .unwrap_or_default();
                let spill = e
                    .spill_path
                    .as_deref()
                    .map(|p| format!(" spill={p}"))
                    .unwrap_or_default();
                format!(
                    "[{}] {}{} (ev:{}{}): {}",
                    e.kind.as_str(),
                    e.key,
                    target,
                    e.evidence_event_id,
                    spill,
                    clipped
                )
            })
            .collect();
        if core_facts.is_empty() {
            core_facts = blackboard
                .list(qioqio_core::BlackboardQuery {
                    layer: Some(BlackboardLayer::Core),
                    kind: None,
                    prefix: None,
                    top_k: 12,
                })
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|e| {
                    !e.key.starts_with(crate::m14_frontier_ledger::ASSET_LEASE_KEY_PREFIX)
                        && !e.key.starts_with(crate::m14_frontier_ledger::INVARIANT_KEY_PREFIX)
                })
                .take(6)
                .map(|e| {
                    let raw = serde_json::to_string(&e.value).unwrap_or_else(|_| "null".to_owned());
                    let clipped: String = raw.chars().take(160).collect();
                    format!("{}: {}", e.key, clipped)
                })
                .collect();
        }

        let sem = Arc::new(Semaphore::new(effective_k.max(1)));
        let bb_plugin = self.options.blackboard_plugin.clone();
        let frontier_ledger = self.options.frontier_ledger.clone();
        let parent_sid = parent_session_id.clone();

        let mut join_set = JoinSet::new();
        for (idx, cell) in cells.into_iter().enumerate() {
            let pump = self.clone();
            let bb = Arc::clone(&blackboard);
            let assets = active_assets.clone();
            let invs = invariants.clone();
            let facts = core_facts.clone();
            let rules = iron_rules.to_vec();
            let tctx = tool_ctx.clone();
            let permit_sem = Arc::clone(&sem);
            let bb_plugin = bb_plugin.clone();
            let frontier_ledger = frontier_ledger.clone();
            let parent_sid = parent_sid.clone();
            let wopts = wave_opts.clone();
            join_set.spawn(async move {
                let _permit = permit_sem
                    .acquire_owned()
                    .await
                    .map_err(|_| CoreError::InvalidState("frontier pump semaphore closed".to_owned()))?;
                let report = pump
                    .execute_single_probe(
                        cell,
                        phase,
                        &invs,
                        &assets,
                        &facts,
                        &rules,
                        max_steps,
                        &wopts,
                        bb,
                        bb_plugin.as_deref(),
                        frontier_ledger.as_deref(),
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

    #[allow(clippy::too_many_arguments)]
    async fn execute_single_probe(
        &self,
        cell: FrontierCell,
        phase: FrontierWavePhase,
        invariants: &[ProtocolInvariant],
        active_assets: &[AssetLeaseRecord],
        core_facts: &[String],
        iron_rules: &[String],
        max_steps: usize,
        wave_opts: &FrontierWaveOptions,
        blackboard: Arc<dyn BlackboardStore>,
        bb_plugin: Option<&StateBlackboardPlugin>,
        frontier_ledger: Option<&FrontierLedgerPlugin>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
    ) -> CoreResult<ProbeSliceOutcome> {
        let prompt = render_probe_slice_prompt_with_workdir(
            &cell,
            phase,
            invariants,
            active_assets,
            core_facts,
            iron_rules,
            max_steps,
            self.pump_config.max_probe_slice_chars,
            Some(&tool_ctx.work_dir),
        );
        let probe_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let probe_sid = SessionId::new();
        let parent_reads =
            qioqio_tools::explicit_read_grants::list_session_read_grants(parent_session_id);
        let parent_writes =
            qioqio_tools::approved_write_scope::list_session_writable_roots(parent_session_id);
        if !parent_reads.is_empty() {
            qioqio_tools::explicit_read_grants::grant_session_read_paths(&probe_sid, parent_reads);
        }
        if !parent_writes.is_empty() {
            qioqio_tools::approved_write_scope::grant_session_writable_roots(
                &probe_sid,
                parent_writes,
            );
        }
        struct ProbeGrantCleanup(SessionId);
        impl Drop for ProbeGrantCleanup {
            fn drop(&mut self) {
                qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
                qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
            }
        }
        let _probe_grant_cleanup = ProbeGrantCleanup(probe_sid.clone());
        let probe_budget = BudgetLimits {
            // Reserve +2 steps strictly for forced structured-JSON wrap-up when a step cap is set;
            // `0` disables step cutoff (wall-clock soft wrap-up still guarantees clean JSON emit).
            max_steps: if max_steps == 0 {
                0
            } else {
                max_steps.saturating_add(2)
            },
            max_tokens: self.config.default_budget.max_tokens.clamp(4_000, 250_000),
            max_wall_secs: self.pump_config.probe_timeout_secs.max(5),
        };
        let probe_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            probe_sid.clone(),
            Arc::clone(&probe_log),
            probe_budget,
            iron_rules.to_vec(),
        ));
        let probe_agent = AgentId::from_string(format!("probe-{}", cell.cell_key));

        let effort = wave_opts
            .reasoning_effort_override
            .unwrap_or(self.pump_config.probe_reasoning_effort);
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

        let timeout = Duration::from_secs(probe_budget.max_wall_secs);
        let (final_output, used_steps, usage, head_event_str) =
            if let Some(rt) = &self.options.native_runtime {
                let pm = Arc::new(PluginManager::new(1));
                for base in &rt.base_plugins {
                    let pid = base.metadata().id.as_str();
                    // Stateless probe MUST NOT load global blackboard/ledger projections (M04/M14),
                    // recursive orchestrator (M11), or bulky parent playbook skills (M02).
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
                        "[FINAL WRAP-UP STEP] Tool step budget ({max_steps}) reached for ({}, {}). Do NOT call any more tools. Reserve kind=\"deliverable\" strictly for final mission objectives/flags (use \"verified_fact\" for recon/saved files). Output ONLY the required JSON object: {{\"outcome\":\"verified|hard_closed|scoped_tried|env_error\",\"scope\":\"<concrete_scope_key>\",\"differential_signal\":false,\"discovered_new_surfaces\":false,\"new_facts\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"value\":...,\"spill_path\":\"<optional>\"}}],\"new_invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"summary\":\"<concise>\"}}.",
                        cell.surface_key, cell.dimension
                    );
                    let wrap_headroom = (probe_budget.max_wall_secs / 4).clamp(45, 90);
                    let soft_wrap_secs = probe_budget.max_wall_secs.saturating_sub(wrap_headroom).max(30);
                    pm.mount(
                        Arc::new(
                            ProbeRuntimeGuardPlugin::new(
                                max_steps,
                                wrap_up,
                                self.options.parent_session.clone(),
                            )
                            .with_soft_wrap_after(Duration::from_secs(soft_wrap_secs))
                            .with_expected_json(ProbeExpectedJson::ProbeVerdict),
                        ),
                        &mut scope_reg,
                    )?;
                }

                let ephemeral_bb: Arc<dyn BlackboardStore> =
                    Arc::new(qioqio_core::InMemoryBlackboardStore::new());
                let exec_ctx = ExecutionContext {
                    session_id: probe_sid,
                    agent_id: probe_agent.clone(),
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: tool_ctx.work_dir.clone(),
                    session: probe_session,
                    event_log: Arc::clone(&probe_log),
                    blackboard: ephemeral_bb,
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    plugin_manager: Some(Arc::clone(&pm)),
                    tool_registry: Some(Arc::clone(&rt.tool_registry)),
                    blackboard_path: None,
                    env: tool_ctx.env.clone(),
                    cancel_rx: tool_ctx.cancel.clone(),
                };
                let probe_llm = rt.probe_llm.as_ref().unwrap_or(&rt.llm);
                let engine = HarnessEngine::with_default_dispatcher(
                    Arc::clone(probe_llm),
                    pm,
                    Arc::clone(&rt.tool_registry),
                )
                .with_config(rt.engine_config.clone());
                match tokio::time::timeout(timeout, engine.run(task, &exec_ctx)).await {
                    Ok(Ok(out)) => (
                        out.final_output,
                        out.steps,
                        out.usage,
                        out.head_event_id.map(|id| id.to_string()),
                    ),
                    Ok(Err(err)) => (format!("probe execution error: {err}"), 0, TokenUsage::default(), None),
                    Err(_) => (
                        format!("probe timed out after {}s", probe_budget.max_wall_secs),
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
                    work_dir: tool_ctx.work_dir.clone(),
                    session: probe_session,
                    event_log: Arc::clone(&probe_log),
                    blackboard: ephemeral_bb,
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    plugin_manager: None,
                    tool_registry: None,
                    blackboard_path: None,
                    env: tool_ctx.env.clone(),
                    cancel_rx: tool_ctx.cancel.clone(),
                };
                match tokio::time::timeout(timeout, exec.execute(task, &exec_ctx)).await {
                    Ok(Ok(out)) => (
                        out.final_output,
                        out.steps,
                        out.usage,
                        out.head_event_id.map(|id| id.to_string()),
                    ),
                    Ok(Err(err)) => (format!("probe executor error: {err}"), 0, TokenUsage::default(), None),
                    Err(_) => (
                        format!("probe timed out after {}s", probe_budget.max_wall_secs),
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

        // Ingest any $QIOQIO_FRONTIER_SINK lines emitted by this probe's subprocesses.
        let mut sink_discovered = false;
        if let Some(sink_path) = tool_ctx.env.get(FRONTIER_SINK_ENV_VAR)
            && let Some(m14) = frontier_ledger
            && let Ok(rep) = m14
                .ingest_sink_path(
                    blackboard.as_ref(),
                    Path::new(sink_path),
                    Some(evidence_event_id.as_str()),
                    &probe_agent,
                )
                .await
            && rep.cells_created > 0
        {
            sink_discovered = true;
        }

        // Register any newly discovered verified ProtocolInvariants.
        let mut invariants_added = 0usize;
        for inv in &verdict.new_invariants {
            if let Ok(saved) = register_protocol_invariant(
                blackboard.as_ref(),
                &inv.key,
                &inv.rule,
                Some(evidence_event_id.as_str()),
                &probe_agent,
            )
            .await
            {
                invariants_added += 1;
                if let Some(parent) = &self.options.parent_session {
                    emit_m14_ledger_log(
                        parent.as_ref(),
                        &probe_agent,
                        "m14_invariant",
                        format!("+invariant [{}]: {}", saved.key, saved.rule),
                        Vec::new(),
                    )
                    .await;
                }
            }
        }

        // Commit structured EvidenceRecords (and mirrored Core entries for backward compat).
        let mut verified_facts_added = 0usize;
        let mut reopened_cells = 0usize;
        let mut new_fact_keys = Vec::new();
        for fact in &verdict.new_facts {
            if fact.key.trim().is_empty() {
                continue;
            }
            let effective_kind = if fact.kind == EvidenceKind::Deliverable
                && verdict.outcome != FrontierUpdateKind::Verified
            {
                EvidenceKind::VerifiedFact
            } else {
                fact.kind
            };
            let reopen_scope = if fact.is_credential_or_pivot == Some(true) {
                ReopenScope::CrossSurface
            } else if fact.reopen_scope != ReopenScope::None {
                fact.reopen_scope
            } else if let Some(t) = fact.target.as_deref()
                && normalize_surface_identity(t) != normalize_surface_identity(&cell.surface_key)
            {
                ReopenScope::Target
            } else {
                ReopenScope::None
            };
            let outcome = record_evidence(
                blackboard.as_ref(),
                Some(probe_log.as_ref()),
                false,
                EvidenceWriteInput {
                    kind: effective_kind,
                    key: fact.key.clone(),
                    target_surface: fact.target.clone().or_else(|| Some(cell.surface_key.clone())),
                    value: fact.value.clone(),
                    evidence_event_id: evidence_event_id.clone(),
                    spill_path: fact.spill_path.clone(),
                    supersedes: Vec::new(),
                    reopen_scope,
                    author: probe_agent.clone(),
                },
            )
            .await?;
            if let Some(parent) = &self.options.parent_session {
                emit_m14_ledger_log(
                    parent.as_ref(),
                    &probe_agent,
                    "m14_evidence",
                    format_evidence_log_line(&outcome.record),
                    Vec::new(),
                )
                .await;
            }
            // Also keep the raw fact key readable for legacy callers/inspectors.
            let mirror = BlackboardEntry::new(
                fact.key.clone(),
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                fact.value.clone(),
                probe_agent.clone(),
            );
            blackboard.write(mirror).await?;
            verified_facts_added += 1;
            new_fact_keys.push(fact.key.clone());
            reopened_cells += outcome.reopened_cells.len();
        }
        if verified_facts_added > 0 {
            if let Some(m14) = frontier_ledger {
                m14.record_evidence_signal(parent_session_id, verified_facts_added);
            }
            if let Some(plugin) = bb_plugin {
                plugin.record_verified_fact_signal(parent_session_id, verified_facts_added);
            }
        }

        let effective_scope = match verdict.outcome {
            FrontierUpdateKind::ScopedTried => verdict
                .scope
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some(cell.dimension.clone())),
            _ => verdict.scope.filter(|s| !s.trim().is_empty()),
        };

        let update_res = FrontierMatrix::record_cell_result(
            blackboard.as_ref(),
            Some(probe_log.as_ref()),
            FrontierCellUpdate {
                surface_key: cell.surface_key.clone(),
                dimension: cell.dimension.clone(),
                outcome: verdict.outcome,
                scope: effective_scope,
                scope_descriptor: verdict.scope_descriptor,
                disposition: verdict.disposition,
                evidence_event_id: evidence_event_id.clone(),
                linked_new_facts: new_fact_keys,
                differential_signal: verdict.differential_signal,
                discovered_new_surfaces: verdict.discovered_new_surfaces || sink_discovered,
                expandable: verdict.expandable,
                author: probe_agent,
            },
            self.pump_config.circuit_breaker_strikes,
        )
        .await?;

        let prefix_map = load_prefix_damping_map(blackboard.as_ref())
            .await
            .unwrap_or_default();
        let effective_priority = update_res.cell.effective_priority(&prefix_map);
        let zero_gain_streak = update_res.cell.zero_gain_streak;
        let summary_text = if let Some(adv) = &update_res.duplicate_scope_advisory {
            adv.clone()
        } else {
            verdict.summary
        };
        if let Some(parent) = &self.options.parent_session {
            let st_name = match &update_res.cell.state {
                FrontierCellState::Uncovered => "uncovered",
                FrontierCellState::InProgress { .. } => "in_progress",
                FrontierCellState::ScopedTried { .. } => "scoped_tried",
                FrontierCellState::Verified { .. } => "verified",
                FrontierCellState::HardClosed { .. } => "hard_closed",
                FrontierCellState::ReopenCandidate { .. } => "reopen_candidate",
                FrontierCellState::EnvError { .. } => "env_error",
            };
            emit_m14_ledger_log(
                parent.as_ref(),
                &AgentId::from_string(update_res.cell.cell_key.clone()),
                "m14_cell",
                format!(
                    "({}, {}) -> {} prio={:.3} facts=+{} inv=+{} | {}",
                    cell.surface_key,
                    cell.dimension,
                    st_name,
                    effective_priority,
                    verified_facts_added,
                    invariants_added,
                    summary_text.chars().take(160).collect::<String>()
                ),
                Vec::new(),
            )
            .await;
        }

        // `probe_log` and `probe_session` are dropped immediately (stateless burn-after-write).
        Ok(ProbeSliceOutcome {
            surface_key: cell.surface_key,
            dimension: cell.dimension,
            new_state: update_res.cell.state,
            effective_priority,
            zero_gain_streak,
            evidence_event_id,
            verified_facts_added,
            invariants_added,
            reopened_cells,
            circuit_broken: update_res.cell.circuit_broken,
            rejected_duplicate_scope: update_res.rejected_duplicate_scope,
            rejected_shallow_hard_close: update_res.rejected_shallow_hard_close,
            duplicate_scope_advisory: update_res.duplicate_scope_advisory,
            downgraded_to_env_error: update_res.downgraded_to_env_error,
            used_steps,
            usage,
            summary: summary_text,
        })
    }
}

/// Tool `pump_frontier_wave(concurrency?, max_steps_per_probe?)` exposed by `M11`.
pub struct PumpFrontierWaveTool {
    pub(crate) pump: FrontierPump,
    pub(crate) fallback_blackboard: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for PumpFrontierWaveTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "concurrency": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 8,
                    "description": "Number of top-priority non-mutating frontier slices to pop and probe concurrently (default 3; mutating surfaces serialize automatically)."
                },
                "max_steps_per_probe": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 12,
                    "description": "Hard step ceiling per stateless local probe (default 6)."
                }
            }),
        );
        ToolSpec::new(
            "pump_frontier_wave",
            "Deterministically pops top-K cells from M14 FrontierMatrix, executes bounded stateless cold probes with shared KV-cache prefix, commits verified evidence/outcomes back to M14, and returns a compact wave delta.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["frontier".to_owned(), "multi_agent".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let concurrency = args
            .get("concurrency")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let max_steps = args
            .get("max_steps_per_probe")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let wave = self
            .pump
            .pump_wave(
                Arc::clone(&self.fallback_blackboard),
                &ctx.session_id,
                ctx,
                concurrency,
                max_steps,
                &[],
            )
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&wave)?))
    }
}
