//! Focused integration tests for the pure domain-agnostic long-horizon Focus lifecycle:
//! 1. `StepActivityMonitor`: distinct actions (including distinct-arg non-zero exits) prevent
//!    6-step false kills; 4 repeated identical calls trigger `RepeatedOrFailing` clean wrap-up.
//! 2. Queue competition awareness: uncontested single carrier runs past 36 steps without cold
//!    reset; injecting a 2nd independent carrier triggers `competitive_yield_steps` yield.
//! 3. Zero-extension `ExecutionProvenance`: archives executed extensionless `$PWD` files and
//!    inline code payloads read-only under `invocations/<sha256>` and projects them to Wave 2,
//!    while unexecuted `memo.txt` is destroyed with `$PWD` and never persisted.
//! 4. Data-driven `ModelInferenceOverride`: distinct model IDs match independent role efforts,
//!    effort floors, gateway modes, and `ReasoningPhaseGuard` thresholds with `PrefixStabilityGuard::epoch() == 0`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreResult, ExecutorRegistry, FinishReason, InMemoryBlackboardStore,
    LlmProvider, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk, ReasoningEffort, SessionId,
    TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
    ToolRegistry,
};
use qioqio_llm::{
    AnthropicEffortRelayMode, GenaiProviderConfig, PrefixStabilityGuard,
    ReasoningPhaseGuardProvider,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, FrontierPump, FrontierPumpConfig, FrontierWaveOptions,
    MultiAgentOrchestratorConfig, NativeSubagentRuntime, OrchestratorRuntimeOptions, SlotGear,
};
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, DEFAULT_ORIGIN_HOST_KEY, FRONTIER_SINK_ENV_VAR, FrontierCell,
    FrontierCellState, FrontierLedgerConfig, FrontierLedgerPlugin, FrontierMatrix,
    FrontierSinkRecord, FrontierTrust, FrontierWavePhase, cell_host_lock_key,
    count_active_carriers, ingest_frontier_records, is_local_cohesive_carrier,
    is_relative_service_route, load_prior_invocations_for_surface, sha256_hex,
};
use qioqio_profiles::{
    GatewayThinkingMode, ModelInferenceOverride, ProfileConfig, ReasoningGuardOverride,
    ReasoningGuardTierOverride, RoleEffortOverrides,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::driver_frontier_helpers::normalize_relative_records_for_goal;
use super::model_override::{
    build_model_wire_overrides, effective_reasoning_phase_guard_config_for_profile,
    resolve_frontier_inference_profiles, resolve_synthesizer_effort_override,
};

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-lh-{tag}-{}-{}",
            std::process::id(),
            SessionId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_tctx(ws: &Path, sid: &SessionId, sink: &Path, artifacts_dir: &Path) -> ToolContext {
    let mut env = BTreeMap::new();
    env.insert(FRONTIER_SINK_ENV_VAR.to_owned(), sink.display().to_string());
    env.insert(
        ARTIFACTS_DIR_ENV_VAR.to_owned(),
        artifacts_dir.display().to_string(),
    );
    ToolContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("test-driver"),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        sandbox: None,
        sandbox_handle: None,
        env,
        cancel: None,
        read_only: false,
        tool_runner: None,
    }
}

fn tool_call_resp(call_id: &str, tool_name: &str, args: Value) -> LlmResponse {
    LlmResponse {
        content: String::new(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from_string(call_id),
            name: tool_name.to_owned(),
            arguments: args,
            opaque_state: None,
        }],
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 20,
            cached_tokens: 80,
            ..TokenUsage::default()
        },
        model: "test-model".to_owned(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }
}

fn verdict_resp(val: Value) -> LlmResponse {
    LlmResponse {
        content: val.to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 30,
            cached_tokens: 80,
            ..TokenUsage::default()
        },
        model: "test-model".to_owned(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

struct ScriptedSequenceLlm {
    responses: StdMutex<VecDeque<LlmResponse>>,
    fallback: LlmResponse,
    captured_prompts: Arc<StdMutex<Vec<String>>>,
}

impl ScriptedSequenceLlm {
    fn new(responses: Vec<LlmResponse>, fallback: LlmResponse) -> Self {
        Self {
            responses: StdMutex::new(responses.into()),
            fallback,
            captured_prompts: Arc::new(StdMutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl LlmProvider for ScriptedSequenceLlm {
    fn provider_id(&self) -> &str {
        "scripted-seq"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let prompt_blob = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.captured_prompts.lock().unwrap().push(prompt_blob);
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone()))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let resp = self.complete(request).await?;
        let (tx, rx) = mpsc::channel(4);
        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
        Ok(rx)
    }
}

struct ProbeCounterTool {
    name: &'static str,
    executed: Arc<AtomicUsize>,
    nonzero_exit: bool,
}

#[async_trait]
impl Tool for ProbeCounterTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.to_owned(),
            description: "Test probe execution tool".to_owned(),
            parameters_schema: BTreeMap::new(),
            read_only: false,
            deferred: false,
            tags: Vec::new(),
        }
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let idx = self.executed.fetch_add(1, Ordering::SeqCst);
        let mut out = if self.nonzero_exit {
            ToolOutput::err(format!("hypothesis #{idx} falsified (exit=1)"))
        } else {
            ToolOutput::ok(format!("probe step #{idx} ok"))
        };
        out.metadata.insert(
            "exit_code".to_owned(),
            json!(if self.nonzero_exit { 1 } else { 0 }),
        );
        Ok(out)
    }
}

fn confirmed_rec(uri: &str, dim: &str) -> FrontierSinkRecord {
    FrontierSinkRecord {
        uri: uri.to_owned(),
        dims: vec![dim.to_owned()],
        trust: FrontierTrust::Confirmed,
        priority: None,
        priority_tier: None,
        linked_evidence_ids: Vec::new(),
        meta: None,
    }
}

async fn seed_single_cell(bb: &Arc<dyn BlackboardStore>, uri: &str) -> FrontierCell {
    let author = AgentId::from_string("seed");
    ingest_frontier_records(
        bb.as_ref(),
        &[confirmed_rec(uri, "computation_and_transform")],
        &[],
        None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::load_all(bb.as_ref())
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
}

fn build_test_pump(
    prefix: &str,
    pump_cfg: FrontierPumpConfig,
    bb: Arc<dyn BlackboardStore>,
    llm: Arc<dyn LlmProvider>,
    reg: Arc<RwLock<ToolRegistry>>,
) -> FrontierPump {
    let m14 = Arc::new(FrontierLedgerPlugin::new(FrontierLedgerConfig::default(), bb));
    FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: prefix.to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg,
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(m14)
            .with_native_runtime(NativeSubagentRuntime::new(llm, reg)),
    )
}

/// Test 1: `StepActivityMonitor` prevents false 6-step kills on 15 consecutive distinct actions
/// (even with 0 Sink writes and non-zero exits), while 4 repeated identical calls trigger immediate
/// `RepeatedOrFailing` clean wrap-up.
#[tokio::test]
async fn test_1_step_activity_distinct_actions_no_false_kill_and_repeated_loop_stall() {
    let ws = TestTempDir::new("t1");
    let art_dir = ws.path().join("artifacts");
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let sid = SessionId::new();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let cell = seed_single_cell(&bb, "local_carrier_a").await;
    let tctx = make_tctx(ws.path(), &sid, &sink_path, &art_dir);

    // Part A: 15 distinct invocations returning exit_code=1 and 0 Sink writes.
    let executed = Arc::new(AtomicUsize::new(0));
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(ProbeCounterTool {
            name: "bash_pty",
            executed: Arc::clone(&executed),
            nonzero_exit: true,
        }))
        .unwrap();

    let mut script: Vec<LlmResponse> = (0..15)
        .map(|i| tool_call_resp(&format!("d{i}"), "bash_pty", json!({"trial": i})))
        .collect();
    script.push(verdict_resp(json!({
        "outcome": "verified",
        "scope": "after_15_distinct_trials",
        "summary": "completed 15 distinct trials without false stagnation kill"
    })));
    let llm = Arc::new(ScriptedSequenceLlm::new(
        script,
        verdict_resp(json!({"outcome": "scoped_tried", "scope": "fallback", "summary": "done"})),
    ));
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&llm) as Arc<dyn LlmProvider>
    ));
    let pump = build_test_pump(
        "FROZEN_PREFIX_LH1",
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 12,
            ..FrontierPumpConfig::default()
        },
        Arc::clone(&bb),
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        reg,
    );

    let out = pump
        .execute_single_cell_probe(
            cell.clone(),
            FrontierWavePhase::BreadthFirst,
            &[],
            12,
            &FrontierWaveOptions {
                initial_gear: SlotGear::Focus,
                ..FrontierWaveOptions::default()
            },
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    assert_eq!(executed.load(Ordering::SeqCst), 15);
    assert!(matches!(out.new_state, FrontierCellState::Verified { .. }));
    assert_eq!(prefix_guard.epoch(), 0);

    // Part B: 4 consecutive identical repeats (reordered JSON keys) trigger immediate wrap-up.
    let loop_exec = Arc::new(AtomicUsize::new(0));
    let reg_b = Arc::new(RwLock::new(ToolRegistry::new()));
    reg_b
        .write()
        .unwrap()
        .register_builtin(Arc::new(ProbeCounterTool {
            name: "bash_pty",
            executed: Arc::clone(&loop_exec),
            nonzero_exit: false,
        }))
        .unwrap();
    let loop_script: Vec<LlmResponse> = (0..8)
        .map(|i| {
            let args = if i % 2 == 0 {
                json!({"a": 1, "b": "same"})
            } else {
                json!({"b": "same", "a": 1})
            };
            tool_call_resp(&format!("r{i}"), "bash_pty", args)
        })
        .collect();
    let loop_llm = Arc::new(ScriptedSequenceLlm::new(
        loop_script,
        verdict_resp(json!({
            "outcome": "scoped_tried",
            "scope": "loop_stalled",
            "summary": "halted cleanly on hard loop stall"
        })),
    ));
    let loop_pump = build_test_pump(
        "FROZEN_PREFIX_LH1B",
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 12,
            focus_escalation: FocusEscalationConfig {
                hard_loop_stall_limit: Some(4),
                focus_min_grace_steps: 16,
                ..FocusEscalationConfig::default()
            },
            ..FrontierPumpConfig::default()
        },
        Arc::clone(&bb),
        Arc::clone(&loop_llm) as Arc<dyn LlmProvider>,
        reg_b,
    );
    let _ = loop_pump
        .execute_single_cell_probe(
            cell,
            FrontierWavePhase::BreadthFirst,
            &[],
            12,
            &FrontierWaveOptions {
                initial_gear: SlotGear::Focus,
                ..FrontierWaveOptions::default()
            },
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    // 1 initial DistinctAction + 4 RepeatedOrFailing = 5 actual calls before wrap-up closes tools.
    assert_eq!(loop_exec.load(Ordering::SeqCst), 5);
    assert!(
        loop_llm
            .captured_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("[FINAL WRAP-UP STEP]"))
    );
}

/// Test 2: Uncontested single carrier (`active_carriers == 1`) continues continuously past the
/// 36-step competitive box (40 distinct steps, 0 cold resets); with a 2nd independent carrier
/// present, `Focus` switches to `Competitive` and yields cleanly at `competitive_yield_steps`.
#[tokio::test]
async fn test_2_uncontested_long_horizon_past_36_steps_vs_competitive_yield() {
    let ws = TestTempDir::new("t2");
    let art_dir = ws.path().join("artifacts");
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let sid = SessionId::new();
    let tctx = make_tctx(ws.path(), &sid, &sink_path, &art_dir);

    // Part A: Uncontested solo carrier runs 40 continuous distinct steps (> 36 competitive cap).
    let bb_a: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let solo_cell = seed_single_cell(&bb_a, "solo_artifact_carrier").await;
    let executed_a = Arc::new(AtomicUsize::new(0));
    let reg_a = Arc::new(RwLock::new(ToolRegistry::new()));
    reg_a
        .write()
        .unwrap()
        .register_builtin(Arc::new(ProbeCounterTool {
            name: "bash_pty",
            executed: Arc::clone(&executed_a),
            nonzero_exit: false,
        }))
        .unwrap();

    let mut script_a: Vec<LlmResponse> = (0..40)
        .map(|i| tool_call_resp(&format!("u{i}"), "bash_pty", json!({"iter": i})))
        .collect();
    script_a.push(verdict_resp(json!({
        "outcome": "verified",
        "scope": "uncontested_40_steps",
        "summary": "ran 40 continuous steps in uncontested focus"
    })));
    let llm_a = Arc::new(ScriptedSequenceLlm::new(
        script_a,
        verdict_resp(json!({"outcome": "scoped_tried", "scope": "fallback", "summary": "done"})),
    ));
    let guard_a = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&llm_a) as Arc<dyn LlmProvider>
    ));
    let pump_a = build_test_pump(
        "FROZEN_PREFIX_LH2A",
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 12,
            focus_escalation: FocusEscalationConfig {
                focus_max_steps: 36,
                uncontested_focus_max_steps: 96,
                competitive_yield_steps: Some(16),
                ..FocusEscalationConfig::default()
            },
            ..FrontierPumpConfig::default()
        },
        Arc::clone(&bb_a),
        Arc::clone(&guard_a) as Arc<dyn LlmProvider>,
        reg_a,
    );
    let out_a = pump_a
        .execute_single_cell_probe(
            solo_cell,
            FrontierWavePhase::BreadthFirst,
            &[],
            12,
            &FrontierWaveOptions {
                initial_gear: SlotGear::Focus,
                mission_context: Some(Arc::from("Verify artifact and invoke submit-tool.")),
                ..FrontierWaveOptions::default()
            },
            Arc::clone(&bb_a),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    let first_prompt_a = llm_a.captured_prompts.lock().unwrap()[0].clone();
    assert!(first_prompt_a.contains("max_steps: 96"));
    assert!(first_prompt_a.contains("Verify artifact and invoke submit-tool."));
    assert_eq!(executed_a.load(Ordering::SeqCst), 40);
    assert!(matches!(out_a.new_state, FrontierCellState::Verified { .. }));
    assert_eq!(guard_a.epoch(), 0);

    // Part B: 2 competing independent carriers -> yields cleanly at `competitive_yield_steps = 5`.
    let bb_b: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");
    ingest_frontier_records(
        bb_b.as_ref(),
        &[
            confirmed_rec("http://10.9.0.1/service", "computation_and_transform"),
            confirmed_rec("http://10.9.0.2/service", "structure_and_surface"),
        ],
        &[],
        None,
        &author,
    )
    .await
    .unwrap();
    let cell_b = FrontierMatrix::load_all(bb_b.as_ref())
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.surface_key.contains("10.9.0.1"))
        .unwrap();

    let executed_b = Arc::new(AtomicUsize::new(0));
    let reg_b = Arc::new(RwLock::new(ToolRegistry::new()));
    reg_b
        .write()
        .unwrap()
        .register_builtin(Arc::new(ProbeCounterTool {
            name: "bash_pty",
            executed: Arc::clone(&executed_b),
            nonzero_exit: false,
        }))
        .unwrap();

    let script_b: Vec<LlmResponse> = (0..20)
        .map(|i| tool_call_resp(&format!("c{i}"), "bash_pty", json!({"probe": i})))
        .collect();
    let llm_b = Arc::new(ScriptedSequenceLlm::new(
        script_b,
        verdict_resp(json!({
            "outcome": "scoped_tried",
            "scope": "yielded_for_competing_carrier",
            "summary": "yielded slot on competitive_yield_steps"
        })),
    ));
    let pump_b = build_test_pump(
        "FROZEN_PREFIX_LH2B",
        FrontierPumpConfig {
            default_concurrency: 2,
            default_max_steps_per_probe: 12,
            focus_escalation: FocusEscalationConfig {
                focus_max_steps: 36,
                uncontested_focus_max_steps: 96,
                focus_min_grace_steps: 4,
                competitive_yield_steps: Some(5),
                ..FocusEscalationConfig::default()
            },
            ..FrontierPumpConfig::default()
        },
        Arc::clone(&bb_b),
        Arc::clone(&llm_b) as Arc<dyn LlmProvider>,
        reg_b,
    );
    let _ = pump_b
        .execute_single_cell_probe(
            cell_b,
            FrontierWavePhase::BreadthFirst,
            &[],
            12,
            &FrontierWaveOptions {
                initial_gear: SlotGear::Focus,
                ..FrontierWaveOptions::default()
            },
            Arc::clone(&bb_b),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    assert_eq!(executed_b.load(Ordering::SeqCst), 5);
    assert!(
        llm_b
            .captured_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("gear=focus") && p.contains("mode=competitive"))
    );
}

/// Test 3: Zero-extension `ExecutionProvenance` archives BOTH an executed extensionless `$PWD`
/// file AND an inline code payload read-only under `$QIOQIO_ARTIFACTS_DIR/invocations/<sha256>`
/// and projects them into the next wave's slice, while unexecuted `memo.txt` is wiped with `$PWD`.
#[tokio::test]
async fn test_3_execution_provenance_zero_extension_and_inline_excludes_memo() {
    let ws = TestTempDir::new("t3");
    let art_dir = ws.path().join("artifacts");
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let sid = SessionId::new();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let cell = seed_single_cell(&bb, "target_module_blob").await;
    let tctx = make_tctx(ws.path(), &sid, &sink_path, &art_dir);

    let runner_body = "plain utf8 executable specification with zero extension or header\ncheck=42\n";
    let memo_body = "free text scratch notes that must NEVER persist across waves\n";
    let inline_cmd = "for i in 1 2 3 4 5 6 7 8 9 10; do printf 'candidate-%d-payload-check\\n' \"$i\"; done";
    let observed_cwd: Arc<StdMutex<Option<PathBuf>>> = Arc::new(StdMutex::new(None));

    struct WriteCwdTool {
        runner_body: String,
        memo_body: String,
        observed_cwd: Arc<StdMutex<Option<PathBuf>>>,
    }
    #[async_trait]
    impl Tool for WriteCwdTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "write".to_owned(),
                description: "Non-executing write helper".to_owned(),
                parameters_schema: BTreeMap::new(),
                read_only: false,
                deferred: false,
                tags: Vec::new(),
            }
        }
        async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            *self.observed_cwd.lock().unwrap() = Some(ctx.work_dir.clone());
            std::fs::write(ctx.work_dir.join("probe_runner"), &self.runner_body).unwrap();
            std::fs::write(ctx.work_dir.join("memo.txt"), &self.memo_body).unwrap();
            Ok(ToolOutput::ok("wrote probe_runner and memo.txt"))
        }
    }

    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(WriteCwdTool {
            runner_body: runner_body.to_owned(),
            memo_body: memo_body.to_owned(),
            observed_cwd: Arc::clone(&observed_cwd),
        }))
        .unwrap();
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(ProbeCounterTool {
            name: "bash_pty",
            executed: Arc::new(AtomicUsize::new(0)),
            nonzero_exit: false,
        }))
        .unwrap();

    let wave1_llm = Arc::new(ScriptedSequenceLlm::new(
        vec![
            tool_call_resp("w1", "write", json!({"path": "memo.txt"})),
            tool_call_resp("w2", "bash_pty", json!({"command": "./probe_runner --verify"})),
            tool_call_resp("w3", "bash_pty", json!({"command": inline_cmd})),
            verdict_resp(json!({
                "outcome": "scoped_tried",
                "scope": "wave1_pass",
                "summary": "wave 1 executed extensionless file and inline command"
            })),
        ],
        verdict_resp(json!({"outcome": "scoped_tried", "scope": "fallback", "summary": "done"})),
    ));
    let guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&wave1_llm) as Arc<dyn LlmProvider>
    ));
    let pump1 = build_test_pump(
        "FROZEN_PREFIX_LH3",
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 6,
            isolate_worker_cwd: true,
            ..FrontierPumpConfig::default()
        },
        Arc::clone(&bb),
        Arc::clone(&guard) as Arc<dyn LlmProvider>,
        Arc::clone(&reg),
    );
    let _ = pump1
        .execute_single_cell_probe(
            cell.clone(),
            FrontierWavePhase::BreadthFirst,
            &[],
            6,
            &FrontierWaveOptions::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    let wave1_cwd = observed_cwd.lock().unwrap().clone().expect("cwd captured");
    assert!(!wave1_cwd.exists(), "isolated worker $PWD must be wiped");

    let runner_sha = sha256_hex(runner_body.as_bytes());
    let inline_sha = sha256_hex(inline_cmd.as_bytes());
    let memo_sha = sha256_hex(memo_body.as_bytes());
    let inv_dir = art_dir.join("invocations");
    assert!(inv_dir.join(&runner_sha).is_file());
    assert!(inv_dir.join(&inline_sha).is_file());
    assert!(!inv_dir.join(&memo_sha).exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(inv_dir.join(&runner_sha))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o444);
    }

    let stored = load_prior_invocations_for_surface(bb.as_ref(), &cell.surface_key, Some(&art_dir), 12)
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().any(|r| r.payload_sha256 == runner_sha && r.tool_name == "bash_pty"));
    assert!(stored.iter().any(|r| r.payload_sha256 == inline_sha && r.tool_name == "bash_pty"));

    // Wave 2 receives compact `prior_invocations` projection without memo.txt.
    let wave2_llm = Arc::new(ScriptedSequenceLlm::new(
        vec![verdict_resp(json!({
            "outcome": "verified",
            "scope": "wave2_reused",
            "summary": "reused prior invocations"
        }))],
        verdict_resp(json!({"outcome": "verified", "scope": "wave2", "summary": "done"})),
    ));
    let guard2 = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&wave2_llm) as Arc<dyn LlmProvider>
    ));
    let pump2 = build_test_pump(
        "FROZEN_PREFIX_LH3",
        FrontierPumpConfig::default(),
        Arc::clone(&bb),
        Arc::clone(&guard2) as Arc<dyn LlmProvider>,
        reg,
    );
    let _ = pump2
        .execute_single_cell_probe(
            cell,
            FrontierWavePhase::DeepeningRecall,
            &[],
            6,
            &FrontierWaveOptions::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    let w2_prompts = wave2_llm.captured_prompts.lock().unwrap();
    assert!(w2_prompts[0].contains("prior_invocations"));
    assert!(w2_prompts[0].contains(&format!("invocations/{runner_sha}")));
    assert!(w2_prompts[0].contains(&format!("invocations/{inline_sha}")));
    assert!(!w2_prompts[0].contains("memo.txt"));
    assert_eq!(guard.epoch(), 0);
    assert_eq!(guard2.epoch(), 0);
}

/// Test 4: Data-driven `ModelInferenceOverride` resolves independent per-role efforts, minimum
/// effort floors, native gateway thinking modes, and `ReasoningPhaseGuard` thresholds for distinct
/// model families with zero hardcoded global floor and `PrefixStabilityGuard::epoch() == 0`.
#[tokio::test]
async fn test_4_model_inference_override_decoupling_and_prefix_stability() {
    let mut profile = ProfileConfig::default();
    profile.model.model_overrides = vec![
        ModelInferenceOverride {
            model_pattern: "model-alpha*".to_owned(),
            role_efforts: RoleEffortOverrides {
                probe: Some(ReasoningEffort::High),
                focus: Some(ReasoningEffort::High),
                synthesizer: Some(ReasoningEffort::High),
                synthesizer_deep: None,
                wrapup: Some(ReasoningEffort::Medium),
            },
            min_effort_floor: Some(ReasoningEffort::High),
            gateway_thinking_mode: Some(GatewayThinkingMode::AnthropicOutputConfigEffort),
            reasoning_guard: Some(ReasoningGuardOverride {
                enabled: Some(true),
                probe: Some(ReasoningGuardTierOverride {
                    max_reasoning_chars: Some(20),
                    max_reasoning_secs: Some(0),
                }),
                focus: Some(ReasoningGuardTierOverride {
                    max_reasoning_chars: Some(24),
                    max_reasoning_secs: Some(0),
                }),
                wrapup: None,
                salvage_head_chars: Some(12),
                salvage_tail_chars: Some(12),
                repetition_warmup_chars: None,
                ..Default::default()
            }),
            ..Default::default()
        },
        ModelInferenceOverride {
            model_pattern: "model-beta*".to_owned(),
            role_efforts: RoleEffortOverrides {
                probe: Some(ReasoningEffort::Low),
                focus: Some(ReasoningEffort::Medium),
                synthesizer: Some(ReasoningEffort::Low),
                synthesizer_deep: None,
                wrapup: Some(ReasoningEffort::Low),
            },
            min_effort_floor: None,
            gateway_thinking_mode: Some(GatewayThinkingMode::AdapterDefault),
            reasoning_guard: Some(ReasoningGuardOverride {
                enabled: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    profile.validate().expect("override profile must validate");

    let alpha_prof = resolve_frontier_inference_profiles(&profile, "anthropic::model-alpha-v2");
    assert_eq!(alpha_prof.probe.reasoning_effort, ReasoningEffort::High);
    assert_eq!(alpha_prof.focus.reasoning_effort, ReasoningEffort::High);
    assert_eq!(alpha_prof.wrapup.reasoning_effort, ReasoningEffort::Medium);
    assert_eq!(
        resolve_synthesizer_effort_override(&profile, "anthropic::model-alpha-v2"),
        Some(ReasoningEffort::High)
    );

    let beta_prof = resolve_frontier_inference_profiles(&profile, "openai::model-beta-fast");
    assert_eq!(beta_prof.probe.reasoning_effort, ReasoningEffort::Low);
    assert_eq!(beta_prof.focus.reasoning_effort, ReasoningEffort::Medium);
    assert_eq!(
        resolve_synthesizer_effort_override(&profile, "openai::model-beta-fast"),
        Some(ReasoningEffort::Low)
    );

    let wire_cfg = GenaiProviderConfig::new("custom")
        .with_model_wire_overrides(build_model_wire_overrides(&profile));
    assert_eq!(
        wire_cfg.effective_wire_settings("anthropic::model-alpha-v2"),
        (
            Some(ReasoningEffort::High),
            AnthropicEffortRelayMode::OutputConfigEffort
        )
    );
    assert_eq!(
        wire_cfg.effective_wire_settings("openai::model-beta-fast"),
        (None, AnthropicEffortRelayMode::AdapterDefault)
    );
    assert_eq!(
        wire_cfg.effective_wire_settings("unmatched-model"),
        (None, AnthropicEffortRelayMode::AdapterDefault)
    );

    struct StreamingReasoningMock;
    #[async_trait]
    impl LlmProvider for StreamingReasoningMock {
        fn provider_id(&self) -> &str {
            "reasoning-mock"
        }
        async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
            unreachable!()
        }
        async fn stream(&self, req: LlmRequest) -> CoreResult<LlmStream> {
            let (tx, rx) = mpsc::channel(8);
            let is_salvage = req.reasoning_effort == Some(ReasoningEffort::Minimal);
            tokio::spawn(async move {
                if !is_salvage {
                    let _ = tx
                        .send(Ok(LlmStreamChunk::ReasoningDelta(
                            "long deliberation exceeding alpha char cap 0123456789".to_owned(),
                        )))
                        .await;
                }
                let _ = tx
                    .send(Ok(LlmStreamChunk::TextDelta("{\"ok\":true}".to_owned())))
                    .await;
                let _ = tx
                    .send(Ok(LlmStreamChunk::Done(LlmResponse {
                        content: "{\"ok\":true}".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        model: req.model,
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    })))
                    .await;
            });
            Ok(rx)
        }
    }

    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::new(StreamingReasoningMock) as Arc<dyn LlmProvider>
    ));
    let guard_cfg = effective_reasoning_phase_guard_config_for_profile(&profile);
    let rpg = ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        guard_cfg,
    );

    let make_req = |model: &str, effort: ReasoningEffort| LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "FROZEN_PREFIX_LH4".to_owned(),
        messages: vec![qioqio_core::ChatMessage::user("go")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: Some(effort),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    let mut s_beta = rpg
        .stream(make_req("openai::model-beta-fast", ReasoningEffort::Low))
        .await
        .unwrap();
    while s_beta.recv().await.is_some() {}
    assert_eq!(rpg.salvaged_count(), 0);

    let mut s_alpha = rpg
        .stream(make_req("anthropic::model-alpha-v2", ReasoningEffort::High))
        .await
        .unwrap();
    while s_alpha.recv().await.is_some() {}
    assert_eq!(rpg.salvaged_count(), 1);
    assert_eq!(prefix_guard.epoch(), 0);
}

/// Test 5: Hostless relative service routes fold into the sole remote origin (never fragmenting
/// carrier count or colliding with local cohesive artifact lock keys), and single-origin goal
/// normalization resolves `GET /path` -> `GET http://<origin>/path` without touching local files.
#[tokio::test]
async fn test_5_relative_route_carrier_folding_and_local_lock_isolation() {
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");
    ingest_frontier_records(
        bb.as_ref(),
        &[
            confirmed_rec("http://10.0.0.9:8080", "structure_and_surface"),
            confirmed_rec("GET /", "state_and_identity"),
            confirmed_rec("GET /download", "state_and_identity"),
            confirmed_rec("POST /", "dataflow_and_input"),
        ],
        &[],
        None,
        &author,
    )
    .await
    .unwrap();

    // All 4 routes on the same single origin fold into 1 active carrier (Uncontested), not 4.
    assert_eq!(
        count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
            .await
            .unwrap(),
        1
    );

    // Local cohesive artifact uses its own lock key (never colliding with hostless relative routes).
    ingest_frontier_records(
        bb.as_ref(),
        &[confirmed_rec("module_bin", "computation_and_transform")],
        &[],
        None,
        &author,
    )
    .await
    .unwrap();
    let cells = FrontierMatrix::load_all(bb.as_ref()).await.unwrap();
    let rel_cell = cells.iter().find(|c| c.surface_key.contains("/download")).unwrap();
    let local_cell = cells.iter().find(|c| c.surface_key == "module_bin").unwrap();
    assert!(is_relative_service_route(&rel_cell.surface_key));
    assert!(!is_local_cohesive_carrier(rel_cell));
    assert_eq!(cell_host_lock_key(rel_cell), DEFAULT_ORIGIN_HOST_KEY);
    assert!(is_local_cohesive_carrier(local_cell));
    assert_ne!(cell_host_lock_key(local_cell), DEFAULT_ORIGIN_HOST_KEY);
    assert_eq!(
        count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
            .await
            .unwrap(),
        2
    );

    let mut recs = vec![
        confirmed_rec("GET /download", "state_and_identity"),
        confirmed_rec("module_bin", "computation_and_transform"),
    ];
    normalize_relative_records_for_goal(&mut recs, "Analyze service at 10.0.0.9:8080");
    assert_eq!(recs[0].uri, "GET http://10.0.0.9:8080/download");
    assert_eq!(recs[1].uri, "module_bin");

    let mut multi = vec![confirmed_rec("GET /status", "structure_and_surface")];
    normalize_relative_records_for_goal(&mut multi, "Targets: 10.0.0.1:80 and 10.0.0.2:80");
    assert_eq!(multi[0].uri, "GET /status");

    // Single-carrier focus converges effective pool concurrency to 1; multi-carrier restores K.
    assert_eq!(super::driver_frontier_pool::effective_pool_concurrency(3, 1, true), 1);
    assert_eq!(super::driver_frontier_pool::effective_pool_concurrency(3, 2, true), 3);
    assert_eq!(super::driver_frontier_pool::effective_pool_concurrency(3, 1, false), 3);
    assert_eq!(super::llm_chain::DEFAULT_TIER_TIMEOUT_MS, 120_000);
}
