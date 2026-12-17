//! Focused verification suite for the `M04` / `M14` physical split and dual-track execution
//! drivers (`SessionDriver` + pure-IoC `FrontierDriver` + interactive cold `FrontierSweep`).
//!
//! Covers all 4 functional verification groups:
//! 1. Physical isolation & zero free-text guarantee (`cyber`/`code-audit` vs `software-dev` M04
//!    keyed slot `supersede` + profile mutual-exclusion validation).
//! 2. `FrontierDriver` 4-wave cold workers + on-demand 0-history `Synthesizer` wakeup with
//!    100% identical `static_system_prefix` & `tools` schema (`PrefixStabilityGuard` epoch 0)
//!    and cross-wave `ProtocolInvariant` propagation.
//! 3. Two-phase backoff yield (`0.25^k`, `POST /login` -> `ScopedTried(expandable=true)`, never
//!    `HardClosed`) + Phase 2 `DeepeningRecall` with duplicate-scope rejection + shallow
//!    `400/422` `HardClosed` false-negative guardrail.
//! 4. Interactive `FrontierSweep` from `minimal` preserving parent `ToolRegistry` & static
//!    prefix (`PrefixStabilityGuard` epoch 0) while streaming wave events and returning only
//!    verified `EvidenceRecord`s.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, ChatMessage, CoreResult, DefaultSessionState,
    EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorKind, ExecutorRegistry,
    FinishReason, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginContext, ReasoningEffort, SessionId, SessionState, TokenUsage,
    Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m04_state_blackboard::{BlackboardSlotKind, list_active_slots};
use qioqio_plugins::m10_safety_guard::FailClosedHitlApprover;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions,
};
use qioqio_plugins::m14_frontier_ledger::{
    FrontierCellState, FrontierCellUpdate, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierTrust, FrontierUpdateKind, FrontierWavePhase,
    load_prefix_damping_map,
};
use qioqio_profiles::{CliOverrides, DriverKind};
use serde_json::{Value, json};

use super::assembly::assemble_plugins_and_tools_with_handles;
use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};
use super::frontier_sweep::{FrontierSweepRequest, FrontierSweepRunner, FrontierSweepTool};
use super::profile::{load_effective_profile, resolve_profiles_dir};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct LocalTempDir(PathBuf);

impl LocalTempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio-frontier-driver-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for LocalTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ScriptedRecordingLlm {
    responses: Arc<Mutex<VecDeque<String>>>,
    seen_requests: Arc<Mutex<Vec<LlmRequest>>>,
}

impl ScriptedRecordingLlm {
    fn new(responses: Vec<Value>) -> Self {
        let queue = responses
            .into_iter()
            .map(|v| serde_json::to_string(&v).unwrap())
            .collect();
        Self {
            responses: Arc::new(Mutex::new(queue)),
            seen_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn snapshot_requests(&self) -> Vec<LlmRequest> {
        self.seen_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedRecordingLlm {
    fn provider_id(&self) -> &str {
        "scripted-recording-llm"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        self.seen_requests.lock().unwrap().push(req.clone());
        let content = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| json!({"outcome": "hard_closed", "summary": "done"}).to_string());
        Ok(LlmResponse {
            model: req.model,
            content,
            reasoning_content: None,
            opaque_state: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 150,
                output_tokens: 40,
                cached_tokens: 120,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

async fn append_tool_ev(log: &InMemoryEventLog, content: &str, is_error: bool) -> String {
    let head = log.head().await.unwrap();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let env = EventEnvelope::new(
        head,
        AgentId::from_string("main"),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from_string(format!("call-{seq}")),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput {
                content: content.to_owned(),
                is_error,
                metadata: BTreeMap::new(),
                offloaded_path: None,
            },
            duration_ms: 8,
        },
    );
    let id = env.id.to_string();
    log.append(env).await.unwrap();
    id
}

fn build_test_driver(
    guarded_llm: Arc<dyn LlmProvider>,
    shared_prefix: &str,
    concurrency: usize,
    target_flags: usize,
    m14: Option<Arc<FrontierLedgerPlugin>>,
) -> FrontierDriver {
    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: concurrency,
        default_max_steps_per_probe: 6,
        probe_model: Some("worker-model".to_owned()),
        probe_reasoning_effort: ReasoningEffort::Low,
        probe_timeout_secs: 15,
        circuit_breaker_strikes: 3,
        ..FrontierPumpConfig::default()
    };
    let mut opts = OrchestratorRuntimeOptions::default()
        .with_max_concurrent_workers(2)
        .with_frontier_pump_config(pump_cfg.clone())
        .with_native_runtime(NativeSubagentRuntime::new(
            Arc::clone(&guarded_llm),
            Arc::clone(&tool_reg),
        ));
    if let Some(ledger) = &m14 {
        opts = opts.with_frontier_ledger(Arc::clone(ledger));
    }
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "worker-model".to_owned(),
            default_static_prefix: shared_prefix.to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg,
        Arc::new(ExecutorRegistry::new()),
        opts,
    );
    let cfg = FrontierDriverConfig {
        scenario_id: "cyber".to_owned(),
        static_system_prefix: shared_prefix.to_owned(),
        worker_model: "worker-model".to_owned(),
        synthesizer_model: "synth-model".to_owned(),
        concurrency,
        max_steps_per_probe: 6,
        max_waves: 8,
        target_flags,
        synthesizer_plateau_waves: 5,
        synthesizer_primitive_threshold: 5,
        default_sink_dimensions: vec!["access".to_owned()],
        budget: BudgetLimits {
            max_steps: 64,
            max_tokens: 500_000,
            max_wall_secs: 120,
        },
        ..FrontierDriverConfig::default()
    };
    FrontierDriver::new(cfg, pump, guarded_llm, tool_reg, m14)
}

fn make_exec_ctx(
    ws: &std::path::Path,
    sid: SessionId,
    session: Arc<dyn SessionState>,
    log: Arc<dyn EventLog>,
    bb: Arc<dyn BlackboardStore>,
) -> ExecutionContext {
    ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("main"),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    }
}

/// Test 1 (物理隔离与零自由文本校验):
/// - `cyber` & `code-audit` mount `M14` (`driver = Frontier`) with ZERO `M04` or free-text tools.
/// - `software-dev` mounts `M04` (`driver = Session`) with ZERO `M14` overhead, and `bb_write`
///   with `slot` + `supersede_key` cleanly archives obsolete drafts from active slot views.
/// - `ProfileConfig::validate()` rejects enabling both `m04_state_blackboard` and
///   `m14_frontier_ledger` on the same profile layer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test1_physical_isolation_zero_free_text_and_m04_slot_supersede() {
    let dir = LocalTempDir::new("t1");
    let profiles_dir = resolve_profiles_dir(None);
    let hitl = Arc::new(FailClosedHitlApprover);

    // 1. Validate 1+4+1 (+ cyber variants) profile alignment.
    for (scenario, expected_driver, expect_m04, expect_m14) in [
        ("minimal", DriverKind::Session, false, false),
        ("software-dev", DriverKind::Session, true, false),
        ("general-collab-proposal", DriverKind::Session, true, false),
        ("infinity", DriverKind::Session, true, false),
        ("cyber", DriverKind::Frontier, false, true),
        ("cyber-container", DriverKind::Frontier, false, true),
        ("cyber-tsecbench", DriverKind::Frontier, false, true),
        ("code-audit", DriverKind::Frontier, false, true),
    ] {
        let p = load_effective_profile(
            &profiles_dir,
            None,
            Some(scenario),
            &[],
            Some(&CliOverrides::default()),
        )
        .unwrap_or_else(|e| panic!("load {scenario} failed: {e}"));
        assert_eq!(p.scenario.driver, expected_driver, "driver mismatch for {scenario}");
        let enabled = p.plugins.effective_enabled();
        assert_eq!(
            enabled.iter().any(|id| id == "m04_state_blackboard"),
            expect_m04,
            "m04 mismatch for {scenario}: {enabled:?}"
        );
        assert_eq!(
            enabled.iter().any(|id| id == "m14_frontier_ledger"),
            expect_m14,
            "m14 mismatch for {scenario}: {enabled:?}"
        );
    }

    // 2. Mutual exclusion guard: enabling BOTH M04 and M14 fails validation.
    let mut bad = load_effective_profile(
        &profiles_dir,
        None,
        Some("cyber"),
        &[],
        Some(&CliOverrides::default()),
    )
    .unwrap();
    bad.plugins.enabled.push("m04_state_blackboard".to_owned());
    let err = bad.validate().expect_err("M04 + M14 co-mounting must be rejected");
    assert!(
        err.to_string().contains("physically isolated"),
        "expected mutual exclusion error, got: {err}"
    );

    // 3. Assemble `cyber` and `code-audit`: zero M04 / free-text tools; M14 + seed_code_surfaces present.
    for scenario in ["cyber", "code-audit"] {
        let profile = load_effective_profile(
            &profiles_dir,
            None,
            Some(scenario),
            &[],
            Some(&CliOverrides::default()),
        )
        .unwrap();
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let assembled = assemble_plugins_and_tools_with_handles(
            &profile,
            dir.path(),
            session,
            bb,
            None,
            None,
            Arc::new(ExecutorRegistry::new()),
            None,
            None,
            Vec::new(),
            None,
            hitl.clone(),
            false,
            false,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(assembled.frontier_ledger.is_some(), "{scenario} must mount M14");
        assert!(assembled.blackboard_plugin.is_none(), "{scenario} must NOT mount M04");

        let reg = assembled.tool_registry.read().unwrap();
        for forbidden in [
            "bb_write",
            "bb_read",
            "bb_list",
            "bb_claim",
            "bb_release",
            "bb_delete",
            "bb_record_fact",
            "bb_record_deliverable",
            "bb_record_attempt",
            "todo",
            "update_plan",
        ] {
            assert!(
                !reg.contains(forbidden),
                "{scenario} must NOT expose free-text/M04 tool '{forbidden}'"
            );
        }
        for required in [
            "frontier_upsert",
            "frontier_record_result",
            "frontier_record_evidence",
            "frontier_register_invariant",
            "seed_code_surfaces",
        ] {
            assert!(
                reg.contains(required),
                "{scenario} must expose structured M14/M01 tool '{required}'"
            );
        }
    }

    // 4. Assemble `software-dev`: zero M14 overhead + M04 keyed slot `supersede_key` archives old slot.
    let sw_profile = load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &[],
        Some(&CliOverrides::default()),
    )
    .unwrap();
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let sw = assemble_plugins_and_tools_with_handles(
        &sw_profile,
        dir.path(),
        Arc::clone(&session),
        Arc::clone(&bb),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        None,
        hitl,
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(sw.frontier_ledger.is_none(), "software-dev must NOT mount M14");
    let m04 = sw.blackboard_plugin.expect("software-dev mounts M04");
    {
        let reg = sw.tool_registry.read().unwrap();
        for forbidden in [
            "frontier_upsert",
            "frontier_record_result",
            "frontier_record_evidence",
            "frontier_register_invariant",
            "seed_code_surfaces",
        ] {
            assert!(
                !reg.contains(forbidden),
                "software-dev must NOT expose M14 tool '{forbidden}'"
            );
        }
        assert!(reg.contains("bb_write"));
    }

    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("architect"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(sid, AgentId::from_string("architect"), dir.path().to_path_buf());
    let w1 = m04
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("slot-v1"),
                "bb_write",
                json!({
                    "key": "contracts/auth_v1",
                    "slot": "interface_contracts",
                    "value": { "header": "X-Legacy-Auth" }
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unused")) })),
        )
        .await
        .unwrap();
    assert!(!w1.is_error, "slot v1 write failed: {}", w1.content);

    let w2 = m04
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("slot-v2"),
                "bb_write",
                json!({
                    "key": "contracts/auth_v2",
                    "slot": "interface_contracts",
                    "supersede_key": "contracts/auth_v1",
                    "value": { "header": "Authorization: Bearer <jwt>" }
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unused")) })),
        )
        .await
        .unwrap();
    assert!(!w2.is_error, "slot v2 supersede failed: {}", w2.content);

    let active_contracts: Vec<_> = list_active_slots(bb.as_ref())
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.slot == BlackboardSlotKind::InterfaceContracts)
        .collect();
    assert_eq!(active_contracts.len(), 1);
    assert_eq!(active_contracts[0].key, "contracts/auth_v2");
}

/// Test 2 (`FrontierDriver` 冷实例多波循环与前缀稳定性):
/// Dispatches 4 sequential cold-worker waves (`concurrency = 1`) + wakes the 0-history
/// `Synthesizer` on new verified evidence, ALL through one shared `PrefixStabilityGuard`:
/// - Every worker starts with 0 conversation history (`messages.len() == 1`, `<frontier_probe_slice>`).
/// - `static_system_prefix` & `tools` schema bytes are 100% identical across all workers and the
///   synthesizer (`PrefixStabilityGuard::epoch() == 0`).
/// - A `ProtocolInvariant` registered in Wave 1 propagates automatically into Waves 2–4.
#[tokio::test]
async fn test2_frontier_driver_4_cold_waves_synthesizer_prefix_stability_and_invariants() {
    let ws = LocalTempDir::new("ws");
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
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
    let author = AgentId::from_string("main");

    // Seed 4 Confirmed Uncovered cells with deterministic descending priorities.
    for (surf, dim, prio) in [
        ("GET /api/step1", "access", 1.00),
        ("GET /api/step2", "access", 0.95),
        ("GET /api/step3", "access", 0.90),
        ("GET /api/step4", "access", 0.85),
    ] {
        FrontierMatrix::upsert_cell(bb.as_ref(), surf, dim, prio, false, &author)
            .await
            .unwrap();
    }

    // Scripted sequence:
    // 1) Wave 1 probe -> registers ProtocolInvariant `api_version`
    // 2) Wave 2 probe -> records new VerifiedFact with spill pointer -> triggers Synthesizer!
    // 3) Synthesizer (0-history) -> reads invariant + evidence, returns synthesis summary
    // 4) Wave 3 probe -> hard_closed
    // 5) Wave 4 probe -> hard_closed
    let raw_llm = Arc::new(ScriptedRecordingLlm::new(vec![
        json!({
            "outcome": "hard_closed",
            "closure_proof": "structural_absence",
            "new_invariants": [{
                "key": "api_version",
                "rule": "X-Api-Version: 2 header is mandatory on all /api/* requests"
            }],
            "summary": "step1 verified header requirement"
        }),
        json!({
            "outcome": "verified",
            "new_facts": [{
                "key": "finding/step2_leak",
                "kind": "verified_fact",
                "target": "GET /api/step2",
                "value": {"secret": "internal-token-xyz"},
                "spill_path": ".qioqio/spills/wave2.raw.log"
            }],
            "summary": "step2 leaked internal token"
        }),
        json!({
            "new_slices": [],
            "new_invariants": [],
            "goal_complete": false,
            "final_summary": "Synthesized step2 leak with api_version invariant"
        }),
        json!({ "outcome": "hard_closed", "closure_proof": "structural_absence", "summary": "step3 closed" }),
        json!({ "outcome": "hard_closed", "closure_proof": "structural_absence", "summary": "step4 closed" }),
    ]));
    let guarded_llm = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&raw_llm) as Arc<dyn LlmProvider>,
    ));

    let shared_prefix = "FROZEN_FRONTIER_DRIVER_STATIC_PREFIX_V1";
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let driver = build_test_driver(
        Arc::clone(&guarded_llm) as Arc<dyn LlmProvider>,
        shared_prefix,
        1,
        0,
        Some(m14),
    );
    let exec_ctx = make_exec_ctx(
        ws.path(),
        sid,
        session,
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb),
    );

    let (outcome, telemetry) = driver
        .run_with_telemetry("Audit /api/step1..4", &exec_ctx)
        .await
        .unwrap();

    assert!(outcome.verified, "all 4 cells should be covered: {outcome:?}");
    assert!(
        telemetry.waves_executed >= 4,
        "expected >= 4 cold waves, got {}",
        telemetry.waves_executed
    );
    assert_eq!(
        telemetry.synthesizer_invocations, 1,
        "new verified evidence in wave 2 must wake stateless Synthesizer once"
    );
    assert_eq!(
        guarded_llm.epoch(),
        0,
        "PrefixStabilityGuard must stay at epoch 0 across all cold workers + Synthesizer"
    );

    let reqs = raw_llm.snapshot_requests();
    assert_eq!(reqs.len(), 5, "4 cold workers + 1 synthesizer call");
    let first_tools = &reqs[0].tools;
    for (idx, req) in reqs.iter().enumerate() {
        assert_eq!(req.static_system_prefix, shared_prefix, "prefix drift at call {idx}");
        assert_eq!(&req.tools, first_tools, "tools schema drift at call {idx}");
        assert_eq!(
            req.messages.len(),
            1,
            "every cold worker and synthesizer must start with 0 prior history (call {idx})"
        );
    }

    // Synthesizer (call index 2) received `<frontier_synthesizer_slice>`, the spill pointer, and invariant.
    let synth_prompt = &reqs[2].messages[0].content;
    assert!(synth_prompt.contains("<frontier_synthesizer_slice>"));
    assert!(synth_prompt.contains(".qioqio/spills/wave2.raw.log"));
    assert!(synth_prompt.contains("X-Api-Version: 2"));

    // Waves 2, 3, 4 (call indices 1, 3, 4) ALL received the Wave 1 ProtocolInvariant!
    for idx in [1usize, 3, 4] {
        let prompt = &reqs[idx].messages[0].content;
        assert!(prompt.contains("<frontier_probe_slice>"), "call {idx} not probe slice");
        assert!(
            prompt.contains("X-Api-Version: 2"),
            "ProtocolInvariant from Wave 1 must propagate to cold worker call {idx}:\n{prompt}"
        );
    }
}

/// Test 3 (两阶段退避让路、回捞兜底与假阴性护栏):
/// - `POST /login` after 2 zero-gain misses stays `ScopedTried(expandable=true)` (NEVER `HardClosed`)
///   with `0.0625` priority (`0.25^2`), yielding to `GET /api/config (1.0)` in Phase 1.
/// - Once `Confirmed Uncovered == 0` with goal unmet (`target_flags = 1`), `FrontierDriver` enters
///   Phase 2 (`DeepeningRecall`), recalls `POST /login`, blocks duplicate `tried_scopes` replay,
///   and verifies an upgraded non-overlapping scope.
/// - Shallow `HTTP/1.1 400 Bad Request` evidence refuses `HardClosed` (`rejected_shallow_hard_close`).
#[tokio::test]
async fn test3_two_phase_backoff_yield_phase2_recall_and_shallow_400_guardrail() {
    let ws = LocalTempDir::new("ws");
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    // 1. Shallow 400/422 false-negative guardrail refuses HardClosed.
    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /api/json_only", "input", 1.0, false, &author)
        .await
        .unwrap();
    let ev_400 = append_tool_ev(
        &log,
        "HTTP/1.1 400 Bad Request\n{\"error\":\"invalid JSON syntax\"}",
        false,
    )
    .await;
    let shallow_res = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /api/json_only",
            "input",
            FrontierUpdateKind::HardClosed,
            ev_400,
            author.clone(),
        ),
        3,
    )
    .await
    .unwrap();
    assert!(
        shallow_res.rejected_shallow_hard_close,
        "shallow 400 syntax error must be rejected from HardClosed"
    );
    assert!(
        matches!(
            shallow_res.cell.state,
            FrontierCellState::ScopedTried { expandable: true, .. }
        ),
        "shallow 400 must downgrade to ScopedTried(expandable=true), got {:?}",
        shallow_res.cell.state
    );
    // Clean up that auxiliary cell into a fresh store for the clean two-phase test.
    let bb2: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    FrontierMatrix::upsert_cell(bb2.as_ref(), "POST /login", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb2.as_ref(), "GET /api/config", "access", 1.0, false, &author)
        .await
        .unwrap();

    // 2. Two zero-gain misses on POST /login -> ScopedTried(expandable=true), priority 0.0625.
    for sc in [
        "dict:common.txt:0..500,principal:admin",
        "dict:common.txt:500..1000,principal:admin",
    ] {
        let ev = append_tool_ev(&log, "HTTP/1.1 401 Invalid credentials", false).await;
        FrontierMatrix::record_cell_result(
            bb2.as_ref(),
            Some(log.as_ref()),
            FrontierCellUpdate::new(
                "POST /login",
                "auth:bruteforce",
                FrontierUpdateKind::ScopedTried,
                ev,
                author.clone(),
            )
            .with_scope(sc),
            3,
        )
        .await
        .unwrap();
    }
    let pmap = load_prefix_damping_map(bb2.as_ref()).await.unwrap();
    let login_before = FrontierMatrix::get_cell(bb2.as_ref(), "POST /login", "auth:bruteforce")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        login_before.state,
        FrontierCellState::ScopedTried { expandable: true, .. }
    ));
    let eff_after_two_zero_gain = login_before.effective_priority(&pmap);
    assert!(
        eff_after_two_zero_gain > 0.05 && eff_after_two_zero_gain < 0.08,
        "2 zero-gain strikes should decay priority via 0.25^2 (~0.066), got {eff_after_two_zero_gain}"
    );

    // 3. FrontierDriver waves:
    //    - Wave 1 (BreadthFirst): pops GET /api/config (1.0) first -> HardClosed.
    //    - Wave 2 (DeepeningRecall): recalls POST /login -> attempts duplicate scope -> BLOCKED!
    //    - Wave 3 (DeepeningRecall): recalls POST /login -> upgraded distinct scope -> Verified deliverable!
    let raw_llm = Arc::new(ScriptedRecordingLlm::new(vec![
        json!({ "outcome": "hard_closed", "summary": "GET /api/config properly returns 404" }),
        json!({
            "outcome": "scoped_tried",
            "scope": "dict:common.txt:0..500,principal:admin",
            "summary": "accidental duplicate scope replay"
        }),
        json!({
            "outcome": "verified",
            "scope": "dict:extended_top5k,principal:admin",
            "new_facts": [{
                "key": "flag/admin_weak_pw",
                "kind": "deliverable",
                "target": "POST /login",
                "value": {"flag": "flag{phase2_recall_ok}"}
            }],
            "summary": "recovered credential via Phase 2 non-overlapping scope"
        }),
    ]));
    let guarded = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&raw_llm) as Arc<dyn LlmProvider>,
    ));
    let shared_prefix = "FROZEN_TWO_PHASE_PREFIX";
    let driver = build_test_driver(
        Arc::clone(&guarded) as Arc<dyn LlmProvider>,
        shared_prefix,
        2,
        1,
        None,
    );
    let exec_ctx = make_exec_ctx(
        ws.path(),
        sid,
        session,
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb2),
    );
    let (outcome, telemetry) = driver.run_with_telemetry("Capture 1 flag", &exec_ctx).await.unwrap();

    assert!(outcome.verified, "target flag must be reached in Phase 2: {outcome:?}");
    assert_eq!(
        telemetry.phases_visited,
        vec![FrontierWavePhase::BreadthFirst, FrontierWavePhase::DeepeningRecall],
        "expected BreadthFirst -> DeepeningRecall progression"
    );
    assert_eq!(guarded.epoch(), 0);

    let reqs = raw_llm.snapshot_requests();
    assert!(
        reqs[0].messages[0].content.contains("surface_key: GET /api/config"),
        "Wave 1 must dispatch GET /api/config (1.0) first"
    );
    assert!(
        reqs[1].messages[0].content.contains("surface_key: POST /login")
            && reqs[1].messages[0].content.contains("wave_phase: deepening_recall"),
        "Wave 2 must recall POST /login in Phase 2"
    );
    assert!(
        reqs[2].messages[0].content.contains("surface_key: POST /login"),
        "Wave 3 must retry POST /login after duplicate scope rejection"
    );
    let login_after = FrontierMatrix::get_cell(bb2.as_ref(), "POST /login", "auth:bruteforce")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(login_after.state, FrontierCellState::Verified { .. }));
}

/// Test 4 (交互态热切 `FrontierSweep` 不破缓存测试):
/// Assembles a `minimal` session, locks `PrefixStabilityGuard` on the parent session's exact
/// `static_system_prefix` + `ToolRegistry` specs, invokes `frontier_sweep` as an isolated child
/// `M14` + `FrontierDriver` sub-campaign, and verifies:
/// - Parent `ToolRegistry` specs and `static_system_prefix` are 100% unchanged (`epoch == 0`).
/// - Parent event log receives live streamed `frontier_sweep_*` progress events.
/// - Result returns ONLY verified `EvidenceRecord`s and objective summary counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test4_interactive_frontier_sweep_from_minimal_preserves_parent_prefix_and_tools() {
    let ws = LocalTempDir::new("ws");
    let profiles_dir = resolve_profiles_dir(None);
    let mut minimal = load_effective_profile(
        &profiles_dir,
        None,
        Some("minimal"),
        &[],
        Some(&CliOverrides::default()),
    )
    .unwrap();
    let parent_prefix = "IMMUTABLE_MINIMAL_PARENT_STATIC_PREFIX";
    minimal.model.static_system_prefix = Some(parent_prefix.to_owned());

    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let parent_bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let assembled = assemble_plugins_and_tools_with_handles(
        &minimal,
        ws.path(),
        Arc::clone(&session),
        Arc::clone(&parent_bb),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        None,
        Arc::new(FailClosedHitlApprover),
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .unwrap();

    let parent_specs_before = assembled.tool_registry.read().unwrap().all_specs();
    let parent_names_before: Vec<String> = parent_specs_before.iter().map(|s| s.name.clone()).collect();

    // Lock parent PrefixStabilityGuard on Turn 1 before invoking FrontierSweep.
    let parent_raw_llm = Arc::new(ScriptedRecordingLlm::new(vec![
        json!("turn1 ok"),
        json!("turn2 ok after frontier_sweep"),
    ]));
    let parent_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&parent_raw_llm) as Arc<dyn LlmProvider>,
    ));
    let parent_req = |msg: &str, tools: Vec<qioqio_core::ToolSpec>| LlmRequest {
        model: "parent-model".to_owned(),
        static_system_prefix: parent_prefix.to_owned(),
        messages: vec![ChatMessage::user(msg)],
        tools,
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };
    parent_guard
        .complete(parent_req("Hello minimal session", parent_specs_before.clone()))
        .await
        .unwrap();
    assert_eq!(parent_guard.epoch(), 0);

    // Run isolated child FrontierSweep from minimal session.
    let child_llm = Arc::new(ScriptedRecordingLlm::new(vec![
        json!({
            "outcome": "verified",
            "new_facts": [{
                "key": "audit/auth_bypass",
                "kind": "verified_fact",
                "target": "GET /internal/debug",
                "value": {"status": "unauthenticated_200"}
            }],
            "summary": "Confirmed unauthenticated access on /internal/debug"
        }),
        json!({
            "new_slices": [],
            "new_invariants": [],
            "goal_complete": true,
            "final_summary": "Verified 1 unauthenticated debug endpoint"
        }),
    ]));
    let child_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&child_llm) as Arc<dyn LlmProvider>,
    ));
    let runner = FrontierSweepRunner::new(
        "ISOLATED_CHILD_SWEEP_PREFIX".to_owned(),
        Arc::clone(&child_guard) as Arc<dyn LlmProvider>,
        Arc::clone(&child_guard) as Arc<dyn LlmProvider>,
        "worker-model".to_owned(),
        "synth-model".to_owned(),
        Arc::clone(&session),
        Arc::clone(&assembled.tool_registry),
        Arc::new(ExecutorRegistry::new()),
    );
    let sweep_tool = FrontierSweepTool::new(runner);
    let tctx = ToolContext::new(sid, AgentId::from_string("main"), ws.path().to_path_buf());
    let sweep_req = FrontierSweepRequest {
        goal: "Verify exposed internal debug routes".to_owned(),
        scenario: "cyber".to_owned(),
        initial_surfaces: vec![FrontierSinkRecord {
            uri: "GET /internal/debug".to_owned(),
            dims: vec!["auth:unauth".to_owned()],
            trust: FrontierTrust::Confirmed,
            ..Default::default()
        }],
        concurrency: Some(1),
        max_waves: Some(4),
        max_steps_per_probe: Some(6),
        ..Default::default()
    };
    let out = sweep_tool
        .execute(serde_json::to_value(sweep_req).unwrap(), &tctx)
        .await
        .unwrap();
    assert!(!out.is_error, "frontier_sweep failed: {}", out.content);
    let parsed: super::frontier_sweep::FrontierSweepResult =
        serde_json::from_str(&out.content).unwrap();
    assert!(parsed.verified);
    assert_eq!(parsed.verified_evidence.len(), 1);
    assert_eq!(parsed.verified_evidence[0].key, "audit/auth_bypass");
    assert_eq!(child_guard.epoch(), 0, "child sweep PrefixStabilityGuard must be epoch 0");

    // Verify parent ToolRegistry & static prefix are 100% untouched!
    let parent_specs_after = assembled.tool_registry.read().unwrap().all_specs();
    let parent_names_after: Vec<String> = parent_specs_after.iter().map(|s| s.name.clone()).collect();
    assert_eq!(
        parent_names_before, parent_names_after,
        "FrontierSweep must NEVER mutate parent ToolRegistry"
    );
    assert_eq!(parent_specs_before, parent_specs_after);
    parent_guard
        .complete(parent_req("Follow-up after sweep", parent_specs_after))
        .await
        .unwrap();
    assert_eq!(
        parent_guard.epoch(),
        0,
        "parent PrefixStabilityGuard must stay at epoch 0 after FrontierSweep"
    );

    // Verify parent blackboard was NOT polluted with child M14 cells, and parent event log received streamed sweep events.
    assert!(
        FrontierMatrix::load_all(parent_bb.as_ref()).await.unwrap().is_empty(),
        "isolated FrontierSweep must not pollute parent blackboard"
    );
    let events = log.all_events().await.unwrap();
    let verifiers: Vec<String> = events
        .into_iter()
        .filter_map(|e| match e.payload {
            EventPayload::VerificationResult { verifier, .. } => Some(verifier),
            _ => None,
        })
        .collect();
    assert!(
        verifiers.iter().any(|v| v == "frontier_sweep_start")
            && verifiers.iter().any(|v| v == "frontier_driver_wave")
            && verifiers.iter().any(|v| v == "frontier_sweep_complete"),
        "parent session must receive streamed frontier_sweep lifecycle & wave events, got: {verifiers:?}"
    );
}
