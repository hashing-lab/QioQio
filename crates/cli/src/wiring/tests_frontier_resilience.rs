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

#[tokio::test]
async fn static_skill_baking_injects_worker_prefix_isolates_synthesizer_and_enforces_forbid_cmd() {
    use qioqio_core::{ExecutorKind, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput};
    use qioqio_plugins::m02_progressive_skills::{M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin};
    use qioqio_plugins::m14_frontier_ledger::EvidenceRecord;
    use qioqio_plugins::m11_multi_agent_orchestrator::{
        SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
    };

    struct CapturingLlm {
        replies: Mutex<VecDeque<String>>,
        prefixes: Mutex<Vec<String>>,
    }
    impl CapturingLlm {
        fn new(replies: Vec<&str>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().map(ToOwned::to_owned).collect()),
                prefixes: Mutex::new(Vec::new()),
            }
        }
        fn seen_prefixes(&self) -> Vec<String> {
            self.prefixes.lock().unwrap().clone()
        }
    }
    #[async_trait]
    impl LlmProvider for CapturingLlm {
        fn provider_id(&self) -> &str {
            "capturing-mock"
        }
        async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
            self.prefixes.lock().unwrap().push(req.static_system_prefix);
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
                    input_tokens: 100,
                    output_tokens: 30,
                    cached_tokens: 60,
                    ..TokenUsage::default()
                },
                model: req.model,
                opaque_state: None,
            })
        }
    }

    let ws = ResilienceTempDir::new("static-skill-bake");
    let repo_skills = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    assert!(repo_skills.join("cyber/SKILL.md").is_file());

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![repo_skills.clone()],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["cyber".to_owned(), "cyber-container".to_owned()]),
    );
    m02.set_builtin_skill_roots(vec![repo_skills]);

    let base_prefix = "BASE_PLANNING_PREFIX";
    let (worker_prefix, iron_rules, cmd_guard) =
        super::plugin_configs::bake_frontier_static_skills(base_prefix, Some(&m02), ws.path());
    assert!(worker_prefix.contains("<forced_skill name=\"cyber\""));
    assert!(worker_prefix.contains("<forced_skill name=\"cyber-container\""));
    assert!(worker_prefix.contains("Delta-only"));
    assert!(!iron_rules.is_empty());
    let cmd_guard = cmd_guard.expect("forbid_cmd_regex contracts must build static command guard");

    // Verify StaticSkillCommandGuardPlugin blocks forbidden one-shot shell commands in cold workers
    // while allowing persistent mux_session usage.
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        iron_rules.clone(),
    ));
    let pctx = qioqio_core::PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("probe"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log) as Arc<dyn EventLog>,
        blackboard: Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(sid.clone(), AgentId::from_string("probe"), ws.path().to_path_buf());
    let blocked = cmd_guard
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-gdb"),
                "bash_pty",
                serde_json::json!({ "command": "gdb ./target_bin" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("should not run")) })),
        )
        .await
        .unwrap();
    assert!(blocked.is_error && blocked.content.contains("forbid_cmd_regex"));

    let allowed_mux = cmd_guard
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-mux"),
                "mux_session",
                serde_json::json!({ "action": "new_session", "command": "nc -lvnp 9001" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("mux ok")) })),
        )
        .await
        .unwrap();
    assert!(!allowed_mux.is_error);

    // Run FrontierDriver with dedicated worker_guard (baked skill prefix) and synth_guard (clean planning prefix).
    let author = AgentId::from_string("seed");
    FrontierMatrix::upsert_cell_with_trust(
        bb.as_ref(),
        "GET http://198.51.100.10/item",
        "input_execution",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-seed"),
        None,
        &author,
    )
    .await
    .unwrap();

    let worker_raw = Arc::new(CapturingLlm::new(vec![
        r#"{"outcome":"verified","scope":"baseline","differential_signal":true,"discovered_new_surfaces":false,"new_facts":[{"key":"lead_x","kind":"interesting_primitive","value":"obs"}],"new_invariants":[],"summary":"ok"}"#,
    ]));
    let synth_raw = Arc::new(CapturingLlm::new(vec![
        r#"{"new_slices":[],"new_invariants":[],"retire_cells":[],"retire_invariants":[],"goal_complete":true,"final_summary":"done"}"#,
    ]));
    let worker_guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&worker_raw) as Arc<dyn LlmProvider>));
    let synth_guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&synth_raw) as Arc<dyn LlmProvider>));

    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
    ));
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: 1,
        default_max_steps_per_probe: 4,
        probe_model: Some("worker".to_owned()),
        probe_reasoning_effort: ReasoningEffort::Low,
        probe_timeout_secs: 15,
        ..FrontierPumpConfig::default()
    };
    let opts = OrchestratorRuntimeOptions::default()
        .with_max_concurrent_workers(1)
        .with_frontier_pump_config(pump_cfg.clone())
        .with_native_runtime(
            NativeSubagentRuntime::new(
                Arc::clone(&worker_guard) as Arc<dyn LlmProvider>,
                Arc::clone(&tool_reg),
            )
            .with_probe_llm(Arc::clone(&worker_guard) as Arc<dyn LlmProvider>)
            .with_base_plugins(vec![cmd_guard]),
        )
        .with_frontier_ledger(Arc::clone(&m14));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "worker".to_owned(),
            default_static_prefix: worker_prefix.clone(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg,
        Arc::new(ExecutorRegistry::new()),
        opts,
    );
    let driver = FrontierDriver::new(
        FrontierDriverConfig {
            scenario_id: "cyber".to_owned(),
            static_system_prefix: worker_prefix.clone(),
            synthesizer_system_prefix: Some(base_prefix.to_owned()),
            worker_model: "worker".to_owned(),
            synthesizer_model: "synth".to_owned(),
            concurrency: 1,
            max_steps_per_probe: 4,
            max_waves: 3,
            async_synthesizer: false,
            ..FrontierDriverConfig::default()
        },
        pump,
        Arc::clone(&synth_guard) as Arc<dyn LlmProvider>,
        tool_reg,
        Some(m14),
    );
    let exec_ctx = ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("main"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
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

    let (outcome, _) = driver.run_with_telemetry("Inspect 198.51.100.10:80", &exec_ctx).await.unwrap();
    assert!(outcome.verified);
    assert_eq!(worker_guard.epoch(), 0);
    assert_eq!(synth_guard.epoch(), 0);
    assert!(
        worker_raw.seen_prefixes().iter().all(|p| p.contains("<forced_skill name=\"cyber\"")),
        "cold workers must receive baked force_enable skill prefix"
    );
    assert!(
        synth_raw.seen_prefixes().iter().all(|p| p == base_prefix && !p.contains("<forced_skill")),
        "Synthesizer must keep clean planning-only prefix without bash skill bodies"
    );

    // Verify slice footer retains the nuanced boundary + typed reporting contract under tight budget.
    let cell = FrontierMatrix::get_cell(bb.as_ref(), "GET http://198.51.100.10/item", "input_execution")
        .await
        .unwrap()
        .unwrap();
    let filler_evidence: Vec<EvidenceRecord> = Vec::new();
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: qioqio_plugins::m14_frontier_ledger::FrontierWavePhase::BreadthFirst,
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        evidence: &filler_evidence,
        fallback_core_facts: &[],
        iron_rules: &iron_rules,
        max_steps: 12,
        work_dir: Some(ws.path()),
        artifacts_dir: None,
        config: SliceProjectionConfig::default(),
    });
    assert!(rendered.contains("NEVER cross into parallel independent services/hosts"));
    assert!(rendered.contains("trust=\"inferred\""));
    assert!(rendered.contains("live transient session state"));
    assert!(rendered.ends_with("</frontier_probe_slice>"));
}

#[tokio::test]
async fn cross_surface_reopen_never_mass_reopens_unrelated_hosts_or_unscoped_cells() {
    use qioqio_plugins::m14_frontier_ledger::{
        EvidenceKind, EvidenceWriteInput, FrontierCellUpdate, FrontierUpdateKind, ReopenScope,
        record_evidence,
    };

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("probe");

    for (surface, dim) in [
        ("POST http://198.51.100.10:80/login", "auth_session"),
        ("GET http://198.51.100.10:80/search?q", "input_execution"),
        ("GET http://203.0.113.20:8080/status", "access_state"),
    ] {
        FrontierMatrix::upsert_cell_with_trust(
            bb.as_ref(),
            surface,
            dim,
            1.0,
            FrontierTrust::Confirmed,
            Some("ev-seed"),
            None,
            &author,
        )
        .await
        .unwrap();
        FrontierMatrix::record_cell_result(
            bb.as_ref(),
            None,
            FrontierCellUpdate::new(surface, dim, FrontierUpdateKind::ScopedTried, "ev-s1", author.clone())
                .with_scope("baseline_1"),
            3,
        )
        .await
        .unwrap();
    }

    // 1. CrossSurface with NO target_surface must NOT blindly flip all decayed cells across hosts.
    record_evidence(
        bb.as_ref(),
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "lead/global_unscoped".to_owned(),
            target_surface: None,
            value: serde_json::json!({"note": "unscoped"}),
            evidence_event_id: "ev-2".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    for (surface, dim) in [
        ("POST http://198.51.100.10:80/login", "auth_session"),
        ("GET http://203.0.113.20:8080/status", "access_state"),
    ] {
        let cell = FrontierMatrix::get_cell(bb.as_ref(), surface, dim).await.unwrap().unwrap();
        assert!(
            matches!(cell.state, FrontierCellState::ScopedTried { .. }),
            "unscoped CrossSurface must not blindly reopen {surface}"
        );
    }

    // 2. CrossSurface targeting host 198.51.100.10:80 reopens sibling cells on THAT host only,
    //    leaving unrelated host 203.0.113.20:8080 untouched.
    record_evidence(
        bb.as_ref(),
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "lead/host10_cred".to_owned(),
            target_surface: Some("POST http://198.51.100.10:80/login".to_owned()),
            value: serde_json::json!({"user": "svc"}),
            evidence_event_id: "ev-3".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    let host10_sibling = FrontierMatrix::get_cell(
        bb.as_ref(),
        "GET http://198.51.100.10:80/search?q",
        "input_execution",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(host10_sibling.state, FrontierCellState::ReopenCandidate { .. }));
    let host20_unrelated = FrontierMatrix::get_cell(
        bb.as_ref(),
        "GET http://203.0.113.20:8080/status",
        "access_state",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(host20_unrelated.state, FrontierCellState::ScopedTried { .. }),
        "unrelated host must stay ScopedTried instead of mass-reopening"
    );
}
