//! Isolated cold-context exploration sub-campaign (`FrontierSweep`).
//!
//! Enables `minimal` interactive hot-switches and `infinity` top-level `M04` sessions to run
//! a full pure-IoC [`FrontierDriver`] sweep backed by an isolated `M14` ledger WITHOUT mutating
//! the parent session's top-level `ToolRegistry` or `static_system_prefix` (`PrefixStabilityGuard`
//! stays at epoch 0 with zero KV-cache drift).
//!
//! Live wave progress events are forwarded into the parent `SessionState` for real-time `ui_core`
//! rendering; on convergence, ONLY verified [`EvidenceRecord`] items and objective coverage counts
//! are returned to the parent session (zero raw probe transcripts or unverified subjective notes).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreError, CoreResult, EventEnvelope, EventPayload, ExecutionContext,
    ExecutorKind, ExecutorRegistry, InMemoryBlackboardStore, LlmProvider, SessionState, Tool,
    ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions,
};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceRecord, FRONTIER_SINK_ENV_VAR, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierSummary, ingest_frontier_records,
    load_active_evidence,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig, FrontierDriverTelemetry};

/// Input parameters for a cold [`FrontierSweepRunner`] campaign.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierSweepRequest {
    pub goal: String,
    #[serde(default = "default_sweep_scenario")]
    pub scenario: String,
    #[serde(default)]
    pub initial_surfaces: Vec<FrontierSinkRecord>,
    #[serde(default)]
    pub concurrency: Option<usize>,
    #[serde(default)]
    pub max_waves: Option<usize>,
    #[serde(default)]
    pub max_steps_per_probe: Option<usize>,
}

fn default_sweep_scenario() -> String {
    "cyber".to_owned()
}

/// Verified-only result returned to the parent `SessionDriver` / `M04` session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierSweepResult {
    pub scenario: String,
    pub verified: bool,
    pub frontier_summary: FrontierSummary,
    pub verified_evidence: Vec<EvidenceRecord>,
    pub telemetry: FrontierDriverTelemetry,
    pub summary: String,
}

/// Executes isolated cold `FrontierDriver` sub-campaigns on behalf of a parent session.
#[derive(Clone)]
pub struct FrontierSweepRunner {
    static_system_prefix: String,
    worker_llm: Arc<dyn LlmProvider>,
    synthesizer_llm: Arc<dyn LlmProvider>,
    worker_model: String,
    synthesizer_model: String,
    parent_session: Arc<dyn SessionState>,
    parent_tool_registry: Arc<RwLock<ToolRegistry>>,
    executor_registry: Arc<ExecutorRegistry>,
}

impl FrontierSweepRunner {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        static_system_prefix: String,
        worker_llm: Arc<dyn LlmProvider>,
        synthesizer_llm: Arc<dyn LlmProvider>,
        worker_model: String,
        synthesizer_model: String,
        parent_session: Arc<dyn SessionState>,
        parent_tool_registry: Arc<RwLock<ToolRegistry>>,
        executor_registry: Arc<ExecutorRegistry>,
    ) -> Self {
        Self {
            static_system_prefix,
            worker_llm,
            synthesizer_llm,
            worker_model,
            synthesizer_model,
            parent_session,
            parent_tool_registry,
            executor_registry,
        }
    }

    /// Runs an isolated child `M14` + `FrontierDriver` campaign without touching the parent's
    /// `ToolRegistry` or `static_system_prefix`, streaming progress events into `parent_session`.
    pub async fn run_sweep(
        &self,
        req: FrontierSweepRequest,
        tool_ctx: &ToolContext,
    ) -> CoreResult<FrontierSweepResult> {
        let child_store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let m14 = Arc::new(FrontierLedgerPlugin::new(
            FrontierLedgerConfig::default(),
            Arc::clone(&child_store),
        ));

        if !req.initial_surfaces.is_empty() {
            ingest_frontier_records(
                child_store.as_ref(),
                &req.initial_surfaces,
                &["access", "input"],
                Some("sweep-init"),
                &tool_ctx.agent_id,
            )
            .await?;
        }

        let concurrency = req.concurrency.unwrap_or(2).clamp(1, 6);
        let max_steps_per_probe = req.max_steps_per_probe.unwrap_or(6).clamp(1, 12);
        let max_waves = req.max_waves.unwrap_or(6).clamp(1, 24);

        let child_cfg = FrontierDriverConfig {
            scenario_id: req.scenario.clone(),
            static_system_prefix: self.static_system_prefix.clone(),
            worker_model: self.worker_model.clone(),
            synthesizer_model: self.synthesizer_model.clone(),
            concurrency,
            max_steps_per_probe,
            max_waves,
            target_flags: 0,
            allow_unverified_deliverable_early_exit: true,
            anneal_budget_remaining_pct: 20,
            synthesizer_plateau_waves: 3,
            synthesizer_primitive_threshold: 2,
            max_slices_per_synthesis: 6,
            synth_max_cells: 60,
            synth_max_evidence: 36,
            default_sink_dimensions: vec!["access".to_owned(), "input".to_owned()],
            budget: qioqio_core::BudgetLimits {
                max_steps: max_waves.saturating_mul(max_steps_per_probe).max(8),
                max_tokens: 500_000,
                max_wall_secs: 300,
            },
            auto_seed_code_surfaces: req.scenario == "code-audit",
        };

        let orch_cfg = MultiAgentOrchestratorConfig {
            default_model: self.worker_model.clone(),
            default_static_prefix: self.static_system_prefix.clone(),
            default_budget: child_cfg.budget,
            ..MultiAgentOrchestratorConfig::default()
        };
        let pump_cfg = FrontierPumpConfig {
            default_concurrency: concurrency,
            default_max_steps_per_probe: max_steps_per_probe,
            probe_model: Some(self.worker_model.clone()),
            ..FrontierPumpConfig::default()
        };
        let rt_opts = OrchestratorRuntimeOptions::default()
            .with_max_concurrent_workers(concurrency)
            .with_frontier_pump_config(pump_cfg.clone())
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&self.worker_llm),
                Arc::clone(&self.parent_tool_registry),
            ));
        let pump = FrontierPump::new(
            orch_cfg,
            pump_cfg,
            Arc::clone(&self.executor_registry),
            rt_opts,
        );

        let mut child_env = tool_ctx.env.clone();
        let sink_path = tool_ctx
            .work_dir
            .join(".qioqio")
            .join(format!("frontier_sweep_{}.jsonl", qioqio_core::SessionId::new().as_str()));
        if let Some(parent) = sink_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        child_env.insert(
            FRONTIER_SINK_ENV_VAR.to_owned(),
            sink_path.display().to_string(),
        );

        let child_ctx = ExecutionContext {
            session_id: tool_ctx.session_id.clone(),
            agent_id: AgentId::from_string(format!("frontier-sweep-{}", req.scenario)),
            workspace_root: tool_ctx.workspace_root.clone(),
            work_dir: tool_ctx.work_dir.clone(),
            // Forward live progress events directly into parent SessionState for ui_core rendering!
            session: Arc::clone(&self.parent_session),
            event_log: self.parent_session.event_log(),
            blackboard: Arc::clone(&child_store),
            sandbox: tool_ctx.sandbox.clone(),
            sandbox_handle: tool_ctx.sandbox_handle.clone(),
            plugin_manager: None,
            tool_registry: Some(Arc::clone(&self.parent_tool_registry)),
            blackboard_path: None,
            env: child_env,
            cancel_rx: tool_ctx.cancel.clone(),
        };

        let _ = self
            .parent_session
            .append_event(EventEnvelope::new(
                None,
                tool_ctx.agent_id.clone(),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "frontier_sweep_start".to_owned(),
                    passed: true,
                    summary: format!("Starting isolated FrontierSweep ({})", req.scenario),
                    diagnostics: vec![req.goal.chars().take(180).collect()],
                },
            ))
            .await;

        let driver = FrontierDriver::new(
            child_cfg,
            pump,
            Arc::clone(&self.synthesizer_llm),
            Arc::clone(&self.parent_tool_registry),
            Some(m14),
        );
        let (outcome, telemetry) = driver
            .run_with_telemetry(&req.goal, &child_ctx)
            .await
            .map_err(|e| CoreError::tool("frontier_sweep", e.to_string()))?;

        let verified_evidence = load_active_evidence(child_store.as_ref()).await?;
        let frontier_summary = FrontierMatrix::summary(child_store.as_ref()).await?;
        let _ = std::fs::remove_file(&sink_path);
        let _ = self
            .parent_session
            .append_event(EventEnvelope::new(
                None,
                tool_ctx.agent_id.clone(),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "frontier_sweep_complete".to_owned(),
                    passed: outcome.verified,
                    summary: format!(
                        "Completed FrontierSweep ({}): covered={}/{}, verified_evidence={}",
                        req.scenario,
                        frontier_summary.covered,
                        frontier_summary.total,
                        verified_evidence.len()
                    ),
                    diagnostics: Vec::new(),
                },
            ))
            .await;

        Ok(FrontierSweepResult {
            scenario: req.scenario,
            verified: outcome.verified,
            frontier_summary,
            verified_evidence,
            telemetry,
            summary: outcome.final_output,
        })
    }
}

/// Built-in delegation tool allowing parent sessions (`minimal` / `infinity`) to run an isolated
/// cold `FrontierDriver` sub-campaign without mutating top-level `ToolRegistry` or static prefix.
pub struct FrontierSweepTool {
    runner: FrontierSweepRunner,
}

impl FrontierSweepTool {
    pub fn new(runner: FrontierSweepRunner) -> Self {
        Self { runner }
    }
}

#[async_trait]
impl Tool for FrontierSweepTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "goal": {
                    "type": "string",
                    "description": "Exploration or security audit objective for the isolated cold FrontierDriver sweep."
                },
                "scenario": {
                    "type": "string",
                    "enum": ["cyber", "code-audit"],
                    "description": "Exploration profile for the isolated child M14 sweep (default: 'cyber')."
                },
                "initial_surfaces": {
                    "type": "array",
                    "items": { "type": "object" },
                    "description": "Optional initial {uri, dims?, trust?} surfaces to seed into child M14."
                },
                "concurrency": { "type": "integer", "minimum": 1, "maximum": 6 },
                "max_waves": { "type": "integer", "minimum": 1, "maximum": 24 },
                "max_steps_per_probe": { "type": "integer", "minimum": 1, "maximum": 12 }
            }),
        );
        schema.insert("required".to_owned(), json!(["goal"]));
        ToolSpec::new(
            "frontier_sweep",
            "Delegate a deep exploration or security audit sub-campaign to an isolated cold-context M14 FrontierDriver without mutating parent tools or breaking KV-cache prefix stability. Returns only verified EvidenceRecords.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["frontier".to_owned(), "sweep".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req: FrontierSweepRequest = serde_json::from_value(args).map_err(|e| {
            CoreError::tool("frontier_sweep", format!("invalid FrontierSweepRequest: {e}"))
        })?;
        if req.goal.trim().is_empty() {
            return Err(CoreError::tool("frontier_sweep", "'goal' must not be empty"));
        }
        let result = self.runner.run_sweep(req, ctx).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&result)?))
    }
}
