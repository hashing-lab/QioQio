//! End-to-end resilience tests for `FrontierDriver` Synthesizer JSON-repair retry,
//! `PrefixStabilityGuard` zero-drift preservation, and scoped `(surface, dimension)` retirement.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, EventLog,
    EventPayload, ExecutionContext, ExecutorRegistry, FinishReason, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, PluginManager, ReasoningEffort,
    SessionId, SessionState, TokenUsage, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions,
};
use qioqio_plugins::m14_frontier_ledger::{
    FrontierCellState, FrontierLedgerConfig, FrontierLedgerPlugin, FrontierMatrix, FrontierTrust,
};

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};
use super::driver_frontier_helpers::{
    DEFAULT_SYNTH_FINAL_TIMEOUT_SECS, DEFAULT_SYNTH_TIMEOUT_SECS,
};

static RESIL_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct ResilienceTempDir(PathBuf);

impl ResilienceTempDir {
    fn new(tag: &str) -> Self {
        let seq = RESIL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio-frontier-resil-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ResilienceTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct QueueLlm {
    replies: Mutex<VecDeque<String>>,
}

impl QueueLlm {
    fn new(replies: Vec<&str>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(ToOwned::to_owned).collect()),
        }
    }
}

#[async_trait]
impl LlmProvider for QueueLlm {
    fn provider_id(&self) -> &str {
        "queue-mock"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        let content = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "{}".to_owned());
        Ok(LlmResponse {
            content,
            reasoning_content: None,
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: TokenUsage {
                input_tokens: 120,
                output_tokens: 40,
                cached_tokens: 80,
                ..TokenUsage::default()
            },
            model: req.model,
            opaque_state: None,
        })
    }
}

#[tokio::test]
async fn synthesizer_malformed_json_triggers_single_repair_retry_with_zero_prefix_drift() {
    let ws = ResilienceTempDir::new("synth-repair");
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits {
            max_steps: 64,
            max_tokens: 500_000,
            max_wall_secs: 120,
        },
        Vec::new(),
    ));
    let author = AgentId::from_string("seed");

    // Seed two dimensions on the same surface to verify single-dimension retirement.
    FrontierMatrix::upsert_cell_with_trust(
        bb.as_ref(),
        "GET /svc?q",
        "dim_a",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-seed"),
        None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_cell_with_trust(
        bb.as_ref(),
        "GET /svc?q",
        "dim_b",
        0.5,
        FrontierTrust::Confirmed,
        Some("ev-seed"),
        None,
        &author,
    )
    .await
    .unwrap();

    // 1. Wave 1 worker on (GET /svc?q, dim_a) returns verified + 1 fact -> triggers Synthesizer.
    // 2. Synthesizer initial reply is truncated JSON -> triggers 1x JSON-repair retry.
    // 3. Synthesizer repair reply retires (GET /svc?q, dim_b) and completes cleanly.
    let raw_llm: Arc<dyn LlmProvider> = Arc::new(QueueLlm::new(vec![
        r#"{"outcome":"verified","scope":"baseline","differential_signal":true,"discovered_new_surfaces":false,"new_facts":[{"key":"lead_1","kind":"interesting_primitive","value":"obs"}],"new_invariants":[],"summary":"verified dim_a"}"#,
        "```json\n{\"new_slices\": [{\"uri\": \"GET /broken\"",
        r#"{"new_slices":[],"new_invariants":[{"key":"proto_x","rule":"header X-Mode required"}],"retire_cells":[{"surface":"(GET /svc?q, dim_b)","reason":"superseded"}],"retire_invariants":[],"goal_complete":true,"final_summary":"repaired cleanly"}"#,
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(raw_llm));
    let guarded_llm: Arc<dyn LlmProvider> = guard.clone();

    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
    ));
    let prefix = "FROZEN_RESILIENCE_PREFIX";
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: 1,
        default_max_steps_per_probe: 4,
        probe_model: Some("worker".to_owned()),
        probe_reasoning_effort: ReasoningEffort::Low,
        probe_timeout_secs: 15,
        circuit_breaker_strikes: 3,
        ..FrontierPumpConfig::default()
    };
    let opts = OrchestratorRuntimeOptions::default()
        .with_max_concurrent_workers(1)
        .with_frontier_pump_config(pump_cfg.clone())
        .with_native_runtime(NativeSubagentRuntime::new(
            Arc::clone(&guarded_llm),
            Arc::clone(&tool_reg),
        ))
        .with_frontier_ledger(Arc::clone(&m14));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "worker".to_owned(),
            default_static_prefix: prefix.to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg,
        Arc::new(ExecutorRegistry::new()),
        opts,
    );
    let driver = FrontierDriver::new(
        FrontierDriverConfig {
            scenario_id: "cyber".to_owned(),
            static_system_prefix: prefix.to_owned(),
            worker_model: "worker".to_owned(),
            synthesizer_model: "synth".to_owned(),
            concurrency: 1,
            max_steps_per_probe: 4,
            max_waves: 4,
            synthesizer_timeout_secs: DEFAULT_SYNTH_TIMEOUT_SECS,
            synthesizer_final_timeout_secs: DEFAULT_SYNTH_FINAL_TIMEOUT_SECS,
            default_sink_dimensions: vec!["access".to_owned()],
            budget: BudgetLimits {
                max_steps: 32,
                max_tokens: 500_000,
                max_wall_secs: 120,
            },
            ..FrontierDriverConfig::default()
        },
        pump,
        guarded_llm,
        tool_reg,
        Some(m14),
    );

    let exec_ctx = ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("main"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log) as Arc<dyn EventLog>,
        blackboard: Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: Some(Arc::new(PluginManager::new(1))),
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let (outcome, tel) = driver
        .run_with_telemetry("Investigate 198.51.100.10:2222", &exec_ctx)
        .await
        .unwrap();
    assert!(
        outcome.verified,
        "repaired synthesizer directive should complete cleanly"
    );
    assert_eq!(tel.synthesizer_invocations, 1);
    assert_eq!(
        guard.epoch(),
        0,
        "repair retry must reuse frozen static_system_prefix + tools with zero KV-cache drift"
    );

    // Verify (GET /svc?q, dim_b) was retired via tuple selector in repaired directive.
    let dim_b = FrontierMatrix::get_cell(bb.as_ref(), "GET /svc?q", "dim_b")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(dim_b.state, FrontierCellState::HardClosed { .. }));

    // Verify diagnostic WARN log was recorded for the initial parse failure.
    let events = log.all_events().await.unwrap();
    let saw_warn = events.iter().any(|ev| match &ev.payload {
        EventPayload::VerificationResult {
            verifier, summary, ..
        } => verifier == "frontier_synthesizer" && summary.contains("WARN parse failed"),
        _ => false,
    });
    assert!(
        saw_warn,
        "expected WARN parse diagnostic before repair retry"
    );
}
