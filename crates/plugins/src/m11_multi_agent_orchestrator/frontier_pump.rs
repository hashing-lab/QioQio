//! Decentralized Rust Frontier Slice Pump (`FrontierPump`) for `M11`.
//!
//! Replaces a centralized LLM planner with deterministic Rust scheduling:
//! 1. Pops Top-K eligible (`Uncovered` / `ReopenCandidate` / `EnvError`, non-circuit-broken)
//!    cells from `M04::FrontierMatrix` ordered by damped priority.
//! 2. Spawns concurrent stateless probes that share the exact `static_system_prefix`
//!    (100% KV-cache reuse), receive ONLY a compact ~1k-token `<frontier_probe_slice>`
//!    dynamic prompt (zero global blackboard graph, zero parent chat history), and are
//!    hard-capped at `max_steps_per_probe` (default 6).
//! 3. Validates `evidence_event_id`, writes structured verdicts & new verified facts back
//!    to `M04`, destroys each probe's ephemeral context, and returns only a concise wave
//!    delta summary to the main reasoning session.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    BudgetLimits, CoreError, CoreResult, DefaultSessionState, EventLog, EventPayload,
    ExecutionContext, ExecutorKindTag, ExecutorRegistry, HarnessEngine, InMemoryEventLog,
    PluginManager, ReasoningEffort, SessionId, SessionState, TaskId, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use qioqio_tools::SubagentStrategy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::m02_progressive_skills::PLUGIN_ID as M02_PLUGIN_ID;
use crate::m04_state_blackboard::frontier::{
    DEFAULT_CIRCUIT_BREAKER_STRIKES, FrontierCell, FrontierCellState, FrontierCellUpdate,
    FrontierMatrix, FrontierUpdateKind, is_credential_or_pivot_fact,
};
use crate::m04_state_blackboard::governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, load_active_assets,
};
use crate::m04_state_blackboard::{PLUGIN_ID as M04_PLUGIN_ID, StateBlackboardPlugin};

use super::delegate::SubagentScopePlugin;
use super::types::{MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID};

pub const DEFAULT_FRONTIER_PUMP_CONCURRENCY: usize = 3;
pub const DEFAULT_FRONTIER_PROBE_MAX_STEPS: usize = 6;
pub const DEFAULT_FRONTIER_PROBE_TIMEOUT_SECS: u64 = 60;
pub const MAX_PROBE_SLICE_CHARS: usize = 3_600;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFactInput {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub value: Value,
    #[serde(default)]
    pub is_credential_or_pivot: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeVerdict {
    pub outcome: FrontierUpdateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub new_facts: Vec<ProbeFactInput>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeSliceOutcome {
    pub surface_key: String,
    pub dimension: String,
    pub new_state: FrontierCellState,
    pub evidence_event_id: String,
    pub verified_facts_added: usize,
    pub reopened_cells: usize,
    pub circuit_broken: bool,
    pub downgraded_to_env_error: bool,
    pub used_steps: usize,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierWaveResult {
    pub dispatched: usize,
    pub covered_delta: usize,
    pub verified_facts_delta: usize,
    pub reopened_delta: usize,
    pub circuit_broken_delta: usize,
    pub uncovered_remaining: usize,
    pub high_priority_remaining: usize,
    pub probe_reports: Vec<ProbeSliceOutcome>,
    pub compact_summary: String,
}

/// Renders the stateless ~1k-token `<frontier_probe_slice>` dynamic work order for a single
/// `(surface_key, dimension)` probe without leaking global blackboard history or parent turns.
pub fn render_probe_slice_prompt(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_facts(cell, active_assets, &[], iron_rules, max_steps)
}

/// Same as [`render_probe_slice_prompt`], additionally injecting compact verified `Core` facts
/// (e.g. discovered credentials, auth cookies, or target notes) so stateless probes can compose
/// with previously verified breakthroughs without receiving full parent chat history.
pub fn render_probe_slice_prompt_with_facts(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_budget(
        cell,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        MAX_PROBE_SLICE_CHARS,
    )
}

pub fn render_probe_slice_prompt_with_budget(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    let mut lines = Vec::new();
    lines.push("<frontier_probe_slice>".to_owned());
    lines.push(format!("surface_key: {}", cell.surface_key));
    lines.push(format!("dimension: {}", cell.dimension));
    lines.push(format!("max_steps: {max_steps}"));
    if let FrontierCellState::ReopenCandidate {
        reason,
        prior_scopes,
    } = &cell.state
    {
        lines.push(format!("reopen_reason: {reason}"));
        if !prior_scopes.is_empty() {
            let scopes: Vec<&str> = prior_scopes.iter().map(String::as_str).collect();
            lines.push(format!("prior_scopes_tested: {}", scopes.join(", ")));
        }
    }
    if !active_assets.is_empty() {
        lines.push("active_assets:".to_owned());
        for asset in active_assets.iter().take(8) {
            lines.push(format!(
                "  - [{}] {} ({})",
                asset.kind, asset.id, asset.handle
            ));
        }
    } else {
        lines.push("active_assets: none".to_owned());
    }
    if !core_facts.is_empty() {
        lines.push("verified_facts:".to_owned());
        for fact in core_facts.iter().take(6) {
            lines.push(format!("  - {fact}"));
        }
    }
    if !iron_rules.is_empty() {
        lines.push("iron_rules:".to_owned());
        for rule in iron_rules.iter().take(6) {
            lines.push(format!("  - {rule}"));
        }
    }
    lines.push(
        "instructions: Combine any relative surface_key with the target_origin in active_assets. Test ONLY this single (surface_key, dimension) hypothesis within max_steps. Return ONLY a JSON object: {\"outcome\":\"verified|hard_closed|scoped_tried|env_error\",\"scope\":\"<optional>\",\"evidence_event_id\":\"<optional>\",\"new_facts\":[{\"key\":\"...\",\"value\":...}],\"summary\":\"<concise>\"}."
            .to_owned(),
    );
    lines.push("</frontier_probe_slice>".to_owned());

    let joined = lines.join("\n");
    let slice_cap = max_slice_chars.max(256);
    if joined.len() <= slice_cap {
        joined
    } else {
        let mut end = slice_cap;
        while end > 0 && !joined.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n</frontier_probe_slice>", &joined[..end])
    }
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let after = &trimmed[start + 7..];
        if let Some(end) = after.find("```") {
            let inner = after[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end).then_some(&trimmed[start..=end])
}

/// Parses a structured `ProbeVerdict` from a stateless probe's final text output.
pub fn parse_probe_verdict(raw: &str) -> ProbeVerdict {
    if let Some(slice) = extract_json_object(raw)
        && let Ok(parsed) = serde_json::from_str::<ProbeVerdict>(slice)
    {
        return parsed;
    }
    let lower = raw.to_ascii_lowercase();
    let outcome = if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnrefused")
        || lower.contains("connection reset")
    {
        FrontierUpdateKind::EnvError
    } else if lower.contains("verified") || lower.contains("vulnerable") || lower.contains("flag{") {
        FrontierUpdateKind::Verified
    } else if lower.contains("hard_closed") || lower.contains("mathematically ruled out") {
        FrontierUpdateKind::HardClosed
    } else {
        FrontierUpdateKind::ScopedTried
    };
    ProbeVerdict {
        outcome,
        scope: None,
        evidence_event_id: None,
        new_facts: Vec::new(),
        summary: raw.trim().chars().take(240).collect(),
    }
}

async fn resolve_probe_evidence_id(
    probe_log: &Arc<dyn EventLog>,
    preferred: Option<&str>,
    head_fallback: Option<&str>,
) -> String {
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && probe_log
            .get(&qioqio_core::EventId::from_string(id))
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return id.to_owned();
    }
    if let Ok(events) = probe_log.all_events().await {
        for ev in events.iter().rev() {
            if matches!(
                ev.payload,
                EventPayload::ToolResult { .. } | EventPayload::VerificationResult { .. }
            ) {
                return ev.id.to_string();
            }
        }
    }
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return id.to_owned();
    }
    head_fallback.unwrap_or("probe-no-event").to_owned()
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

    /// Pops Top-`K` cells from `M04::FrontierMatrix`, runs concurrent stateless probes,
    /// commits structured verdicts and newly discovered facts back to `M04`, destroys
    /// probe state, and returns a compact delta summary.
    pub async fn pump_wave(
        &self,
        blackboard: Arc<dyn BlackboardStore>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
        concurrency: Option<usize>,
        max_steps_per_probe: Option<usize>,
        iron_rules: &[String],
    ) -> CoreResult<FrontierWaveResult> {
        let k = concurrency
            .unwrap_or(self.pump_config.default_concurrency)
            .clamp(1, self.options.max_concurrent_workers.max(1));
        let max_steps = max_steps_per_probe
            .unwrap_or(self.pump_config.default_max_steps_per_probe)
            .clamp(1, 12);

        let cells = FrontierMatrix::pop_top_k(blackboard.as_ref(), k, &tool_ctx.agent_id).await?;
        if cells.is_empty() {
            let summary = FrontierMatrix::summary(blackboard.as_ref()).await?;
            return Ok(FrontierWaveResult {
                dispatched: 0,
                covered_delta: 0,
                verified_facts_delta: 0,
                reopened_delta: 0,
                circuit_broken_delta: 0,
                uncovered_remaining: summary.uncovered + summary.reopen_candidates,
                high_priority_remaining: summary.high_priority_remaining,
                probe_reports: Vec::new(),
                compact_summary: format!(
                    "Wave complete: +0 covered, +0 Verified Facts, {} uncovered remaining",
                    summary.uncovered + summary.reopen_candidates
                ),
            });
        }

        let active_assets = load_active_assets(blackboard.as_ref()).await?;
        let core_facts: Vec<String> = blackboard
            .list(qioqio_core::BlackboardQuery {
                layer: Some(BlackboardLayer::Core),
                kind: None,
                prefix: None,
                top_k: 12,
            })
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.key.starts_with(ASSET_LEASE_KEY_PREFIX))
            .take(6)
            .map(|e| {
                let raw = serde_json::to_string(&e.value).unwrap_or_else(|_| "null".to_owned());
                let clipped: String = raw.chars().take(160).collect();
                format!("{}: {}", e.key, clipped)
            })
            .collect();
        let sem = Arc::new(Semaphore::new(k));
        let bb_plugin = self.options.blackboard_plugin.clone();
        let parent_sid = parent_session_id.clone();

        let mut join_set = JoinSet::new();
        for (idx, cell) in cells.into_iter().enumerate() {
            let pump = self.clone();
            let bb = Arc::clone(&blackboard);
            let assets = active_assets.clone();
            let facts = core_facts.clone();
            let rules = iron_rules.to_vec();
            let tctx = tool_ctx.clone();
            let permit_sem = Arc::clone(&sem);
            let bb_plugin = bb_plugin.clone();
            let parent_sid = parent_sid.clone();
            join_set.spawn(async move {
                let _permit = permit_sem
                    .acquire_owned()
                    .await
                    .map_err(|_| CoreError::InvalidState("frontier pump semaphore closed".to_owned()))?;
                let report = pump
                    .execute_single_probe(
                        cell,
                        &assets,
                        &facts,
                        &rules,
                        max_steps,
                        bb,
                        bb_plugin.as_deref(),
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
        let mut reopened_delta = 0usize;
        let mut circuit_broken_delta = 0usize;

        for (_, report) in indexed_reports {
            if report.new_state.is_covered() {
                covered_delta += 1;
            }
            verified_facts_delta += report.verified_facts_added;
            reopened_delta += report.reopened_cells;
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
        let compact_summary = format!(
            "Wave complete: +{covered_delta} covered, +{verified_facts_delta} {fact_lbl}, {remaining} uncovered remaining"
        );

        Ok(FrontierWaveResult {
            dispatched: probe_reports.len(),
            covered_delta,
            verified_facts_delta,
            reopened_delta,
            circuit_broken_delta,
            uncovered_remaining: remaining,
            high_priority_remaining: post.high_priority_remaining,
            probe_reports,
            compact_summary,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_single_probe(
        &self,
        cell: FrontierCell,
        active_assets: &[AssetLeaseRecord],
        core_facts: &[String],
        iron_rules: &[String],
        max_steps: usize,
        blackboard: Arc<dyn BlackboardStore>,
        bb_plugin: Option<&StateBlackboardPlugin>,
        parent_session_id: &SessionId,
        tool_ctx: &ToolContext,
    ) -> CoreResult<ProbeSliceOutcome> {
        let prompt =
            render_probe_slice_prompt_with_budget(
                &cell,
                active_assets,
                core_facts,
                iron_rules,
                max_steps,
                self.pump_config.max_probe_slice_chars,
            );
        let probe_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let probe_sid = SessionId::new();
        // Inherit parent session's configured read & writable roots (e.g. /tmp, /opt) and clean up on drop.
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
            max_steps,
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

        let mut task_meta = BTreeMap::new();
        task_meta.insert("stage".to_owned(), json!("execute"));
        task_meta.insert("tier".to_owned(), json!("fast"));
        task_meta.insert("frontier_surface".to_owned(), json!(cell.surface_key));
        task_meta.insert("frontier_dimension".to_owned(), json!(cell.dimension));

        let model = self
            .pump_config
            .probe_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| self.config.default_model.clone());

        let task = AgentTask {
            task_id: TaskId::new(),
            prompt,
            role: "frontier_probe".to_owned(),
            // 100% shared static system prefix for KV-cache reuse across all probes!
            static_system_prefix: self.config.default_static_prefix.clone(),
            model,
            budget: probe_budget,
            metadata: task_meta,
        };

        let timeout = Duration::from_secs(probe_budget.max_wall_secs);
        let (final_output, used_steps, head_event_str) =
            if let Some(rt) = &self.options.native_runtime {
                let pm = Arc::new(PluginManager::new(1));
                for base in &rt.base_plugins {
                    let pid = base.metadata().id.as_str();
                    // Stateless probe MUST NOT load full global blackboard projection (M04),
                    // recursive orchestrator (M11), or bulky parent playbook skills (M02).
                    if pid != PLUGIN_ID && pid != M04_PLUGIN_ID && pid != M02_PLUGIN_ID {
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
                }

                // Isolated ephemeral blackboard inside probe context so probe never sees global graph.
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
                let engine = HarnessEngine::with_default_dispatcher(
                    Arc::clone(&rt.llm),
                    pm,
                    Arc::clone(&rt.tool_registry),
                )
                .with_config(rt.engine_config.clone());
                match tokio::time::timeout(timeout, engine.run(task, &exec_ctx)).await {
                    Ok(Ok(out)) => (
                        out.final_output,
                        out.steps,
                        out.head_event_id.map(|id| id.to_string()),
                    ),
                    Ok(Err(err)) => (format!("probe execution error: {err}"), 0, None),
                    Err(_) => (
                        format!("probe timed out after {}s", probe_budget.max_wall_secs),
                        0,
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
                        out.head_event_id.map(|id| id.to_string()),
                    ),
                    Ok(Err(err)) => (format!("probe executor error: {err}"), 0, None),
                    Err(_) => (
                        format!("probe timed out after {}s", probe_budget.max_wall_secs),
                        0,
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

        // Write any new verified facts discovered by the probe back to the real M04 blackboard.
        let mut verified_facts_added = 0usize;
        let mut reopened_cells = 0usize;
        let mut new_fact_keys = Vec::new();
        for fact in &verdict.new_facts {
            if fact.key.trim().is_empty() {
                continue;
            }
            let entry = BlackboardEntry::new(
                fact.key.clone(),
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                fact.value.clone(),
                probe_agent.clone(),
            );
            blackboard.write(entry).await?;
            verified_facts_added += 1;
            new_fact_keys.push(fact.key.clone());

            let cred_or_pivot = fact
                .is_credential_or_pivot
                .unwrap_or_else(|| is_credential_or_pivot_fact(&fact.key, &fact.value));
            let reopened = FrontierMatrix::reopen_on_verified_fact(
                blackboard.as_ref(),
                &fact.key,
                fact.target.as_deref().or(Some(&cell.surface_key)),
                cred_or_pivot,
                &probe_agent,
            )
            .await?;
            reopened_cells += reopened.len();
        }
        if verified_facts_added > 0
            && let Some(plugin) = bb_plugin
        {
            plugin.record_verified_fact_signal(parent_session_id, verified_facts_added);
        }

        // Commit structured verdict back to M04::FrontierMatrix (enforcing 3-strike & EnvError).
        let update_res = FrontierMatrix::record_cell_result(
            blackboard.as_ref(),
            Some(probe_log.as_ref()),
            FrontierCellUpdate {
                surface_key: cell.surface_key.clone(),
                dimension: cell.dimension.clone(),
                outcome: verdict.outcome,
                scope: verdict.scope.or_else(|| Some(cell.dimension.clone())),
                evidence_event_id: evidence_event_id.clone(),
                linked_new_facts: new_fact_keys,
                notes: (!verdict.summary.is_empty()).then_some(verdict.summary.clone()),
                author: probe_agent,
            },
            self.pump_config.circuit_breaker_strikes,
        )
        .await?;

        // `probe_log` and `probe_session` are dropped here immediately (stateless burn-after-write).
        Ok(ProbeSliceOutcome {
            surface_key: cell.surface_key,
            dimension: cell.dimension,
            new_state: update_res.cell.state,
            evidence_event_id,
            verified_facts_added,
            reopened_cells,
            circuit_broken: update_res.cell.circuit_broken,
            downgraded_to_env_error: update_res.downgraded_to_env_error,
            used_steps,
            summary: verdict.summary,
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
                    "description": "Number of top-priority frontier slices to pop and probe concurrently (default 3)."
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
            "Deterministically pops top-K uncovered/reopenable cells from M04 FrontierMatrix, executes bounded stateless probes with shared KV-cache prefix, commits verified outcomes back to M04, and returns a compact wave delta summary.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec![
            "frontier".to_owned(),
            "multi_agent".to_owned(),
            "cyber".to_owned(),
        ])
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
