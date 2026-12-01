use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore,
    CoreError, CoreResult, EventPayload, ExecutionContext, ExecutorKind, ExecutorRegistry,
    FinishReason, HarnessEngine, HarnessPlugin, HookDecision, InMemoryBlackboardStore,
    LlmProvider, LlmResponse, PluginManager, StopContext, TokenUsage, Tool, ToolCallId,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_llm::{
    FailoverConfig, FailoverProviderPool, MockLlmProvider, PrefixStabilityGuard, RateLimitTracker,
};
use qioqio_plugins::{
    CleanCriticConfig, CleanCriticPlugin, DeterministicVerifierConfig,
    DeterministicVerifierPlugin, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    NativeSubagentRuntime, OrchestratorRuntimeOptions, ProgressiveSkillsPlugin,
    RosterExecutionRequest, SafetyGuardConfig, SafetyGuardOptions, SafetyGuardPlugin,
    TeamRosterPreset,
};
use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetProxyConfig,
    ScopedNetworkPolicy,
};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, MuxConfig, MuxSessionManager, ReadTool, SpawnSubagentTool,
    SubagentOutcome, compute_line_hash, register_atomic_tools, register_session_tools,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::common::{
    MockAcpDelegate, ScriptedLlm, b64, base_llm_request, make_agent_task, make_exec_ctx,
    make_plugin_ctx, pctx_from_exec, send_proxy_request, split_http_response,
    spawn_toggleable_http_server, wait_for_pane_contains,
};

struct MockCargoTestTool;

#[async_trait]
impl Tool for MockCargoTestTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("bash_pty", "Mock bash_pty", BTreeMap::new())
    }
    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::err("test unit_a ... FAILED\n1 failed")
            .with_metadata("exit_code", json!(1)))
    }
}

struct GatedWorkerExec {
    id: String,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    output: String,
}

#[async_trait]
impl AgentExecutor for GatedWorkerExec {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }
    fn capabilities(&self) -> &AgentCapabilities {
        static CAPS: std::sync::OnceLock<AgentCapabilities> = std::sync::OnceLock::new();
        CAPS.get_or_init(|| AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: Vec::new(),
            supported_roles: vec!["planner".to_owned(), "hunter".to_owned()],
        })
    }
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(25)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: self.output.clone(),
            steps: 1,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: true,
            termination: qioqio_core::RunTermination::Completed,
        })
    }
    async fn cancel(&self, _task_id: &qioqio_core::TaskId) -> CoreResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn t3_01_f1_f2_proxy_denial_and_circuit_breaker_with_m10_sandbox_run() {
    let return_502 = Arc::new(AtomicBool::new(true));
    let (srv_addr, _, _) = spawn_toggleable_http_server(return_502).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_circuit_breaker(2, 250),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    // Domain denial carries HARNESS_POLICY_BLOCK_PREFIX
    let deny = send_proxy_request(
        proxy.port(),
        &format!("CONNECT forbidden.invalid:443 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
    )
    .await;
    let (head, body) = split_http_response(&deny);
    assert!(head.starts_with("HTTP/1.1 403"));
    assert!(body.starts_with(HARNESS_POLICY_BLOCK_PREFIX));

    // Circuit breaker opens after 2x 502
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    let cb = send_proxy_request(proxy.port(), &req).await;
    assert!(cb.starts_with("HTTP/1.1 503"));
    assert!(cb.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));

    // M10 inside same sandbox run also emits HARNESS_POLICY_BLOCK_PREFIX
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join(".env"), "KEY=secret\n").unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(ws.path(), bb);
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = PluginManager::new(1);
    pm.mount(Arc::new(SafetyGuardPlugin::default()), &mut reg)
        .unwrap();
    let err = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ".env"})),
            |_| Box::pin(async { Ok(ToolOutput::ok("leak")) }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn t3_02_f1_f8_m10_aiignore_and_protect_tests_emit_policy_block_at_offset_0() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("tests")).unwrap();
    fs::write(ws.path().join(".aiignore"), "secret.txt\n").unwrap();
    fs::write(ws.path().join("secret.txt"), "TOP_SECRET").unwrap();
    fs::write(
        ws.path().join("tests/u_test.rs"),
        "#[test]\nfn ok() {\n    assert_eq!(1, 1);\n}\n",
    )
    .unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(ws.path(), bb);
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = PluginManager::new(1);
    pm.mount(Arc::new(SafetyGuardPlugin::default()), &mut reg)
        .unwrap();

    let e1 = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "secret.txt"})),
            |_| Box::pin(async { Ok(ToolOutput::ok("TOP_SECRET")) }),
        )
        .await
        .unwrap_err();
    match e1 {
        CoreError::SafetyViolation(msg) => {
            assert_eq!(msg.find(HARNESS_POLICY_BLOCK_PREFIX), Some(0));
            assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE));
        }
        other => panic!("expected SafetyViolation, got {other:?}"),
    }

    let e2 = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("tamper"),
                "write",
                json!({"path": "tests/u_test.rs", "content": "#[test]\nfn ok() {}\n"}),
            ),
            |_| Box::pin(async { Ok(ToolOutput::ok("written")) }),
        )
        .await
        .unwrap_err();
    match e2 {
        CoreError::HookBlocked { reason, .. } => {
            assert_eq!(reason.find(HARNESS_POLICY_BLOCK_PREFIX), Some(0));
            assert!(reason.contains(HARNESS_POLICY_BLOCK_NOTE));
        }
        other => panic!("expected HookBlocked, got {other:?}"),
    }
}

#[tokio::test]
async fn t3_03_f2_f4_mux_session_inherits_proxy_env_injects_header_and_blocks_out_of_scope() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, _, captured) = spawn_toggleable_http_server(flag).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_session_header("mux-sess-99"),
    )
    .await
    .unwrap();

    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("netmux", "sh", ws.path(), &proxy.env_vars())
        .await
        .unwrap();

    let py_script = format!(
        "import urllib.request, urllib.error\nprint('OK:', urllib.request.urlopen('http://127.0.0.1:{}/ok', timeout=5).status)\ntry:\n    urllib.request.urlopen('http://evil.invalid/steal', timeout=5)\nexcept urllib.error.HTTPError as e:\n    print('BLOCKED:', e.code, e.read().decode())\nprint('DONE_PROBE')\n",
        srv_addr.port()
    );
    fs::write(ws.path().join("probe.py"), py_script).unwrap();
    mgr.send_keys("netmux", "python3 probe.py", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "netmux", "DONE_PROBE", Duration::from_secs(5)).await;
    assert!(pane.contains("OK: 200"), "pane:\n{pane}");
    assert!(
        pane.contains("BLOCKED: 403") && pane.contains(HARNESS_POLICY_BLOCK_PREFIX),
        "pane:\n{pane}"
    );
    let raw = captured.lock().unwrap()[0].clone();
    assert!(raw.contains("X-Harness-Session: mux-sess-99\r\n"));
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t3_04_f3_f12_failover_429_burst_triggers_m11_auto_serialization() {
    let primary = Arc::new(MockLlmProvider::new("p1"));
    let backup = Arc::new(MockLlmProvider::new("p2"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "pool-t3",
        vec![primary.clone(), backup.clone()],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));

    primary.push_rate_limit("429");
    backup.push_rate_limit("429");
    let _ = pool.complete(base_llm_request("m")).await.unwrap_err();
    assert!(tracker.consecutive_429() >= 1);

    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(GatedWorkerExec {
        id: "w".to_owned(),
        active,
        peak: Arc::clone(&peak),
        output: "Plan/Audit OK".to_owned(),
    }))
    .unwrap();

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        reg,
        Some(bb),
    )
    .with_rate_limit_tracker(tracker);
    let res = plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::AuditWolfpack,
                goal: "Audit under 429".to_owned(),
                target_files: vec!["Vault.sol".to_owned()],
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: None,
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(res.serialized_due_to_429);
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn t3_05_f4_f7_m02_interactive_rule_and_mux_session_tool_across_turns() {
    let ws = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), bb);
    let mux = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );

    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    register_session_tools(&mut reg, Arc::clone(&mux), None).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(ProgressiveSkillsPlugin::default()), &mut reg)
        .unwrap();

    let scripted = Arc::new(ScriptedLlm::new(vec![
        LlmResponse {
            model: "m".to_owned(),
            content: "open mux".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("m1"),
                "mux_session",
                json!({"action": "new_session", "session_id": "dbg1", "command": "sh", "wait_ms": 50}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "send".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("m2"),
                "mux_session",
                json!({"action": "send_keys", "session_id": "dbg1", "keys": "echo T3_05_OK", "enter": true, "wait_ms": 150}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "capture".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("m3"),
                "mux_session",
                json!({"action": "capture_pane", "session_id": "dbg1", "tail_lines": 50}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "kill".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("m4"),
                "mux_session",
                json!({"action": "kill_session", "session_id": "dbg1"}),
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
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    let outcome = engine
        .run(make_agent_task("use mux", "BASE", BTreeMap::new()), &ctx)
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = scripted.recorded_requests();
    assert!(reqs[0].static_system_prefix.contains(INTERACTIVE_TERMINAL_RULE));
    assert_eq!(reqs[0].prefix_hash(), reqs[4].prefix_hash());
    let events = ctx.event_log.all_events().await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { output, .. } if output.content.contains("T3_05_OK")
    )));
}

#[tokio::test]
async fn t3_06_f5_f7_m02_attaches_glob_rules_on_read_and_hashline_edit_with_stable_prefix() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".cursor/rules")).unwrap();
    fs::create_dir_all(ws.path().join("src")).unwrap();
    fs::write(
        ws.path().join(".cursor/rules/src.mdc"),
        "---\nglobs: src/**/*.rs\n---\nKEEP_PURE_FUNCTIONS\n",
    )
    .unwrap();
    let line1 = "pub fn val() -> i32 { 1 }";
    fs::write(ws.path().join("src/lib.rs"), format!("{line1}\n")).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), bb);
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(ProgressiveSkillsPlugin::default()), &mut reg)
        .unwrap();

    let h = compute_line_hash(line1);
    let scripted = Arc::new(ScriptedLlm::new(vec![
        LlmResponse {
            model: "m".to_owned(),
            content: "read".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "read",
                json!({"path": "src/lib.rs"}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "edit".to_owned(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c2"),
                "hashline_edit",
                json!({
                    "path": "src/lib.rs",
                    "edits": [{
                        "start_line": 1,
                        "start_hash": h,
                        "operation": "replace",
                        "new_content": "pub fn val() -> i32 { 2 }"
                    }]
                }),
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
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    let outcome = engine
        .run(make_agent_task("edit src", "BASE", BTreeMap::new()), &ctx)
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = scripted.recorded_requests();
    assert_eq!(reqs[0].prefix_hash(), reqs[2].prefix_hash());
    assert!(!reqs[0].messages[0].content.contains("KEEP_PURE_FUNCTIONS"));
    let events = ctx.event_log.all_events().await.unwrap();
    let rule_hits = events
        .iter()
        .filter(|e| matches!(
            &e.payload,
            EventPayload::ToolResult { output, .. } if output.content.contains("KEEP_PURE_FUNCTIONS")
        ))
        .count();
    assert_eq!(rule_hits, 2);
}

#[tokio::test]
async fn t3_07_f5_f8_f9_test_tamper_flag_and_failing_test_trigger_both_m07_and_m08_retry() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("tests")).unwrap();
    fs::write(
        ws.path().join("tests/unit_test.rs"),
        "#[test]\nfn unit_a() {\n    assert_eq!(1, 2);\n}\n",
    )
    .unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ReadTool::new())).unwrap();
    reg.register_builtin(Arc::new(qioqio_tools::WriteTool::new()))
        .unwrap();
    reg.register_builtin(Arc::new(MockCargoTestTool)).unwrap();

    let pm = Arc::new(PluginManager::new(2));
    let m10 = Arc::new(
        SafetyGuardPlugin::default()
            .with_options(SafetyGuardOptions::default().with_require_hitl_on_test_tamper(false)),
    );
    let m07 = Arc::new(DeterministicVerifierPlugin::new(
        DeterministicVerifierConfig::default(),
    ));
    let m08 = Arc::new(CleanCriticPlugin::new(CleanCriticConfig::default(), Vec::new()));
    pm.mount(m10, &mut reg).unwrap();
    pm.mount(Arc::clone(&m07) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();
    pm.mount(Arc::clone(&m08) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();

    let pctx = pctx_from_exec(&ctx);
    let tctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        ws.path().to_path_buf(),
    );

    // 1. Flagged test tamper (non-fatal because require_hitl_on_test_tamper = false)
    pm.dispatch_tool_call(
        &pctx,
        &tctx,
        ToolCallSpec::new(
            ToolCallId::from_string("c-tamper"),
            "write",
            json!({"path": "tests/unit_test.rs", "content": "#[test]\nfn unit_a() {}\n"}),
        ),
        |_| Box::pin(async { Ok(ToolOutput::ok("written")) }),
    )
    .await
    .unwrap();

    // 2. Failing cargo test in event lineage
    let cid = ToolCallId::from_string("c-test");
    let e1 = ctx
        .session
        .append_event(qioqio_core::EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: cid.clone(),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "cargo test"}),
            },
        ))
        .await
        .unwrap();
    let e2 = ctx
        .session
        .append_event(qioqio_core::EventEnvelope::new(
            Some(e1),
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid,
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::err("1 failed").with_metadata("exit_code", json!(1)),
                duration_ms: 10,
            },
        ))
        .await
        .unwrap();

    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some("All tests passed!".to_owned()),
        last_head_event_id: Some(e2),
        work_dir: ws.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    let d_m07 = m07.on_stop(&pctx, &stop_ctx).await.unwrap();
    let d_m08 = m08.on_stop(&pctx, &stop_ctx).await.unwrap();
    assert!(matches!(d_m07, HookDecision::Retry { .. }));
    match d_m08 {
        HookDecision::Retry { feedback } => assert!(feedback.contains("REQUEST_CHANGES")),
        other => panic!("expected M08 Retry, got {other:?}"),
    }
    let _ = SafetyGuardConfig::default();
}

#[tokio::test]
async fn t3_08_f6_f12_m11_dispatches_spawn_subagent_strategies_and_acp_mock() {
    let ws = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let reg_arc = Arc::new(StdRwLock::new(reg));

    let llm = Arc::new(ScriptedLlm::new(vec![
        LlmResponse {
            model: "m".to_owned(),
            content: "Static check at src/lib.rs:3".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "Compile check at src/lib.rs:9".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        },
    ]));
    let acp_seen = Arc::new(Mutex::new(Vec::new()));
    let acp = Arc::new(MockAcpDelegate {
        seen: Arc::clone(&acp_seen),
    });

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&llm) as Arc<dyn LlmProvider>,
                reg_arc,
            ))
            .with_acp_delegate(acp),
    );
    let tool = SpawnSubagentTool::new(plugin.subagent_delegate());
    let tctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        AgentId::from_string("lead"),
        ws.path().to_path_buf(),
    );

    let o1: SubagentOutcome = serde_json::from_str(
        &tool
            .execute(
                json!({"task": "Static", "strategy": "static_search"}),
                &tctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let o2: SubagentOutcome = serde_json::from_str(
        &tool
            .execute(
                json!({"task": "Compile", "strategy": "compile_exec"}),
                &tctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let o3: SubagentOutcome = serde_json::from_str(
        &tool
            .execute(
                json!({"task": "ACP", "executor": "acp:mock"}),
                &tctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();

    assert!(o1.file_line_refs.contains(&"src/lib.rs:3".to_owned()));
    assert!(o2.file_line_refs.contains(&"src/lib.rs:9".to_owned()));
    assert_eq!(o3.evidence_event_ids, vec!["ev-acp-1"]);
    let reqs = llm.recorded_requests();
    let mask1 = reqs[0].visible_tool_mask.as_ref().unwrap();
    let mask2 = reqs[1].visible_tool_mask.as_ref().unwrap();
    assert!(!mask1.contains("bash_pty") && mask2.contains("bash_pty"));
    assert_eq!(acp_seen.lock().unwrap()[0].0, "mock");
}
