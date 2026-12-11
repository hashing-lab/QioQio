//! Regression tests for exponential priority backoff (`0.25^k`), fine-grained
//! `ScopedTried` scope deduplication, continuation de-anchoring, Phase 2 deepening
//! recall, `M05` objective folding, `M07` Phase 2 convergence, and instant fact reopen.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, BudgetLimits,
    ChatMessage, CoreResult, DefaultSessionState, EventLog, ExecutorRegistry, FinishReason,
    HarnessPlugin, HookDecision, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, ModelHookContext, PluginManager, ReasoningEffort, SessionId,
    SessionState, StopContext, TokenUsage, ToolCallId, ToolCallNext, ToolCallSpec, ToolOutput,
    ToolRegistry,
};
use qioqio_llm::{PrefixStabilityGuard, PrefixValidator};
use qioqio_plugins::m04_state_blackboard::{
    BlackboardLedgerOptions, BlackboardPluginConfig, FrontierCellState, FrontierCellUpdate,
    FrontierMatrix, FrontierUpdateKind, FrontierWavePhase, MIN_DECAYED_PRIORITY,
    StateBlackboardPlugin, attach_pending_hypothesis, build_continuation_handoff,
    load_prefix_damping_map, render_continuation_handoff_prompt, strip_subjective_directives,
};
use qioqio_plugins::m05_context_hygiene::digest::build_compaction_digest;
use qioqio_plugins::m07_deterministic_verifier::{
    DeterministicVerifierConfig, DeterministicVerifierOptions, DeterministicVerifierPlugin,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{append_tool_result_event, make_plugin_ctx, make_tool_ctx};

struct ScriptedProbeLlm {
    responses: Arc<Mutex<VecDeque<Value>>>,
    seen_requests: Arc<Mutex<Vec<LlmRequest>>>,
}

impl ScriptedProbeLlm {
    fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into())),
            seen_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl LlmProvider for ScriptedProbeLlm {
    fn provider_id(&self) -> &str {
        "scripted-probe-llm"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        self.seen_requests.lock().unwrap().push(req.clone());
        let verdict = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| json!({"outcome": "scoped_tried", "summary": "default"}));
        Ok(LlmResponse {
            model: req.model,
            content: serde_json::to_string(&verdict).unwrap(),
            reasoning_content: None,
            opaque_state: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 120,
                output_tokens: 40,
                cached_tokens: 100,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

fn build_pump(
    llm: Arc<dyn LlmProvider>,
    shared_prefix: &str,
    strikes: u32,
) -> FrontierPump {
    let tool_reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: 2,
        default_max_steps_per_probe: 6,
        probe_model: Some("fast-probe-model".to_owned()),
        probe_reasoning_effort: ReasoningEffort::Low,
        probe_timeout_secs: 15,
        circuit_breaker_strikes: strikes,
        ..FrontierPumpConfig::default()
    };
    FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "strong-main-model".to_owned(),
            default_static_prefix: shared_prefix.to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg.clone(),
        exec_reg,
        OrchestratorRuntimeOptions::default()
            .with_max_concurrent_workers(4)
            .with_frontier_pump_config(pump_cfg)
            .with_native_runtime(NativeSubagentRuntime::new(llm, tool_reg)),
    )
}

/// Test 1 (退避让路测试):
/// Matrix holds both `POST /login` and `GET /api/config` (`Confirmed Uncovered`).
/// After 2 consecutive zero-gain baseline probes on `POST /login`:
/// - State stays `ScopedTried(expandable=true)` (NEVER `HardClosed`),
/// - Effective priority decays to `0.0625` (`0.25^2`), floored at `>= 0.005`,
/// - Next `FrontierPump` wave 100% prioritizes `GET /api/config (1.0)`,
/// - `M05` digest objectively folds zero-gain retries without false tombstones,
/// - Differential oracle signal resets `zero_gain_streak = 0` back to `1.0`.
#[tokio::test]
async fn backoff_defers_fruitless_probes_behind_uncovered_orthogonal_surface() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("main");

    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /login", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /api/config", "access", 1.0, false, &author)
        .await
        .unwrap();

    // Two consecutive zero-gain baseline probes on POST /login.
    let ev1 = append_tool_result_event(&log, "bash_pty", "HTTP/1.1 401 Invalid credentials", false).await;
    let r1 = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:bruteforce",
            FrontierUpdateKind::ScopedTried,
            ev1.clone(),
            author.clone(),
        )
        .with_scope("dict:common.txt:0..500,principal:admin"),
        3,
    )
    .await
    .unwrap();
    let pmap = load_prefix_damping_map(bb.as_ref()).await.unwrap();
    assert_eq!(r1.cell.zero_gain_streak, 1);
    assert!((r1.cell.effective_priority(&pmap) - 0.25).abs() < 1e-6);

    let ev2 = append_tool_result_event(&log, "bash_pty", "HTTP/1.1 401 Invalid credentials", false).await;
    let r2 = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:bruteforce",
            FrontierUpdateKind::ScopedTried,
            ev2.clone(),
            author.clone(),
        )
        .with_scope("dict:common.txt:500..1000,principal:admin"),
        3,
    )
    .await
    .unwrap();
    assert!(!r2.cell.circuit_broken);
    assert_eq!(r2.cell.zero_gain_streak, 2);
    assert!(
        matches!(
            r2.cell.state,
            FrontierCellState::ScopedTried {
                expandable: true,
                ref tried_scopes,
                attempts: 2,
                ..
            } if tried_scopes.len() == 2
        ),
        "failed baseline probes must remain ScopedTried(expandable=true), never HardClosed: {:?}",
        r2.cell.state
    );
    let eff_p = r2.cell.effective_priority(&pmap);
    assert!(
        (eff_p - 0.0625).abs() < 1e-6 && eff_p >= MIN_DECAYED_PRIORITY,
        "expected priority 0.0625 after 2 zero-gain strikes, got {eff_p}"
    );

    // Bounded-subset HardClosed attempt is structurally downgraded to ScopedTried(expandable=true).
    let ev_guard = append_tool_result_event(&log, "bash_pty", "HTTP/1.1 401 miss", false).await;
    let bounded_guard = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:pin",
            FrontierUpdateKind::HardClosed,
            ev_guard,
            author.clone(),
        )
        .with_scope("subset:0000..0999"),
        3,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            bounded_guard.cell.state,
            FrontierCellState::ScopedTried { expandable: true, .. }
        ),
        "bounded subset miss must NEVER seal as HardClosed: {:?}",
        bounded_guard.cell.state
    );

    // Next FrontierPump wave (even with concurrency=2) MUST prioritize GET /api/config (1.0)
    // and NOT dispatch decayed POST /login (0.0625) during Phase 1 breadth.
    let probe_llm = Arc::new(ScriptedProbeLlm::new(vec![json!({
        "outcome": "verified",
        "summary": "Exposed config endpoint inspected"
    })]));
    let pump = build_pump(
        Arc::clone(&probe_llm) as Arc<dyn LlmProvider>,
        "SHARED_STATIC_PREFIX",
        3,
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());
    let wave = pump
        .pump_wave(
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            &sid,
            &tctx,
            Some(2),
            Some(4),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(wave.phase, FrontierWavePhase::BreadthFirst);
    assert_eq!(wave.dispatched, 1);
    assert_eq!(wave.probe_reports[0].surface_key, "GET /api/config");

    // Verify M05 compaction digest folds zero-variance probes objectively without false tombstones.
    let mut msgs = vec![ChatMessage::user("Audit target")];
    for idx in 1..=5 {
        let cid = format!("c-bf-{idx}");
        msgs.push(ChatMessage::assistant_tool_calls(
            String::new(),
            vec![ToolCallSpec::new(
                ToolCallId::from_string(&cid),
                "bash_pty",
                json!({"command": format!("curl -s -X POST http://target/login -d 'u=admin&p=pass{idx}'")}),
            )],
        ));
        msgs.push(ChatMessage::tool_result(
            ToolCallId::from_string(&cid),
            "bash_pty",
            "HTTP/1.1 401 Unauthorized\nInvalid credentials",
        ));
    }
    let digest = build_compaction_digest(&msgs, 0, None, bb.as_ref()).await;
    assert!(
        digest.contains(
            "[ScopedTried ×2 on POST /login/auth:bruteforce | tried: dict:common.txt:0..500,principal:admin, dict:common.txt:500..1000,principal:admin | 0 variance -> priority decayed to 0.0625, deferred behind uncovered surfaces]"
        ),
        "M05 digest must emit objective folded ScopedTried record:\n{digest}"
    );
    assert!(
        digest.contains("[ScopedTried ×5 on http://target/login/probe"),
        "M05 digest must fold repeated zero-variance tool calls:\n{digest}"
    );
    assert!(
        !digest.contains("do not repeat") && !digest.contains("严禁再测") && !digest.contains("此处无漏洞"),
        "M05 digest must NEVER emit false tombstone assertions:\n{digest}"
    );

    // Differential oracle signal immediately clears zero_gain_streak back to 0 (priority 1.0).
    let ev_oracle = append_tool_result_event(
        &log,
        "bash_pty",
        "HTTP/1.1 401 Account locked after valid username match (timing +420ms)",
        false,
    )
    .await;
    let oracle_res = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:bruteforce",
            FrontierUpdateKind::ScopedTried,
            ev_oracle,
            author.clone(),
        )
        .with_scope("dict:users_probe,oracle:timing")
        .with_differential_signal(true),
        3,
    )
    .await
    .unwrap();
    assert_eq!(oracle_res.cell.zero_gain_streak, 0);
    assert!(
        (oracle_res.cell.effective_priority(&pmap) - 1.0).abs() < 1e-6,
        "differential oracle must restore priority to 1.0, got {}",
        oracle_res.cell.effective_priority(&pmap)
    );
}

/// Test 2 (续打去锚定测试):
/// Prior round leaves a decayed `POST /login` (`0.0625`) with unverified follow-up
/// hypothesis `"try larger wordlist"` while `POST /api/export` remains `Uncovered (1.0)`.
/// Verifies continuation handoff, `M04::before_model` projection, and `FrontierPump`
/// all prioritize `POST /api/export`, demote `"try larger wordlist"` to the `0.0625`
/// tail candidate, and keep `PrefixStabilityGuard` at 0 alerts.
#[tokio::test]
async fn continuation_deanchors_prior_hypothesis_and_preserves_prefix_stability() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    // Seed verified fact with spill pointer.
    let ev_fact = append_tool_result_event(&log, "bash_pty", "200 OK", false).await;
    bb.write(BlackboardEntry::new(
        "fact/app_routes",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        json!({
            "evidence_event_id": ev_fact,
            "summary": "Discovered /api/export route",
            "spill": ".qioqio/spills/routes.raw.log"
        }),
        author.clone(),
    ))
    .await
    .unwrap();

    // Seed POST /login (decayed 0.0625) and POST /api/export (Uncovered 1.0).
    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /login", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /api/export", "auth:unauth", 1.0, false, &author)
        .await
        .unwrap();

    for (idx, sc) in [
        (1, "dict:common.txt:0..500,principal:admin"),
        (2, "dict:common.txt:500..1000,principal:admin"),
    ] {
        let ev = append_tool_result_event(&log, "bash_pty", &format!("401 miss #{idx}"), false).await;
        FrontierMatrix::record_cell_result(
            bb.as_ref(),
            Some(log.as_ref()),
            FrontierCellUpdate::new(
                "POST /login",
                "auth:bruteforce",
                FrontierUpdateKind::ScopedTried,
                ev,
                author.clone(),
            )
            .with_scope(sc)
            .with_notes("Next-Step: continue trying larger wordlist on POST /login"),
            3,
        )
        .await
        .unwrap();
    }

    // Demote prior-round subjective hypothesis onto POST /login without boosting its priority.
    let (obj_text, extracted_hyps) = strip_subjective_directives(
        "Observed 401 on POST /login with common.txt\nNext-Step: try larger wordlist",
    );
    assert!(obj_text.contains("Observed 401"));
    assert!(!obj_text.contains("try larger wordlist"));
    assert_eq!(extracted_hyps.len(), 1);

    let login_cell = attach_pending_hypothesis(
        bb.as_ref(),
        "POST /login",
        "auth:bruteforce",
        "try larger wordlist",
        Some("dict:rockyou_top10k,principal:admin"),
        Some(1),
        &author,
    )
    .await
    .unwrap();
    let pmap = load_prefix_damping_map(bb.as_ref()).await.unwrap();
    assert!((login_cell.effective_priority(&pmap) - 0.0625).abs() < 1e-6);

    // 1. Objective continuation handoff snapshot places POST /api/export first & POST /login at tail.
    let snap = build_continuation_handoff(bb.as_ref()).await.unwrap();
    assert_eq!(snap.phase, FrontierWavePhase::BreadthFirst);
    assert_eq!(snap.priority_targets.len(), 1);
    assert_eq!(snap.priority_targets[0].surface_key, "POST /api/export");
    assert!((snap.priority_targets[0].effective_priority - 1.0).abs() < 1e-6);
    assert_eq!(snap.deferred_scoped_cells.len(), 1);
    assert_eq!(snap.deferred_scoped_cells[0].surface_key, "POST /login");
    assert!((snap.deferred_scoped_cells[0].effective_priority - 0.0625).abs() < 1e-6);
    assert_eq!(
        snap.deferred_scoped_cells[0].pending_hypotheses[0].hypothesis,
        "try larger wordlist"
    );

    let handoff_text = render_continuation_handoff_prompt(&snap);
    assert!(handoff_text.contains(".qioqio/spills/routes.raw.log"));
    let pos_export_handoff = handoff_text.find("POST /api/export").unwrap();
    let pos_hyp_handoff = handoff_text.find("try larger wordlist").unwrap();
    assert!(
        pos_export_handoff < pos_hyp_handoff,
        "uncovered POST /api/export must precede deferred hypothesis:\n{handoff_text}"
    );

    // 2. M04::before_model projection prioritizes POST /api/export and keeps PrefixValidator happy.
    let m04 = Arc::new(StateBlackboardPlugin::new(
        BlackboardPluginConfig {
            enable_frontier_matrix: true,
            ..BlackboardPluginConfig::default()
        },
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
    ));
    let mut reg = ToolRegistry::new();
    let pm = PluginManager::new(2);
    pm.mount(Arc::clone(&m04) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();
    let pctx = make_plugin_ctx(
        ws.path(),
        sid.clone(),
        Arc::clone(&session),
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        "cyber",
    );

    let static_prefix = "STABLE_STATIC_CONTINUATION_PREFIX";
    let validator = PrefixValidator::new();
    let mut turn1_msgs = vec![ChatMessage::user("Continue assessment on target")];
    let tools = reg.all_specs();
    let mut mask = None;
    {
        let mut mctx = ModelHookContext {
            role: "planner",
            step: 1,
            static_system_prefix: static_prefix,
            messages: &mut turn1_msgs,
            tools: &tools,
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
        };
        m04.before_model(&pctx, &mut mctx).await.unwrap();
    }
    let proj = &turn1_msgs.last().unwrap().content;
    assert!(
        proj.contains("[Frontier Status] 1 high-priority") && proj.contains("Priority next: POST /api/export"),
        "M04 status banner must prioritize uncovered POST /api/export:\n{proj}"
    );
    let working_slice = proj.split("[Working]").nth(1).unwrap_or(proj);
    let pos_export = working_slice.find("POST /api/export").unwrap();
    let pos_login = working_slice.find("POST /login").unwrap();
    assert!(
        pos_export < pos_login,
        "POST /api/export (1.0) must be ordered ahead of decayed POST /login (0.0625):\n{working_slice}"
    );
    assert!(
        working_slice.contains("prio=0.0625") && working_slice.contains("deferred_hypotheses=[try larger wordlist]"),
        "POST /login must show decayed 0.0625 priority and demoted tail hypothesis:\n{working_slice}"
    );
    assert!(
        !working_slice.contains("Next-Step:"),
        "subjective Next-Step directive must be stripped from decayed cell projection:\n{working_slice}"
    );

    // Validate KV-cache stability across turns with PrefixValidator + PrefixStabilityGuard.
    validator
        .validate(&LlmRequest {
            model: "mock-model".to_owned(),
            static_system_prefix: static_prefix.to_owned(),
            messages: turn1_msgs.clone(),
            tools: tools.clone(),
            visible_tool_mask: None,
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            cache_hint: None,
            timeout_ms: None,
        })
        .unwrap();

    let mut turn2_msgs = turn1_msgs;
    turn2_msgs.push(ChatMessage::assistant("Running pump_frontier_wave on uncovered surfaces."));
    turn2_msgs.push(ChatMessage::user("Next turn"));
    {
        let mut mctx = ModelHookContext {
            role: "planner",
            step: 2,
            static_system_prefix: static_prefix,
            messages: &mut turn2_msgs,
            tools: &tools,
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
        };
        m04.before_model(&pctx, &mut mctx).await.unwrap();
    }
    validator
        .validate(&LlmRequest {
            model: "mock-model".to_owned(),
            static_system_prefix: static_prefix.to_owned(),
            messages: turn2_msgs,
            tools,
            visible_tool_mask: None,
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            cache_hint: None,
            timeout_ms: None,
        })
        .unwrap();

    // 3. FrontierPump first wave on continuation dispatches POST /api/export with 0 prefix alerts.
    let probe_llm = Arc::new(ScriptedProbeLlm::new(vec![json!({
        "outcome": "hard_closed",
        "summary": "POST /api/export properly enforces auth"
    })]));
    let guarded_llm = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&probe_llm) as Arc<dyn LlmProvider>,
    ));
    let pump = build_pump(
        Arc::clone(&guarded_llm) as Arc<dyn LlmProvider>,
        static_prefix,
        3,
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());
    let wave = pump
        .pump_wave(
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            &sid,
            &tctx,
            Some(2),
            Some(4),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(wave.dispatched, 1);
    assert_eq!(wave.probe_reports[0].surface_key, "POST /api/export");
    assert_eq!(guarded_llm.epoch(), 0, "PrefixStabilityGuard must report 0 alerts");
}

/// Test 3 (二阶段真弱口令回捞兜底测试):
/// After all orthogonal `Uncovered` surfaces (`GET /api/config`) are finished without
/// achieving the target, `FrontierPump` automatically enters Phase 2 (`DeepeningRecall`),
/// recalls `POST /login`'s `ScopedTried(expandable=true)` slice, blocks any exact
/// duplicate scope replay (`dict:common.txt:0..500,principal:admin`), and succeeds on
/// an upgraded non-overlapping dictionary scope. Also verifies `M07::on_stop` convergence
/// when Phase 2 exhausts its expansion cap with zero new clues.
#[tokio::test]
async fn phase2_recalls_expandable_scoped_cell_and_blocks_duplicate_scope_replay() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /login", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /api/config", "access", 1.0, false, &author)
        .await
        .unwrap();

    // 2 baseline zero-gain probes on POST /login -> ScopedTried(expandable=true, prio=0.0625).
    let ev1 = append_tool_result_event(&log, "bash_pty", "401 miss batch 1", false).await;
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:bruteforce",
            FrontierUpdateKind::ScopedTried,
            ev1.clone(),
            author.clone(),
        )
        .with_scope("dict:common.txt:0..500,principal:admin"),
        3,
    )
    .await
    .unwrap();
    let ev2 = append_tool_result_event(&log, "bash_pty", "401 miss batch 2", false).await;
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /login",
            "auth:bruteforce",
            FrontierUpdateKind::ScopedTried,
            ev2,
            author.clone(),
        )
        .with_scope("dict:common.txt:500..1000,principal:admin"),
        3,
    )
    .await
    .unwrap();
    attach_pending_hypothesis(
        bb.as_ref(),
        "POST /login",
        "auth:bruteforce",
        "try extended wordlist",
        Some("dict:extended_top5k,principal:admin"),
        Some(1),
        &author,
    )
    .await
    .unwrap();

    // Clear remaining orthogonal surface GET /api/config without finding the flag.
    let ev_cfg = append_tool_result_event(&log, "bash_pty", "HTTP/1.1 404 Not Found", false).await;
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "GET /api/config",
            "access",
            FrontierUpdateKind::HardClosed,
            ev_cfg,
            author.clone(),
        ),
        3,
    )
    .await
    .unwrap();

    // Pre-probe hook detects exact duplicate scope_key and cites prior evidence_event_id.
    let dup_check = FrontierMatrix::check_scope_duplicate(
        bb.as_ref(),
        "POST /login",
        "auth:bruteforce",
        "dict:common.txt:0..500,principal:admin",
    )
    .await
    .unwrap();
    assert!(dup_check.is_duplicate);
    assert_eq!(dup_check.prior_evidence_event_id.as_deref(), Some(ev1.as_str()));

    // M07 blocks premature stop while Phase 2 expandable ScopedTried cell remains and goal is unmet.
    let m07 = DeterministicVerifierPlugin::new(DeterministicVerifierConfig {
        run_stop_without_writes: true,
        ..DeterministicVerifierConfig::default()
    })
    .with_options(
        DeterministicVerifierOptions::default()
            .with_enforce_frontier_completeness(true)
            .with_target_flags(1),
    );
    let pctx = make_plugin_ctx(
        ws.path(),
        sid.clone(),
        Arc::clone(&session),
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        "cyber",
    );
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: Some("Finished breadth sweep without flag.".to_owned()),
        last_head_event_id: log.head().await.unwrap(),
        work_dir: ws.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    let phase2_block = m07.on_stop(&pctx, &stop_ctx).await.unwrap();
    assert!(
        matches!(
            phase2_block,
            HookDecision::Retry { ref feedback } if feedback.contains("Phase 2 deepening") && feedback.contains("POST /login")
        ),
        "M07 must direct Phase 2 deepening before stopping: {phase2_block:?}"
    );

    // Phase 2 Wave A: probe tries to replay ALREADY-TESTED scope -> BLOCKED & cell restored!
    // Phase 2 Wave B: probe uses upgraded distinct scope -> VERIFIED!
    let probe_llm = Arc::new(ScriptedProbeLlm::new(vec![
        json!({
            "outcome": "scoped_tried",
            "scope": "dict:common.txt:0..500,principal:admin",
            "summary": "accidentally replayed old dict"
        }),
        json!({
            "outcome": "verified",
            "scope": "dict:extended_top5k,principal:admin",
            "summary": "Weak credential recovered via extended wordlist",
            "new_facts": [{
                "key": "auth/admin_login",
                "target": "POST /login",
                "value": {"user": "admin", "status": "verified"}
            }]
        }),
    ]));
    let pump = build_pump(
        Arc::clone(&probe_llm) as Arc<dyn LlmProvider>,
        "SHARED_PHASE2_PREFIX",
        3,
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());

    let wave_dup = pump
        .pump_wave(
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            &sid,
            &tctx,
            Some(2),
            Some(4),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(wave_dup.phase, FrontierWavePhase::DeepeningRecall);
    assert_eq!(wave_dup.dispatched, 1);
    assert_eq!(wave_dup.probe_reports[0].surface_key, "POST /login");
    assert_eq!(wave_dup.duplicate_scopes_blocked, 1);
    assert_eq!(wave_dup.covered_delta, 0);
    assert!(wave_dup.probe_reports[0].rejected_duplicate_scope);
    assert!(
        wave_dup.probe_reports[0]
            .duplicate_scope_advisory
            .as_deref()
            .is_some_and(|a| a.contains(&ev1)),
        "duplicate advisory must include prior evidence_event_id: {:?}",
        wave_dup.probe_reports[0].duplicate_scope_advisory
    );
    // Verify the probe slice prompt received Phase 2 context + already_tried_scopes + pending_hypotheses.
    let first_prompt = probe_llm.seen_requests.lock().unwrap()[0].messages[0]
        .content
        .clone();
    assert!(first_prompt.contains("wave_phase: deepening_recall"));
    assert!(first_prompt.contains("dict:common.txt:0..500,principal:admin"));
    assert!(first_prompt.contains("try extended wordlist"));

    // Next Phase 2 wave recalls POST /login again (was restored to ScopedTried, NOT stuck InProgress).
    let wave_ok = pump
        .pump_wave(
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            &sid,
            &tctx,
            Some(2),
            Some(4),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(wave_ok.phase, FrontierWavePhase::DeepeningRecall);
    assert_eq!(wave_ok.dispatched, 1);
    assert_eq!(wave_ok.covered_delta, 1);
    assert!(matches!(
        wave_ok.probe_reports[0].new_state,
        FrontierCellState::Verified { .. }
    ));

    // Verify M07 convergence when a Phase 2 cell exhausts its expansion cap with 0 new clues.
    let bb2 = Arc::new(InMemoryBlackboardStore::new());
    FrontierMatrix::upsert_cell(bb2.as_ref(), "POST /deadend", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    for step in 1..=3 {
        let ev = append_tool_result_event(&log, "bash_pty", &format!("401 miss #{step}"), false).await;
        FrontierMatrix::record_cell_result(
            bb2.as_ref(),
            Some(log.as_ref()),
            FrontierCellUpdate::new(
                "POST /deadend",
                "auth:bruteforce",
                FrontierUpdateKind::ScopedTried,
                ev,
                author.clone(),
            )
            .with_scope(format!("dict:batch_{step}")),
            3,
        )
        .await
        .unwrap();
    }
    let pctx2 = make_plugin_ctx(
        ws.path(),
        sid,
        session,
        log,
        bb2,
        "cyber",
    );
    assert_eq!(
        m07.on_stop(&pctx2, &stop_ctx).await.unwrap(),
        HookDecision::Continue,
        "M07 must allow clean convergence once Phase 2 expansion cap is exhausted with zero clues"
    );
}

/// Test 4 (新线索即时唤醒测试):
/// While `POST /login` is in `0.0625` decayed state (and `GET /api/other` is `Uncovered 1.0`),
/// writing a related `Verified Fact` to `M04` immediately flips `POST /login` to
/// high-priority `ReopenCandidate` (`> 1.0`) and jumps it to the head of the queue.
#[tokio::test]
async fn new_verified_fact_immediately_reopens_decayed_cell_to_head_of_queue() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /login", "auth:bruteforce", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /api/other", "access", 1.0, false, &author)
        .await
        .unwrap();

    // Decay POST /login to 0.0625 via 2 zero-gain probes.
    for (idx, sc) in [
        (1, "dict:common.txt:0..500,principal:admin"),
        (2, "dict:common.txt:500..1000,principal:admin"),
    ] {
        let ev = append_tool_result_event(&log, "bash_pty", &format!("401 miss #{idx}"), false).await;
        FrontierMatrix::record_cell_result(
            bb.as_ref(),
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
    let pmap = load_prefix_damping_map(bb.as_ref()).await.unwrap();
    let decayed = FrontierMatrix::get_cell(bb.as_ref(), "POST /login", "auth:bruteforce")
        .await
        .unwrap()
        .unwrap();
    assert!((decayed.effective_priority(&pmap) - 0.0625).abs() < 1e-6);

    // Write related Verified Fact through M04's `bb_record_fact` hook.
    let m04 = Arc::new(
        StateBlackboardPlugin::new(
            BlackboardPluginConfig {
                enable_frontier_matrix: true,
                ..BlackboardPluginConfig::default()
            },
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        )
        .with_ledger_options(BlackboardLedgerOptions::default().with_expose_ledger_tools(true)),
    );
    let pctx = make_plugin_ctx(
        ws.path(),
        sid.clone(),
        session,
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        "cyber",
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());
    let fact_ev = append_tool_result_event(&log, "bash_pty", "leaked password policy: corp2026!", false).await;
    let fact_out = m04
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-fact-reopen"),
                "bb_record_fact",
                json!({
                    "key": "auth/leaked_password_hint",
                    "target": "POST /login",
                    "value": { "hint": "corp2026!" },
                    "evidence_event_id": fact_ev
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unused")) })),
        )
        .await
        .unwrap();
    assert!(!fact_out.is_error, "bb_record_fact failed: {}", fact_out.content);

    // POST /login MUST immediately flip to ReopenCandidate with zero_gain_streak=0 and priority > 1.0!
    let reopened = FrontierMatrix::get_cell(bb.as_ref(), "POST /login", "auth:bruteforce")
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(reopened.state, FrontierCellState::ReopenCandidate { .. }),
        "expected ReopenCandidate after Verified Fact, got {:?}",
        reopened.state
    );
    assert_eq!(reopened.zero_gain_streak, 0);
    assert!(
        reopened.effective_priority(&pmap) > 1.0,
        "reopened cell must have > 1.0 priority to jump ahead of Uncovered (1.0), got {}",
        reopened.effective_priority(&pmap)
    );

    // FrontierPump with concurrency=1 pops POST /login FIRST ahead of GET /api/other (1.0).
    let probe_llm = Arc::new(ScriptedProbeLlm::new(vec![json!({
        "outcome": "verified",
        "scope": "targeted:corp2026_mutations",
        "summary": "Login cracked immediately using leaked password hint"
    })]));
    let pump = build_pump(
        Arc::clone(&probe_llm) as Arc<dyn LlmProvider>,
        "SHARED_REOPEN_PREFIX",
        3,
    );
    let wave = pump
        .pump_wave(
            Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            &sid,
            &tctx,
            Some(1),
            Some(4),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(wave.dispatched, 1);
    assert_eq!(wave.probe_reports[0].surface_key, "POST /login");
    assert!(matches!(
        wave.probe_reports[0].new_state,
        FrontierCellState::Verified { .. }
    ));
}
