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
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardStore,
    CoreError, CoreResult, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind,
    ExecutorRegistry, InMemoryBlackboardStore, LlmProvider, SessionState, Tool, ToolContext,
    ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_plugins::m08_clean_critic::RESEARCH_META_KEY;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig,
    NativeSubagentRuntime, OrchestratorRuntimeOptions,
};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceRecord, FRONTIER_SINK_ENV_VAR, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierSummary, SurfaceCanonicalizationMode,
    evidence_storage_key, ingest_frontier_records, load_active_evidence,
    set_surface_canonicalization_mode,
};
use qioqio_profiles::FinalSynthesisMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig, FrontierDriverTelemetry};

const RESEARCH_FRONTIER_SUMMARY_KEY: &str = "research/frontier_summary";

/// Input parameters for a cold [`FrontierSweepRunner`] campaign.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub max_wall_secs: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research_dir: Option<String>,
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
    parent_blackboard: Option<Arc<dyn BlackboardStore>>,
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
            parent_blackboard: None,
            parent_tool_registry,
            executor_registry,
        }
    }

    /// Attaches the parent session's `BlackboardStore` so `deep-research` sweeps can hydrate
    /// prior verified ledger evidence and mirror verified `EvidenceRecord`s, `FrontierSummary`,
    /// and `research/meta` back to the parent session (and Desktop live stream).
    pub fn with_parent_blackboard(mut self, blackboard: Arc<dyn BlackboardStore>) -> Self {
        self.parent_blackboard = Some(blackboard);
        self
    }

    /// Runs an isolated child `M14` + `FrontierDriver` campaign without touching the parent's
    /// `ToolRegistry` or `static_system_prefix`, streaming progress events into `parent_session`.
    pub async fn run_sweep(
        &self,
        req: FrontierSweepRequest,
        tool_ctx: &ToolContext,
    ) -> CoreResult<FrontierSweepResult> {
        let is_deep_research = req.scenario == "deep-research";
        let child_store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let ledger_cfg = if is_deep_research {
            FrontierLedgerConfig {
                surface_canonicalization: SurfaceCanonicalizationMode::ExactDocumentUri,
                enable_provenance_schema: true,
                default_sink_dimensions: vec![
                    "primary_evidence".to_owned(),
                    "counter_evidence".to_owned(),
                ],
                ..FrontierLedgerConfig::default()
            }
        } else {
            FrontierLedgerConfig::default()
        };
        if ledger_cfg.surface_canonicalization != SurfaceCanonicalizationMode::EndpointStructural {
            set_surface_canonicalization_mode(
                child_store.as_ref(),
                ledger_cfg.surface_canonicalization,
                &tool_ctx.agent_id,
            )
            .await?;
        }
        let m14 = Arc::new(FrontierLedgerPlugin::new(
            ledger_cfg.clone(),
            Arc::clone(&child_store),
        ));

        // Hydrate any pre-existing verified EvidenceRecords from parent BlackboardStore into
        // child_store for `deep-research` so prior compacted turns' ledger records feed into the
        // final DeliverableReport without loss.
        if is_deep_research && let Some(parent_bb) = &self.parent_blackboard {
            let prior_evidence = load_active_evidence(parent_bb.as_ref())
                .await
                .unwrap_or_default();
            for rec in prior_evidence {
                let storage_key = evidence_storage_key(&rec.key);
                let entry = BlackboardEntry::new(
                    storage_key,
                    BlackboardLayer::Core,
                    BlackboardEntryKind::Fact,
                    serde_json::to_value(&rec)?,
                    rec.author.clone(),
                );
                child_store.write(entry).await?;
            }
        }

        if !req.initial_surfaces.is_empty() {
            let init_dims: Vec<&str> = if is_deep_research {
                vec!["primary_evidence", "counter_evidence"]
            } else {
                vec!["access", "input"]
            };
            ingest_frontier_records(
                child_store.as_ref(),
                &req.initial_surfaces,
                &init_dims,
                Some("sweep-init"),
                &tool_ctx.agent_id,
            )
            .await?;
        }

        let default_conc = if is_deep_research { 3 } else { 2 };
        let default_waves = if is_deep_research { 12 } else { 6 };
        let default_steps = if is_deep_research { 12 } else { 6 };
        let concurrency = req.concurrency.unwrap_or(default_conc).clamp(1, 6);
        let max_steps_per_probe = req.max_steps_per_probe.unwrap_or(default_steps).clamp(1, 12);
        let max_waves = req.max_waves.unwrap_or(default_waves).clamp(1, 24);
        let max_wall_secs = req
            .max_wall_secs
            .unwrap_or(if is_deep_research { 1200 } else { 300 })
            .max(30);
        let max_tokens = req
            .max_tokens
            .unwrap_or(if is_deep_research { 3_000_000 } else { 500_000 })
            .max(10_000);

        let child_cfg = FrontierDriverConfig {
            scenario_id: req.scenario.clone(),
            static_system_prefix: self.static_system_prefix.clone(),
            worker_model: self.worker_model.clone(),
            synthesizer_model: self.synthesizer_model.clone(),
            concurrency,
            max_steps_per_probe,
            max_waves,
            budget: qioqio_core::BudgetLimits {
                max_steps: max_waves.saturating_mul(max_steps_per_probe).max(8),
                max_tokens,
                max_wall_secs,
            },
            default_sink_dimensions: ledger_cfg.default_sink_dimensions.clone(),
            auto_seed_code_surfaces: req.scenario == "code-audit",
            single_carrier_auto_focus: !is_deep_research,
            final_synthesis_mode: if is_deep_research {
                FinalSynthesisMode::DeliverableReport
            } else {
                FinalSynthesisMode::DiagnosticSummary
            },
            deliverable_report_path: None,
            ..FrontierDriverConfig::default()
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
            focus_escalation: FocusEscalationConfig {
                single_carrier_auto_focus: !is_deep_research,
                ..FocusEscalationConfig::default()
            },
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
        let research_meta_entry = child_store.read(RESEARCH_META_KEY).await.ok().flatten();
        let report_path = research_meta_entry
            .as_ref()
            .and_then(|e| e.value.get("report_path").and_then(Value::as_str))
            .map(str::to_owned);
        let research_dir = research_meta_entry
            .as_ref()
            .and_then(|e| e.value.get("research_dir").and_then(Value::as_str))
            .map(str::to_owned);

        // Mirror verified EvidenceRecords, FrontierSummary counts, and `research/meta` into the
        // parent BlackboardStore and emit `BlackboardMutation` events so Desktop live streams
        // progress, sources, and report path automatically.
        if let Some(parent_bb) = &self.parent_blackboard {
            for rec in &verified_evidence {
                let key = evidence_storage_key(&rec.key);
                let entry = BlackboardEntry::new(
                    key.clone(),
                    BlackboardLayer::Core,
                    BlackboardEntryKind::Fact,
                    serde_json::to_value(rec)?,
                    rec.author.clone(),
                );
                parent_bb.write(entry).await?;
                let _ = self
                    .parent_session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::BlackboardMutation {
                            op: BlackboardOp::Write,
                            key,
                            layer: BlackboardLayer::Core,
                            author: tool_ctx.agent_id.clone(),
                        },
                    ))
                    .await;
            }
            parent_bb
                .write(BlackboardEntry::new(
                    RESEARCH_FRONTIER_SUMMARY_KEY,
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Fact,
                    serde_json::to_value(&frontier_summary)?,
                    tool_ctx.agent_id.clone(),
                ))
                .await?;
            let _ = self
                .parent_session
                .append_event(EventEnvelope::new(
                    None,
                    tool_ctx.agent_id.clone(),
                    ExecutorKind::Native,
                    EventPayload::BlackboardMutation {
                        op: BlackboardOp::Write,
                        key: RESEARCH_FRONTIER_SUMMARY_KEY.to_owned(),
                        layer: BlackboardLayer::Working,
                        author: tool_ctx.agent_id.clone(),
                    },
                ))
                .await;
            if let Some(meta_entry) = research_meta_entry {
                parent_bb
                    .write(BlackboardEntry::new(
                        RESEARCH_META_KEY,
                        BlackboardLayer::Core,
                        BlackboardEntryKind::Fact,
                        meta_entry.value,
                        tool_ctx.agent_id.clone(),
                    ))
                    .await?;
                let _ = self
                    .parent_session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::BlackboardMutation {
                            op: BlackboardOp::Write,
                            key: RESEARCH_META_KEY.to_owned(),
                            layer: BlackboardLayer::Core,
                            author: tool_ctx.agent_id.clone(),
                        },
                    ))
                    .await;
            }
        }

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
            report_path,
            research_dir,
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
                    "enum": ["cyber", "code-audit", "deep-research"],
                    "description": "Exploration profile for the isolated child M14 sweep (default: 'cyber')."
                },
                "initial_surfaces": {
                    "type": "array",
                    "items": { "type": "object" },
                    "description": "Optional initial {uri, dims?, trust?} surfaces to seed into child M14."
                },
                "concurrency": { "type": "integer", "minimum": 1, "maximum": 6 },
                "max_waves": { "type": "integer", "minimum": 1, "maximum": 24 },
                "max_steps_per_probe": { "type": "integer", "minimum": 1, "maximum": 12 },
                "max_wall_secs": { "type": "integer", "minimum": 30 },
                "max_tokens": { "type": "integer", "minimum": 10000 }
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
