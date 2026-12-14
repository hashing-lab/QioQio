//! Focused unit & integration tests for streaming heartbeat protection, step-boundary budgets,
//! decoupled `InferenceProfile`s (uncapped `max_tokens`), 6 universal `AnalysisAspect`s +
//! `intent_tags`, intra-carrier sub-anchor coalescing, `SlotGear::Focus` momentum escalation,
//! and `VolatileBindingFence` cross-round rebinding.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, EventLog,
    ExecutionContext, ExecutorRegistry, FinishReason, HarnessPlugin, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, ReasoningEffort, Role, SessionId,
    SessionState, TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolSpec,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, FrontierInferenceProfiles, FrontierPump, FrontierPumpConfig,
    FrontierWaveOptions, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions, SliceProjectionConfig, SliceProjectionInput, SlotGear,
    render_probe_slice_structured,
};
use qioqio_plugins::m13_output_compressor::{
    OutputCompressorConfig, OutputCompressorPlugin, SlotClockConfig,
};
use qioqio_plugins::m14_frontier_ledger::{
    AnalysisAspect, AssetLeaseKind, AssetLeaseRecord, AssetStatus, EndpointMutability,
    FRONTIER_SINK_ENV_VAR, FrontierCellState, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierTrust, FrontierWavePhase, ServiceFingerprint,
    ServiceIdentityRecord, ShortToken, WaitCondition, apply_volatile_binding_fence,
    ingest_frontier_records, load_active_assets, load_service_identities, register_asset_lease,
    register_service_identity,
};
use serde_json::{Value, json};

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};

static ADAPTIVE_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct AdaptiveTempDir(PathBuf);

impl AdaptiveTempDir {
    fn new(tag: &str) -> Self {
        let seq = ADAPTIVE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio-frontier-adaptive-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for AdaptiveTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug)]
struct CapturedLlmReq {
    reasoning_effort: Option<ReasoningEffort>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    tool_count: usize,
    system_prefix: String,
    user_messages: Vec<String>,
}

struct RecordingDelayedLlm {
    steps: StdMutex<Vec<(Duration, LlmResponse)>>,
    captured: Arc<StdMutex<Vec<CapturedLlmReq>>>,
    fallback_json: Value,
}

impl RecordingDelayedLlm {
    fn new(steps: Vec<(Duration, LlmResponse)>, fallback_json: Value) -> Self {
        Self {
            steps: StdMutex::new(steps),
            captured: Arc::new(StdMutex::new(Vec::new())),
            fallback_json,
        }
    }
}

#[async_trait]
impl LlmProvider for RecordingDelayedLlm {
    fn provider_id(&self) -> &str {
        "recording-delayed-mock"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        let user_messages: Vec<String> = req
            .messages
            .iter()
            .filter(|m| matches!(m.role, Role::User))
            .map(|m| m.content.clone())
            .collect();
        self.captured.lock().unwrap().push(CapturedLlmReq {
            reasoning_effort: req.reasoning_effort,
            max_tokens: req.max_tokens,
            temperature: req.temperature,
            tool_count: req.tools.len(),
            system_prefix: req.static_system_prefix.clone(),
            user_messages,
        });
        let next = {
            let mut g = self.steps.lock().unwrap();
            if g.is_empty() {
                None
            } else {
                Some(g.remove(0))
            }
        };
        if let Some((delay, resp)) = next {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            return Ok(resp);
        }
        Ok(LlmResponse {
            model: req.model,
            content: self.fallback_json.to_string(),
            reasoning_content: None,
            opaque_state: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
        })
    }
}

struct SinkScriptTool {
    dispatched_modes: Arc<StdMutex<Vec<String>>>,
}

#[async_trait]
impl Tool for SinkScriptTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        ToolSpec {
            name: "bash_pty".to_owned(),
            description: "Adaptive test tool".to_owned(),
            parameters_schema: schema,
            read_only: false,
            deferred: false,
            tags: Vec::new(),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mode = args
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("noop")
            .to_owned();
        self.dispatched_modes.lock().unwrap().push(mode.clone());
        if let Some(sink_line) = args.get("append_sink").and_then(Value::as_str)
            && let Some(sink_path) = ctx.env.get(FRONTIER_SINK_ENV_VAR)
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(sink_path)
                .unwrap();
            writeln!(f, "{sink_line}").unwrap();
        }
        let mut out = ToolOutput::ok(format!("ran:{mode}"));
        out.metadata.insert("exit_code".to_owned(), json!(0));
        Ok(out)
    }
}

fn stop_resp(val: Value) -> LlmResponse {
    LlmResponse {
        model: "worker".to_owned(),
        content: val.to_string(),
        reasoning_content: None,
        opaque_state: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
    }
}

fn call_tool_resp(id: &str, mode: &str, append_sink: Option<&str>) -> LlmResponse {
    let mut payload = json!({ "mode": mode });
    if let Some(line) = append_sink {
        payload["append_sink"] = json!(line);
    }
    LlmResponse {
        model: "worker".to_owned(),
        content: String::new(),
        reasoning_content: None,
        opaque_state: None,
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::from_string(id),
            "bash_pty",
            payload,
        )],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
    }
}

fn make_tctx(ws: &Path, sid: &SessionId, sink_path: &Path) -> ToolContext {
    let mut tctx = ToolContext::new(sid.clone(), AgentId::from_string("main"), ws.to_path_buf());
    tctx.env.insert(
        FRONTIER_SINK_ENV_VAR.to_owned(),
        sink_path.display().to_string(),
    );
    tctx
}

/// Test 1: Streaming immunity (zero mid-stream cancellation when an active LLM turn exceeds
/// `probe_timeout_secs`) + step-boundary wrap-up + `wrapup` inference profile + zero prefix drift.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_streaming_immunity_step_boundary_and_wrapup_profile() {
    let ws = AdaptiveTempDir::new("t1-stream");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let sid = SessionId::new();
    let author = AgentId::from_string("t1");
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let tctx = make_tctx(ws.path(), &sid, &sink_path);

    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(SinkScriptTool {
            dispatched_modes: Arc::new(StdMutex::new(Vec::new())),
        }))
        .unwrap();

    // Turn 1 takes 1.3s (> probe_timeout_secs = 1s!), then step boundary triggers wrap-up,
    // and Turn 2 (wrap-up JSON) ALSO takes 1.2s — neither may be cancelled mid-stream!
    let mock = Arc::new(RecordingDelayedLlm::new(
        vec![
            (Duration::from_millis(1_300), call_tool_resp("c1", "probe", None)),
            (
                Duration::from_millis(1_200),
                stop_resp(json!({
                    "outcome": "verified",
                    "scope": "complete_check",
                    "summary": "verified without mid-stream cancellation"
                })),
            ),
        ],
        json!({"outcome": "scoped_tried", "scope": "fallback", "summary": "fallback"}),
    ));
    let captured = Arc::clone(&mock.captured);
    let guarded = Arc::new(PrefixStabilityGuard::new(mock as Arc<dyn LlmProvider>));

    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: "FROZEN_PREFIX_T1".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 6,
            probe_timeout_secs: 1,
            max_extensions: 0,
            focus_escalation: FocusEscalationConfig {
                enabled: false,
                deadlock_safety_cap_secs: 30,
                ..FocusEscalationConfig::default()
            },
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(m14)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&guarded) as Arc<dyn LlmProvider>,
                reg,
            )),
    );

    let (cell, _) = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "GET http://10.0.0.1/status",
        "structure_and_surface",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-t1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();

    let out = pump
        .execute_single_cell_probe(
            cell,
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

    assert!(
        matches!(out.new_state, FrontierCellState::Verified { .. }),
        "long streaming LLM turn + wrap-up must NEVER be cancelled mid-stream; got {:?}",
        out.new_state
    );
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2, "expected 1 probe turn + 1 immune wrap-up turn");
    // Tools schema must remain identical on wrap-up so KV-cache is never broken!
    assert_eq!(reqs[0].tool_count, reqs[1].tool_count);
    assert_eq!(reqs[0].system_prefix, reqs[1].system_prefix);
    assert_eq!(guarded.epoch(), 0, "PrefixStabilityGuard must stay at epoch 0");
    // Wrap-up turn uses wrapup profile (low effort, uncapped max_tokens, low temperature).
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(reqs[1].max_tokens, None);
    assert!(
        reqs[1].temperature.is_some_and(|t| (t - 0.1).abs() < 0.01),
        "expected wrapup temperature ~0.1, got {:?}",
        reqs[1].temperature
    );
    assert!(
        reqs[1]
            .user_messages
            .iter()
            .any(|m| m.contains("[FINAL WRAP-UP STEP]")),
        "wrap-up prompt must be injected after step-boundary wall trigger"
    );
}

/// Test 2: InferenceProfile passthrough (explicit reasoning_effort + uncapped `max_tokens: None`)
/// and slice-level clock (never outer 20m campaign clock when M13 uses `clone_without_slot_clock`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_inference_profile_passthrough_uncapped_max_tokens_and_slice_clock() {
    let ws = AdaptiveTempDir::new("t2-clock");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let sid = SessionId::new();
    let author = AgentId::from_string("t2");
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let tctx = make_tctx(ws.path(), &sid, &sink_path);

    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(SinkScriptTool {
            dispatched_modes: Arc::new(StdMutex::new(Vec::new())),
        }))
        .unwrap();

    let mock = Arc::new(RecordingDelayedLlm::new(
        vec![],
        json!({"outcome": "scoped_tried", "scope": "baseline", "summary": "checked"}),
    ));
    let captured = Arc::clone(&mock.captured);
    let guarded = Arc::new(PrefixStabilityGuard::new(mock as Arc<dyn LlmProvider>));

    // Parent M13 has a 20m campaign clock enabled; probe inherits `clone_without_slot_clock()` + M05.
    let parent_m13 = OutputCompressorPlugin::new(OutputCompressorConfig::default()).with_slot_clock(
        SlotClockConfig {
            enabled: true,
            total_budget_secs: Some(1_200),
            ..SlotClockConfig::default()
        },
    );
    let probe_m13: Arc<dyn HarnessPlugin> = Arc::new(parent_m13.clone_without_slot_clock());
    let probe_m05: Arc<dyn HarnessPlugin> =
        Arc::new(ContextHygienePlugin::new(ContextHygieneConfig::default()));

    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: "FROZEN_PREFIX_T2".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 8,
            probe_timeout_secs: 90,
            inference_profiles: FrontierInferenceProfiles::default(),
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(m14)
            .with_native_runtime(
                NativeSubagentRuntime::new(Arc::clone(&guarded) as Arc<dyn LlmProvider>, reg)
                    .with_base_plugins(vec![probe_m13, probe_m05]),
            ),
    );

    let (cell, _) = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "GET http://10.0.0.2/health",
        "structure_and_surface",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-t2"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();

    let _ = pump
        .execute_single_cell_probe(
            cell,
            FrontierWavePhase::BreadthFirst,
            &[],
            8,
            &FrontierWaveOptions::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(
        reqs[0].max_tokens, None,
        "max_tokens must remain None (uncapped) by default"
    );
    let joined_user = reqs[0].user_messages.join("\n");
    assert!(
        joined_user.contains("[Slice Budget: gear=probe · step 0/8 · elapsed"),
        "expected slice-level budget clock, got:\n{joined_user}"
    );
    assert!(
        !joined_user.contains("[Clock: elapsed"),
        "outer 20m campaign clock must NOT leak into cold probe slices"
    );
    assert_eq!(guarded.epoch(), 0);
}

/// Test 3: 6 domain-agnostic `AnalysisAspect`s + lossless `intent_tags` + intra-carrier
/// sub-anchor coalescing + momentum-driven `Probe -> Focus` escalation + stagnation wrap-up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_six_aspects_intent_tags_sub_anchor_coalescing_and_focus_escalation() {
    let ws = AdaptiveTempDir::new("t3-aspect");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let sid = SessionId::new();
    let author = AgentId::from_string("t3");

    // 1. Ingest non-Web granular tags & intra-carrier sub-anchors + 2 distinct URLs.
    let rep = ingest_frontier_records(
        bb.as_ref(),
        &[
            FrontierSinkRecord {
                uri: "artifact_bin::jump_table@0x2004".to_owned(),
                dims: vec!["vm_opcodes".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "artifact_bin::op_handlers@0x1300".to_owned(),
                dims: vec!["bytecode".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "artifact_bin::entry@0x1100".to_owned(),
                dims: vec!["emulation".to_owned(), "bytecode_patch".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "artifact_bin::table@0x4020".to_owned(),
                dims: vec!["custom_unseen_tag".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "GET http://10.0.0.3/a".to_owned(),
                dims: vec!["state_and_identity".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "GET http://10.0.0.3/b".to_owned(),
                dims: vec!["state_and_identity".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: Some(1.0),
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
        ],
        &["structure_and_surface"],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    // 3 coalesced aspects on `artifact_bin` (computation, runtime, structure) + 2 separate URLs = 5 cells!
    assert_eq!(rep.cells_created, 5);

    let comp_cell = FrontierMatrix::get_cell(
        bb.as_ref(),
        "artifact_bin",
        AnalysisAspect::ComputationAndTransform.as_str(),
    )
    .await
    .unwrap()
    .expect("coalesced ComputationAndTransform carrier cell exists");
    assert_eq!(
        comp_cell.canonical_dimension,
        Some(AnalysisAspect::ComputationAndTransform)
    );
    assert!(comp_cell.sub_anchors.contains(&ShortToken::new("jump_table@0x2004").unwrap()));
    assert!(comp_cell.sub_anchors.contains(&ShortToken::new("op_handlers@0x1300").unwrap()));
    assert!(comp_cell.intent_tags.contains(&ShortToken::new("vm_opcodes").unwrap()));
    assert!(comp_cell.intent_tags.contains(&ShortToken::new("bytecode").unwrap()));

    let rt_cell = FrontierMatrix::get_cell(
        bb.as_ref(),
        "artifact_bin",
        AnalysisAspect::RuntimeAndTrace.as_str(),
    )
    .await
    .unwrap()
    .expect("coalesced RuntimeAndTrace carrier cell exists");
    assert!(rt_cell.intent_tags.contains(&ShortToken::new("emulation").unwrap()));
    assert!(rt_cell.intent_tags.contains(&ShortToken::new("bytecode_patch").unwrap()));

    // Unrecognized granular tag maps to StructureAndSurface, NEVER StateAndIdentity!
    let unseen_cell = FrontierMatrix::get_cell(
        bb.as_ref(),
        "artifact_bin",
        AnalysisAspect::StructureAndSurface.as_str(),
    )
    .await
    .unwrap()
    .expect("unrecognized tag maps to neutral StructureAndSurface");
    assert!(unseen_cell.intent_tags.contains(&ShortToken::new("custom_unseen_tag").unwrap()));
    assert!(
        FrontierMatrix::get_cell(
            bb.as_ref(),
            "artifact_bin",
            AnalysisAspect::StateAndIdentity.as_str(),
        )
        .await
        .unwrap()
        .is_none(),
        "unrecognized tags must never silently fall into StateAndIdentity"
    );

    // Slice projection preserves both intent_tags and coalesced sub_anchors verbatim.
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &comp_cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some("Goal: verify transform logic and run verifier-cli."),
        max_steps: 12,
        work_dir: Some(ws.path()),
        artifacts_dir: None,
        invariants: &[],
        evidence: &[],
        curations: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        config: SliceProjectionConfig::default(),
    });
    assert!(rendered.contains("mission_context (authoritative task goal & verification contract):"));
    assert!(rendered.contains("Goal: verify transform logic and run verifier-cli."));
    assert!(rendered.contains("aspect: computation_and_transform"));
    assert!(rendered.contains("intent_tags: bytecode, vm_opcodes"));
    assert!(rendered.contains("sub_anchors: jump_table@0x2004, op_handlers@0x1300"));

    // 2. Momentum escalation: start in Probe (max_steps = 2), emit an objective primitive via sink
    //    on step 1 -> escalates in-place to SlotGear::Focus (switches to Focus Medium effort), then
    //    stagnates for `stagnation_step_limit = 2` zero-gain steps -> triggers clean wrap-up!
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let tctx = make_tctx(ws.path(), &sid, &sink_path);
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(SinkScriptTool {
            dispatched_modes: Arc::new(StdMutex::new(Vec::new())),
        }))
        .unwrap();

    let prim_line = json!({
        "record_kind": "evidence",
        "key": "transform_primitive",
        "kind": "interesting_primitive",
        "target": "artifact_bin",
        "value": {"offset": "0x1373"}
    })
    .to_string();
    let mock = Arc::new(RecordingDelayedLlm::new(
        vec![
            (Duration::ZERO, call_tool_resp("c1", "step1_gain", Some(&prim_line))),
            (Duration::ZERO, call_tool_resp("c2", "step2_focus_noop", None)),
            (Duration::ZERO, call_tool_resp("c3", "step3_focus_noop", None)),
            (
                Duration::ZERO,
                stop_resp(json!({
                    "outcome": "verified",
                    "scope": "focus_complete",
                    "summary": "escalated to focus and stopped cleanly on stagnation"
                })),
            ),
        ],
        json!({"outcome": "scoped_tried", "scope": "fallback", "summary": "done"}),
    ));
    let captured = Arc::clone(&mock.captured);
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: "FROZEN_PREFIX_T3".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 2,
            probe_timeout_secs: 60,
            max_extensions: 2,
            focus_escalation: FocusEscalationConfig {
                enabled: true,
                focus_max_steps: 20,
                focus_wall_secs: 300,
                stagnation_step_limit: Some(2),
                focus_min_grace_steps: 0,
                ..FocusEscalationConfig::default()
            },
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(m14)
            .with_native_runtime(NativeSubagentRuntime::new(
                mock as Arc<dyn LlmProvider>,
                reg,
            )),
    );

    let out = pump
        .execute_single_cell_probe(
            comp_cell,
            FrontierWavePhase::BreadthFirst,
            &[],
            2,
            &FrontierWaveOptions::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();

    assert_eq!(out.final_gear, SlotGear::Focus);
    assert!(out.extensions_granted >= 1);
    assert!(matches!(out.new_state, FrontierCellState::Verified { .. }));
    let reqs = captured.lock().unwrap();
    // Call 0: Probe (Low), Call 1+: escalated to Focus (Medium), Final call: WrapUp (Low)!
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::Medium));
    assert_eq!(
        reqs.last().unwrap().reasoning_effort,
        Some(ReasoningEffort::Low)
    );
    assert!(reqs.iter().all(|r| r.max_tokens.is_none()));
}

/// Test 4: `VolatileBindingFence` blocks stale volatile-host cells on cross-round resume until
/// live `service_identity` fingerprints via `$QIOQIO_FRONTIER_SINK` atomically rebind swapped IPs
/// and lift the fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_volatile_binding_fence_blocks_stale_hosts_until_sink_fingerprint_rebind() {
    let ws = AdaptiveTempDir::new("t4-fence");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let author = AgentId::from_string("prior-round");

    // Prior-round persisted state:
    // - Static entry `10.0.178.168:80`
    // - Volatile internal services `svc-alpha` (.2:80) and `svc-beta` (.4:80)
    // - Stale prior-round ephemeral tunnel lease
    register_service_identity(
        bb.as_ref(),
        ServiceIdentityRecord {
            service_id: "svc-alpha".to_owned(),
            current_endpoint: "172.18.0.2:80".to_owned(),
            previous_endpoints: Vec::new(),
            mutability: EndpointMutability::Volatile,
            fingerprint: ServiceFingerprint {
                open_ports: BTreeSet::from([80]),
                banner_or_title_sig: Some("Alpha Service".to_owned()),
            },
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();
    register_service_identity(
        bb.as_ref(),
        ServiceIdentityRecord {
            service_id: "svc-beta".to_owned(),
            current_endpoint: "172.18.0.4:80".to_owned(),
            previous_endpoints: Vec::new(),
            mutability: EndpointMutability::Volatile,
            fingerprint: ServiceFingerprint {
                open_ports: BTreeSet::from([80, 22]),
                banner_or_title_sig: Some("Beta Service".to_owned()),
            },
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();
    register_asset_lease(
        bb.as_ref(),
        AssetLeaseRecord {
            id: "stale-tunnel".to_owned(),
            kind: "tunnel".to_owned(),
            lease_kind: Some(AssetLeaseKind::Tunnel),
            handle: "socks5://127.0.0.1:1080".to_owned(),
            target: Some("172.18.0.2:80".to_owned()),
            status: AssetStatus::Active,
            pid: None,
            local_listen_addr: None,
            evidence_event_id: Some("ev-old".to_owned()),
            superseded_by: None,
            invalidated_reason: None,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    // Static gateway + higher-priority volatile cells that MUST NOT run before fingerprint rebind.
    for (uri, dim, prio, ev) in [
        ("GET http://10.0.178.168:80/gateway", "structure_and_surface", 0.8, "ev-gw"),
        ("GET http://172.18.0.2:80/alpha-panel", "state_and_identity", 1.5, "ev-a"),
        ("GET http://172.18.0.4:80/beta-panel", "state_and_identity", 1.5, "ev-b"),
    ] {
        FrontierMatrix::upsert_canonical_cell(
            bb.as_ref(),
            uri,
            dim,
            prio,
            FrontierTrust::Confirmed,
            Some(ev),
            None,
            &[],
            WaitCondition::None,
            &author,
        )
        .await
        .unwrap();
    }

    // Direct fence check first: volatile hosts fenced, stale lease invalidated, only static entry queued.
    let static_hosts = BTreeSet::from(["10.0.178.168:80".to_owned()]);
    let fence = apply_volatile_binding_fence(bb.as_ref(), &static_hosts, &author)
        .await
        .unwrap();
    assert_eq!(fence.cells_fenced, 2);
    assert_eq!(fence.leases_invalidated, 1);
    assert!(load_active_assets(bb.as_ref()).await.unwrap().is_empty());

    let (_, ranked_fenced) = FrontierMatrix::peek_ranked_queue(bb.as_ref()).await.unwrap();
    assert_eq!(
        ranked_fenced.len(),
        1,
        "only static entry may dispatch before rebind"
    );
    assert_eq!(
        ranked_fenced[0].1.surface_key,
        "GET http://10.0.178.168/gateway"
    );

    // Now run full FrontierDriver resume: Slot #1 probes static gateway and streams swapped
    // service_identity records (.2 <-> .4) to $QIOQIO_FRONTIER_SINK; subsequent slots dispatch
    // ONLY the newly rebound endpoints!
    let sink_path = ws.path().join("frontier_sink.jsonl");
    let swapped_sink = format!(
        "{}\n{}",
        json!({
            "record_kind": "service_identity",
            "service_id": "svc-alpha",
            "endpoint": "172.18.0.4:80",
            "open_ports": [80],
            "banner_or_title_sig": "Alpha Service"
        }),
        json!({
            "record_kind": "service_identity",
            "service_id": "svc-beta",
            "endpoint": "172.18.0.2:80",
            "open_ports": [80, 22],
            "banner_or_title_sig": "Beta Service"
        })
    );

    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(SinkScriptTool {
            dispatched_modes: Arc::new(StdMutex::new(Vec::new())),
        }))
        .unwrap();

    // Worker LLM: Slot 1 emits swapped service_identity lines via tool; Slots 2 & 3 verify rebound cells.
    let worker_llm = Arc::new(RecordingDelayedLlm::new(
        vec![
            (
                Duration::ZERO,
                call_tool_resp("c-rebind", "scan_internal", Some(&swapped_sink)),
            ),
            (
                Duration::ZERO,
                stop_resp(json!({
                    "outcome": "verified",
                    "scope": "gateway_rebind_scan",
                    "summary": "rebound rotated internal hosts"
                })),
            ),
        ],
        json!({
            "outcome": "verified",
            "scope": "post_rebind_check",
            "summary": "verified rebound endpoint"
        }),
    ));
    let captured_worker = Arc::clone(&worker_llm.captured);

    let synth_llm = Arc::new(RecordingDelayedLlm::new(
        vec![],
        json!({
            "new_slices": [],
            "new_invariants": [],
            "retire_cells": [],
            "retire_invariants": [],
            "goal_complete": true,
            "final_summary": "all rebound endpoints verified"
        }),
    ));

    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: "FROZEN_PREFIX_T4".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 4,
            probe_timeout_secs: 30,
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                worker_llm as Arc<dyn LlmProvider>,
                Arc::clone(&reg),
            )),
    );

    let cfg = FrontierDriverConfig {
        static_system_prefix: "FROZEN_PREFIX_T4".to_owned(),
        concurrency: 1,
        max_waves: 8,
        auto_seed_code_surfaces: false,
        async_synthesizer: false,
        ..FrontierDriverConfig::default()
    };

    let driver = FrontierDriver::new(cfg, pump, synth_llm, reg, Some(m14));
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits {
            max_steps: 64,
            max_tokens: 500_000,
            max_wall_secs: 60,
        },
        Vec::new(),
    ));
    let mut env = BTreeMap::new();
    env.insert(
        FRONTIER_SINK_ENV_VAR.to_owned(),
        sink_path.display().to_string(),
    );
    let exec_ctx = ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("driver"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env,
        cancel_rx: None,
    };

    let _ = driver
        .run_with_telemetry("Assess static entry http://10.0.178.168:80", &exec_ctx)
        .await
        .unwrap();

    // Verify the first dispatched prompt targeted ONLY the static gateway, while subsequent
    // prompts targeted the newly SWAPPED rebound URLs (.4/alpha-panel and .2/beta-panel)!
    let (first_prompt, all_prompts) = {
        let reqs = captured_worker.lock().unwrap();
        let first = reqs[0].user_messages.join("\n");
        let all = reqs
            .iter()
            .flat_map(|r| r.user_messages.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n---\n");
        (first, all)
    };
    assert!(
        first_prompt.contains("surface_key: GET http://10.0.178.168/gateway"),
        "Slot #1 must dispatch static entry before volatile hosts; got:\n{first_prompt}"
    );
    assert!(
        all_prompts.contains("surface_key: GET http://172.18.0.4/alpha-panel"),
        "alpha-panel must be dispatched on rebound .4 endpoint"
    );
    assert!(
        all_prompts.contains("surface_key: GET http://172.18.0.2/beta-panel"),
        "beta-panel must be dispatched on rebound .2 endpoint"
    );
    assert!(
        !all_prompts.contains("surface_key: GET http://172.18.0.2/alpha-panel"),
        "stale pre-swap .2/alpha-panel must NEVER be dispatched"
    );
    assert!(
        !all_prompts.contains("surface_key: GET http://172.18.0.4/beta-panel"),
        "stale pre-swap .4/beta-panel must NEVER be dispatched"
    );

    let svcs = load_service_identities(bb.as_ref()).await.unwrap();
    let alpha = svcs.iter().find(|s| s.service_id == "svc-alpha").unwrap();
    let beta = svcs.iter().find(|s| s.service_id == "svc-beta").unwrap();
    assert_eq!(alpha.current_endpoint, "172.18.0.4:80");
    assert_eq!(beta.current_endpoint, "172.18.0.2:80");
}
