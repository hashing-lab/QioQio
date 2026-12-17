use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, AgentTask, BudgetLimits, CoreResult, DefaultSessionState,
    ExecutionContext,
    ExecutorKind, FinishReason, HarnessEngine, HarnessPlugin, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, ModelHookContext, PluginContext,
    PluginManager, Role, SessionId, SessionState, TokenUsage, Tool, ToolCallId, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m13_output_compressor::{
    HostRtkBridge, OutputCompressorConfig, OutputCompressorPlugin, RtkBridge, RtkRewriteRequest,
    SlotClockConfig,
};
use qioqio_plugins::{
    DEFAULT_SESSION_SPILLS_QUOTA_BYTES, DEFAULT_TOTAL_QUOTA_BYTES, StorageQuotaConfig,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct FailingRtkBridge;

#[async_trait]
impl RtkBridge for FailingRtkBridge {
    async fn compress(&self, _req: &RtkRewriteRequest) -> Option<String> {
        None
    }
}

struct MockRtkBridge;

#[async_trait]
impl RtkBridge for MockRtkBridge {
    async fn compress(&self, req: &RtkRewriteRequest) -> Option<String> {
        Some(format!(
            "[rtk-mock] compressed {} bytes (exit={:?})",
            req.raw_output.len(),
            req.exit_code
        ))
    }
}

fn make_ctx(dir: &std::path::Path) -> (PluginContext, ToolContext) {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-m13"),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let aid = AgentId::from_string("worker");
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(pctx.session_id.clone(), aid, dir.to_path_buf());
    (pctx, tctx)
}

#[tokio::test]
async fn m13_dehydrates_cargo_and_spills_raw_log_with_exit_fidelity() {
    let dir = TempDir::new().unwrap();
    let (pctx, tctx) = make_ctx(dir.path());
    let plugin = OutputCompressorPlugin::new(
        OutputCompressorConfig::default()
            .with_min_compress_bytes(64)
            .with_min_spill_bytes(128),
    );

    // 1. All-green cargo test -> 1-line summary + spill pointer
    let mut raw_ok = String::new();
    for i in 0..30 {
        raw_ok.push_str(&format!("   Compiling crate_{i} v0.1.0\n"));
    }
    raw_ok.push_str("test result: ok. 14 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n");

    let out_ok = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("call-cargo-ok"),
                "bash_pty",
                json!({"command": "cargo test -p qioqio-plugins"}),
            ),
            ToolCallNext::new(move |_| {
                let raw = raw_ok.clone();
                Box::pin(async move {
                    Ok(ToolOutput::ok(raw).with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();

    assert!(!out_ok.is_error);
    assert_eq!(out_ok.metadata.get("exit_code"), Some(&json!(0)));
    assert!(out_ok.content.contains("14 passed, 0 failed"));
    assert!(out_ok.content.contains(".qioqio/spills/call-cargo-ok.raw.log"));
    let spill_file = dir.path().join(".qioqio/spills/call-cargo-ok.raw.log");
    let expected_abs = spill_file.to_string_lossy().replace('\\', "/");
    assert!(
        out_ok.content.contains(&expected_abs),
        "spill pointer must emit absolute path so reads work after cd: {}",
        out_ok.content
    );
    assert_eq!(out_ok.metadata.get("m13_spill_abs_path"), Some(&json!(expected_abs)));
    assert!(spill_file.is_file());
    assert!(std::fs::read_to_string(&spill_file)
        .unwrap()
        .contains("Compiling crate_29"));

    // 2. Failing forge test -> failure stack retained + is_error & exit_code preserved
    let raw_fail = "Compiling contracts...\n[PASS] testA()\n[PASS] testB()\n[FAIL. Reason: arithmetic underflow] testExploit()\nTraces:\n  [1234] Vault::withdraw() -> [Revert] underflow\n";
    let out_fail = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("call-forge-fail"),
                "bash_pty",
                json!({"command": "forge test --match-test test_poc_"}),
            ),
            ToolCallNext::new(move |_| {
                Box::pin(async move {
                    Ok(ToolOutput::err(raw_fail).with_metadata("exit_code", json!(1)))
                })
            }),
        )
        .await
        .unwrap();

    assert!(out_fail.is_error);
    assert_eq!(out_fail.metadata.get("exit_code"), Some(&json!(1)));
    assert!(out_fail.content.contains("testExploit"));
    assert!(out_fail.content.contains("underflow"));
    assert!(!out_fail.content.contains("[PASS] testA()"));
}

#[tokio::test]
async fn m13_rtk_bridge_uses_mock_and_falls_back_on_missing_binary() {
    let dir = TempDir::new().unwrap();
    let (pctx, tctx) = make_ctx(dir.path());

    let with_mock = OutputCompressorPlugin::default().with_rtk_bridge(Arc::new(MockRtkBridge));
    let long_out = "line\n".repeat(60);
    let mock_res = with_mock
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-rtk-1"),
                "bash_pty",
                json!({"command": "ls -la"}),
            ),
            ToolCallNext::new({
                let long_out = long_out.clone();
                move |_| {
                    let out = long_out.clone();
                    Box::pin(async move { Ok(ToolOutput::ok(out).with_metadata("exit_code", json!(0))) })
                }
            }),
        )
        .await
        .unwrap();
    assert!(mock_res.content.contains("[rtk-mock]"));

    // Missing binary falls back automatically to built-in dehydrator
    let host_missing = HostRtkBridge::new().with_binary("/nonexistent/rtk-missing-bin");
    let with_missing =
        OutputCompressorPlugin::default().with_rtk_bridge(Arc::new(host_missing));
    let fb_res = with_missing
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-rtk-2"),
                "bash_pty",
                json!({"command": "pytest -q"}),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async move {
                    Ok(ToolOutput::ok(format!("{}\n5 passed in 0.12s\n", "collecting ...\n".repeat(20)))
                        .with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();
    assert!(fb_res.content.contains("5 passed in 0.12s"));

    // Failing trait impl falls back automatically
    let with_fail_trait =
        OutputCompressorPlugin::default().with_rtk_bridge(Arc::new(FailingRtkBridge));
    let fb2 = with_fail_trait
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-rtk-3"),
                "bash_pty",
                json!({"command": "docker ps"}),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async move {
                    Ok(ToolOutput::ok(format!(
                        "{}CONTAINER ID  IMAGE\nabc123        app:latest\n",
                        "step CACHED\n".repeat(20)
                    ))
                    .with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();
    assert!(fb2.content.contains("docker: ok"));
}

#[tokio::test]
async fn m13_structural_fingerprint_dedup_folds_identical_repeated_outputs() {
    let dir = TempDir::new().unwrap();
    let (pctx, tctx) = make_ctx(dir.path());
    let plugin = OutputCompressorPlugin::default();

    let call1 = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("fp-1"),
                "bash_pty",
                json!({"command": "cargo check"}),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async {
                    Ok(ToolOutput::ok("2026-11-28T10:00:00Z Finished dev in 0.15s")
                        .with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();
    assert!(!call1.content.contains("[Δ = 0]"));

    let call2 = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("fp-2"),
                "bash_pty",
                json!({"command": "cargo check"}),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async {
                    Ok(ToolOutput::ok("2026-11-28T10:01:22Z Finished dev in 0.99s")
                        .with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();
    assert!(call2.content.contains("[Δ = 0]"));
    assert_eq!(call2.metadata.get("m13_dedup"), Some(&json!(true)));
}

#[tokio::test]
async fn m13_slot_clock_salvage_mode_and_terse_worker_preserve_prefix_stability() {
    let dir = TempDir::new().unwrap();
    let elapsed = Arc::new(AtomicUsize::new(120));
    let elapsed_clone = Arc::clone(&elapsed);

    let plugin = Arc::new(
        OutputCompressorPlugin::new(OutputCompressorConfig::default().with_terse_worker_mode(true))
            .with_slot_clock(
                SlotClockConfig::default()
                    .with_total_budget_secs(600)
                    .with_salvage_threshold_pct(20)
                    .with_elapsed_fn(Arc::new(move || elapsed_clone.load(Ordering::SeqCst) as u64)),
            ),
    );

    struct DummyTool;
    #[async_trait]
    impl Tool for DummyTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("echo_tool", "echo", BTreeMap::new())
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok("ok"))
        }
    }

    struct CaptureLlm {
        requests: Arc<Mutex<Vec<LlmRequest>>>,
        responses: Mutex<VecDeque<LlmResponse>>,
        elapsed_ref: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl LlmProvider for CaptureLlm {
        fn provider_id(&self) -> &str {
            "m13-capture"
        }
        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.requests.lock().unwrap().push(request.clone());
            // Advance clock into < 20% remaining (510s / 600s -> 15% remaining) before turn 2
            self.elapsed_ref.store(510, Ordering::SeqCst);
            Ok(self.responses.lock().unwrap().pop_front().unwrap())
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let inner_llm = Arc::new(CaptureLlm {
        requests: Arc::clone(&captured),
        responses: Mutex::new(VecDeque::from([
            LlmResponse {
                model: "m".to_owned(),
                content: "step 1".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("t1"),
                    "echo_tool",
                    json!({}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "done".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ])),
        elapsed_ref: Arc::clone(&elapsed),
    });

    let guarded = Arc::new(PrefixStabilityGuard::new(inner_llm));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(DummyTool)).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        guarded,
        pm,
        Arc::new(std::sync::RwLock::new(reg)),
    );

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let outcome = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "run".to_owned(),
                role: "worker".to_owned(),
                static_system_prefix: "FROZEN_SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = captured.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].static_system_prefix, "FROZEN_SYS");
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());

    let turn1_tail = reqs[0]
        .messages
        .iter()
        .rfind(|m| m.role == Role::User)
        .unwrap();
    assert!(turn1_tail.content.contains("[Clock: elapsed 2m/10m · remaining 8m]"));
    assert!(turn1_tail.content.contains("[Terse Worker Mode]"));
    assert!(!turn1_tail.content.contains("[SALVAGE_MODE]"));

    let turn2_tail = reqs[1]
        .messages
        .iter()
        .rfind(|m| m.role == Role::User)
        .unwrap();
    assert!(turn2_tail.content.contains("[Clock: elapsed 8m30s/10m · remaining 1m30s]"));
    assert!(turn2_tail.content.contains("[SALVAGE_MODE]"));

    // Sanity check direct before_model works too
    let (pctx, _) = make_ctx(dir.path());
    let mut msgs = Vec::new();
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "FROZEN",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    OutputCompressorPlugin::default()
        .before_model(&pctx, &mut mctx)
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
}

#[tokio::test]
async fn m13_default_min_spill_bytes_is_4096_and_enforces_storage_quota_on_before_agent() {
    let def = OutputCompressorConfig::default();
    assert_eq!(def.min_spill_bytes, 4096);
    assert_eq!(def.storage_quota.total_quota_bytes, DEFAULT_TOTAL_QUOTA_BYTES);
    assert_eq!(
        def.storage_quota.session_spills_quota_bytes,
        DEFAULT_SESSION_SPILLS_QUOTA_BYTES
    );

    let dir = TempDir::new().unwrap();
    let qroot = dir.path().join(".qioqio");
    std::fs::create_dir_all(qroot.join("sessions/sess-m13")).unwrap();
    std::fs::write(qroot.join("sessions/sess-m13/events.jsonl"), vec![b'a'; 100]).unwrap();
    for i in 1..=5u64 {
        let p = qroot.join(format!("spills/old-{i}.raw.log"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![b'z'; 100]).unwrap();
        let ts = std::time::UNIX_EPOCH + std::time::Duration::from_secs(i * 10);
        std::fs::File::open(&p).unwrap().set_modified(ts).unwrap();
    }

    let quota = StorageQuotaConfig {
        total_quota_bytes: 450,
        session_spills_quota_bytes: 10_000,
        eviction_numerator: 1,
        eviction_denominator: 5,
    };
    let plugin = OutputCompressorPlugin::new(def.with_storage_quota(quota));
    let (pctx, _) = make_ctx(dir.path());
    let mut start = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(qroot.join("sessions/sess-m13/events.jsonl").is_file());
    assert!(!qroot.join("spills/old-1.raw.log").exists());
    assert!(qroot.join("spills/old-5.raw.log").is_file());
}

#[tokio::test]
async fn m13_lossless_valve_passthrough_and_200kb_minified_js_unified_spill() {
    use qioqio_core::BlackboardQuery;
    use qioqio_plugins::m05_context_hygiene::parse_spill_refs;

    let dir = TempDir::new().unwrap();
    let (pctx, tctx) = make_ctx(dir.path());
    let plugin = OutputCompressorPlugin::new(OutputCompressorConfig::lossless_valve());

    // 1. <= 16KB HTML containing comments, hidden input, and inline script passes through
    //    100% byte-identical with ZERO blind writes to Blackboard/FrontierMatrix.
    let small_html = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/html; charset=UTF-8\r\n",
        "Set-Cookie: session=raw_token_123; HttpOnly\r\n\r\n",
        "<!DOCTYPE html><html><body>\n",
        "<!-- debug note: /internal/backup.bak -->\n",
        "<form method=\"POST\" action=\"login.php\">\n",
        "  <input type=\"hidden\" name=\"csrf\" value=\"tok_xyz\">\n",
        "  <input name=\"username\">\n",
        "</form>\n",
        "<script>fetch('/api/v1/secret');</script>\n",
        "</body></html>\n"
    );
    assert!(small_html.len() < 16_384);

    let out_small = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("valve-small-html"),
                "bash_pty",
                json!({"command": "curl -s -i http://10.0.189.8/"}),
            ),
            ToolCallNext::new({
                let raw = small_html.to_owned();
                move |_| {
                    let s = raw.clone();
                    Box::pin(async move { Ok(ToolOutput::ok(s).with_metadata("exit_code", json!(0))) })
                }
            }),
        )
        .await
        .unwrap();

    assert_eq!(
        out_small.content, small_html,
        "<=16KB printable HTML must pass through 100% byte-identical"
    );
    assert!(out_small.offloaded_path.is_none());
    assert!(!out_small.metadata.contains_key("m13_compressed"));
    let bb_entries = pctx
        .blackboard
        .list(BlackboardQuery {
            top_k: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        bb_entries.is_empty(),
        "lossless valve must never blind-scrape stdout into FrontierMatrix: {bb_entries:?}"
    );

    // 2. 200KB single-line minified JS automatically spills losslessly and emits unified `[Spill: ...]`
    //    marker cleanly parseable by M05 `parse_spill_refs`.
    let minified_js = format!(
        "var app={{api:\"/api/v1/export\",admin:\"/admin/console\"}};{};console.log('end');",
        "a=1;b=2;c=3;".repeat(17_000)
    );
    assert!(minified_js.len() > 200_000);

    let out_js = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("valve-min-js"),
                "bash_pty",
                json!({"command": "curl -s http://10.0.189.8/app.min.js"}),
            ),
            ToolCallNext::new({
                let raw = minified_js.clone();
                move |_| {
                    let s = raw.clone();
                    Box::pin(async move { Ok(ToolOutput::ok(s).with_metadata("exit_code", json!(0))) })
                }
            }),
        )
        .await
        .unwrap();

    let spill_path = out_js
        .offloaded_path
        .clone()
        .expect("200KB minified JS must spill to disk");
    assert!(spill_path.is_file());
    assert_eq!(
        std::fs::read_to_string(&spill_path).unwrap(),
        minified_js,
        "spill file must retain 100% raw bytes losslessly"
    );
    assert!(
        out_js.content.len() < 4096,
        "preview returned to LLM must stay compact, got {} bytes",
        out_js.content.len()
    );
    let parsed = parse_spill_refs(&out_js.content);
    assert_eq!(
        parsed.len(),
        1,
        "M05 must parse unified [Spill: ...] marker from M13 output:\n{}",
        out_js.content
    );
    let expected_abs = spill_path.to_string_lossy().replace('\\', "/");
    assert_eq!(parsed[0].path, expected_abs);
    assert!(
        parsed[0].detail.contains("api-path literals") || parsed[0].detail.contains("minified"),
        "spill hint should describe minified/api structure: {:?}",
        parsed[0]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn m13_before_model_pushes_background_jobs_at_tail_without_mutating_prefix() {
    let dir = TempDir::new().unwrap();
    let mux = Arc::new(
        qioqio_tools::MuxSessionManager::new(qioqio_tools::MuxConfig::default(), dir.path())
            .unwrap(),
    );
    let detach_cfg = qioqio_tools::AutoDetachConfig {
        sync_detach_ms: 150,
        max_background_jobs: 4,
        background_job_max_wall_secs: 60,
    };
    let res = mux
        .run_or_detach_bash(
            "echo M13_BG_STARTED; sleep 2",
            dir.path(),
            &BTreeMap::new(),
            10_000,
            8_192,
            true,
            detach_cfg,
            None,
        )
        .await
        .unwrap();
    let sid = match res {
        qioqio_tools::BashRunOrDetach::Detached { session_id, .. } => session_id,
        other => panic!("expected Detached, got {other:?}"),
    };

    let plugin = OutputCompressorPlugin::default().with_mux_manager(Arc::clone(&mux));
    let (pctx, _) = make_ctx(dir.path());
    let mut msgs = Vec::new();
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 1,
        static_system_prefix: "FROZEN_PREFIX",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(
        msgs[0].content.contains("[Background Jobs]") && msgs[0].content.contains(&sid),
        "tail message should include [Background Jobs] for {sid}, got:\n{}",
        msgs[0].content
    );
    mux.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn m13_spills_under_workspace_root_survive_ephemeral_worker_scratch_cleanup() {
    let ws = TempDir::new().unwrap();
    let scratch = ws.path().join(".qioqio/worker_scratch/lane-slot-1");
    std::fs::create_dir_all(&scratch).unwrap();

    let (mut pctx, mut tctx) = make_ctx(ws.path());
    pctx.work_dir = scratch.clone();
    tctx.work_dir = scratch.clone();

    // 1. Dehydration spill mode
    let dehydrated_plugin = OutputCompressorPlugin::new(
        OutputCompressorConfig::default()
            .with_min_compress_bytes(64)
            .with_min_spill_bytes(128),
    );
    let raw_dehydrated = format!(
        "{}test result: ok. 7 passed; 0 failed\n",
        "   Compiling dep v0.1.0\n".repeat(25)
    );
    let out1 = dehydrated_plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("worker-spill-dehyd"),
                "bash_pty",
                json!({"command": "cargo test"}),
            ),
            ToolCallNext::new(move |_| {
                let raw = raw_dehydrated.clone();
                Box::pin(async move {
                    Ok(ToolOutput::ok(raw).with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();

    // 2. Lossless valve spill mode
    let valve_plugin = OutputCompressorPlugin::new(
        OutputCompressorConfig::default()
            .with_lossless_valve_mode(true)
            .with_min_spill_bytes(128),
    );
    let raw_valve = "line payload for valve persistence check\n".repeat(30);
    let out2 = valve_plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("worker-spill-valve"),
                "bash_pty",
                json!({"command": "cat dump.txt"}),
            ),
            ToolCallNext::new(move |_| {
                let raw = raw_valve.clone();
                Box::pin(async move {
                    Ok(ToolOutput::ok(raw).with_metadata("exit_code", json!(0)))
                })
            }),
        )
        .await
        .unwrap();

    // Simulate worker completion cleanup removing the ephemeral scratch directory.
    std::fs::remove_dir_all(&scratch).unwrap();
    assert!(!scratch.exists());

    let p1 = out1.offloaded_path.expect("dehydrated offloaded_path");
    let p2 = out2.offloaded_path.expect("valve offloaded_path");
    assert!(p1.starts_with(ws.path().join(".qioqio/spills")), "p1={p1:?}");
    assert!(p2.starts_with(ws.path().join(".qioqio/spills")), "p2={p2:?}");
    assert!(p1.is_file(), "dehydrated spill must survive scratch cleanup: {p1:?}");
    assert!(p2.is_file(), "valve spill must survive scratch cleanup: {p2:?}");
}
