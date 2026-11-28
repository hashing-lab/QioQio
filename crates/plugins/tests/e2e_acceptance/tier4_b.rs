use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore,
    BudgetLimits, CoreResult, DefaultSessionState, EventEnvelope, EventLog, EventPayload,
    ExecutionContext, ExecutorKind, ExecutorRegistry, FinishReason, HarnessEngine, HarnessPlugin,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmResponse, PluginManager,
    RunTermination, SessionId, TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolSpec,
};
use qioqio_llm::{
    FailoverConfig, FailoverProviderPool, MockLlmProvider, PrefixStabilityGuard, RateLimitTracker,
};
use qioqio_plugins::{
    HostRtkBridge, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    NativeSubagentRuntime, OrchestratorRuntimeOptions, OutputCompressorConfig,
    OutputCompressorPlugin, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    RosterExecutionRequest, TeamRosterPreset, discover_skills, parse_skill_md,
};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig, MuxSessionManager, ReadTool,
    SpawnSubagentTool, SubagentOutcome, detect_tmux, register_atomic_tools, register_session_tools,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::common::{
    MockAcpDelegate, MockWorktreeSandbox, ScriptedLlm, base_llm_request, builtin_skills_root,
    make_agent_task, make_exec_ctx, repo_root, wait_for_pane_contains,
};

struct DevSquadExec {
    id: String,
    roles: Vec<String>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    output: String,
}

#[async_trait]
impl AgentExecutor for DevSquadExec {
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
            supported_roles: vec![
                "planner".to_owned(),
                "worker".to_owned(),
                "reviewer".to_owned(),
            ],
        })
    }
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let _ = &self.roles;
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
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 10,
                ..Default::default()
            },
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }
    async fn cancel(&self, _task_id: &qioqio_core::TaskId) -> CoreResult<()> {
        Ok(())
    }
}

struct MultiCmdBashTool;

#[async_trait]
impl Tool for MultiCmdBashTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("bash_pty", "Synthetic multi-tool output", BTreeMap::new())
    }
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let cmd = args["command"].as_str().unwrap_or("");
        let out = if cmd.starts_with("cargo test") {
            format!(
                "{}test result: ok. 12 passed; 0 failed\n",
                "   Compiling crate_x v0.1.0\n".repeat(22)
            )
        } else if cmd.starts_with("git diff") {
            format!("diff --git a/src/lib.rs b/src/lib.rs\n{}", "+line\n".repeat(25))
        } else if cmd.starts_with("pytest") {
            format!("{}7 passed in 0.14s\n", "collecting ...\n".repeat(18))
        } else if cmd.starts_with("forge test") {
            format!("{}[PASS] testExploit()\n", "[PASS] testUnit()\n".repeat(16))
        } else if cmd.starts_with("heimdall") {
            format!(
                "{}function withdraw(uint256 amount) external {{}}\n",
                "// decompiled noise line\n".repeat(20)
            )
        } else if cmd.starts_with("ls") {
            (0..30).map(|i| format!("mod_{i}.rs\n")).collect::<String>()
        } else if cmd.starts_with("docker") {
            format!(
                "{}CONTAINER ID  IMAGE\nabc  qioqio:dev\n",
                "step CACHED\n".repeat(18)
            )
        } else {
            "ok\n".to_owned()
        };
        Ok(ToolOutput::ok(out).with_metadata("exit_code", json!(0)))
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_rs_files(&p, out);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }
}

#[tokio::test]
async fn t4_04_dev_squad_under_429_storm_acp_delegation_and_quota_isolation() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));

    // 1. FailoverProviderPool 429 burst drives RateLimitTracker >= 1
    let p1 = Arc::new(MockLlmProvider::new("p1"));
    let p2 = Arc::new(MockLlmProvider::new("p2"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "dev-pool",
        vec![p1.clone(), p2.clone()],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));
    p1.push_rate_limit("429");
    p2.push_rate_limit("429");
    let _ = pool.complete(base_llm_request("m")).await.unwrap_err();
    assert!(tracker.consecutive_429() >= 1);

    // 2. DevSquad auto-serializes to peak=1 with MockWorktreeSandbox
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(DevSquadExec {
        id: "arch".to_owned(),
        roles: vec!["planner".to_owned()],
        active: Arc::clone(&active),
        peak: Arc::clone(&peak),
        output: "Plan".to_owned(),
    }))
    .unwrap();
    reg.register(Arc::new(DevSquadExec {
        id: "builder".to_owned(),
        roles: vec!["worker".to_owned()],
        active: Arc::clone(&active),
        peak: Arc::clone(&peak),
        output: "Built".to_owned(),
    }))
    .unwrap();
    reg.register(Arc::new(DevSquadExec {
        id: "reviewer".to_owned(),
        roles: vec!["reviewer".to_owned()],
        active,
        peak: Arc::clone(&peak),
        output: "LGTM".to_owned(),
    }))
    .unwrap();

    let provisioned = Arc::new(AtomicUsize::new(0));
    let torn_down = Arc::new(AtomicUsize::new(0));
    let sb = Arc::new(MockWorktreeSandbox {
        provisioned: Arc::clone(&provisioned),
        torn_down: Arc::clone(&torn_down),
    });

    let acp_seen = Arc::new(Mutex::new(Vec::new()));
    let acp = Arc::new(MockAcpDelegate {
        seen: Arc::clone(&acp_seen),
    });
    let mut sub_reg = ToolRegistry::new();
    register_atomic_tools(&mut sub_reg).unwrap();
    let parent_log = Arc::new(InMemoryEventLog::new());
    parent_log
        .append(EventEnvelope::new(
            None,
            AgentId::from_string("parent"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "PARENT_SECRET_SHOULD_NOT_LEAK".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let parent_sess = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        parent_log,
        BudgetLimits {
            max_steps: 50,
            max_tokens: 1_000,
            max_wall_secs: 600,
        },
        Vec::new(),
    ));
    let sub_llm = Arc::new(ScriptedLlm::new(vec![LlmResponse {
        model: "m".to_owned(),
        content: "Native patch at src/lib.rs:4".to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 10,
            ..Default::default()
        },
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }]));

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        reg,
        Some(bb),
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_rate_limit_tracker(tracker)
            .with_sandbox_provider(sb)
            .with_acp_delegate(acp)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&sub_llm) as Arc<dyn LlmProvider>,
                Arc::new(StdRwLock::new(sub_reg)),
            ))
            .with_parent_session(parent_sess),
    );

    let dev_res = plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::DevSquad,
                goal: "Implement fix".to_owned(),
                target_files: vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()],
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: None,
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(dev_res.serialized_due_to_429);
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    assert_eq!(provisioned.load(Ordering::SeqCst), 2);
    assert_eq!(torn_down.load(Ordering::SeqCst), 2);

    // Subagent spawn mixing native + acp:codex under quota and isolated history
    let tool = SpawnSubagentTool::new(plugin.subagent_delegate());
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("lead"), ws.path().to_path_buf());
    let nat: SubagentOutcome = serde_json::from_str(
        &tool
            .execute(json!({"task": "Native fix", "max_steps": 12, "token_budget_pct": 25}), &tctx)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert!(nat.serialized_due_to_429);
    assert!(nat.used_steps <= 12 && nat.used_tokens <= 250);
    assert!(
        sub_llm.recorded_requests()[0]
            .messages
            .iter()
            .all(|m| !m.content.contains("PARENT_SECRET_SHOULD_NOT_LEAK"))
    );

    let acp_out: SubagentOutcome = serde_json::from_str(
        &tool
            .execute(json!({"task": "Codex review", "executor": "acp:codex"}), &tctx)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert!(acp_out.serialized_due_to_429);
    assert_eq!(acp_seen.lock().unwrap()[0].0, "codex");
}

#[tokio::test]
async fn t4_05_long_session_m13_dehydration_spill_recovery_dedup_and_rtk_bridge() {
    let ws = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), bb);

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ReadTool::new())).unwrap();
    reg.register_builtin(Arc::new(MultiCmdBashTool)).unwrap();

    // Missing binary HostRtkBridge falls back cleanly to built-in dehydrator
    let m13 = Arc::new(
        OutputCompressorPlugin::new(
            OutputCompressorConfig::default()
                .with_min_compress_bytes(64)
                .with_min_spill_bytes(128),
        )
        .with_rtk_bridge(Arc::new(
            HostRtkBridge::new().with_binary("/nonexistent/rtk-missing"),
        )),
    );
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(m13, &mut reg).unwrap();

    let cmds = [
        "cargo test",
        "git diff",
        "pytest -q",
        "forge test",
        "heimdall decompile 0x1",
        "ls -la",
        "docker ps",
        "cargo test", // repeat to trigger Δ = 0 dedup
    ];
    let mut resps: Vec<LlmResponse> = cmds
        .iter()
        .enumerate()
        .map(|(i, cmd)| LlmResponse {
            model: "m".to_owned(),
            content: format!("run {cmd}"),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string(format!("c-{i}")),
                "bash_pty",
                json!({"command": cmd}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        })
        .collect();
    // Read back spilled cargo log via ReadTool
    resps.push(LlmResponse {
        model: "m".to_owned(),
        content: "read spill".to_owned(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::from_string("c-read-spill"),
            "read",
            json!({"path": ".qioqio/spills/c-0.raw.log"}),
        )],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    });
    resps.push(LlmResponse {
        model: "m".to_owned(),
        content: "done".to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    });

    let scripted = Arc::new(ScriptedLlm::new(resps));
    let guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&scripted) as Arc<dyn LlmProvider>
    ));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    let outcome = engine
        .run(make_agent_task("long session", "M13_PREFIX", BTreeMap::new()), &ctx)
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = scripted.recorded_requests();
    let h0 = reqs[0].prefix_hash();
    assert!(reqs.iter().all(|r| r.prefix_hash() == h0));

    let events = ctx.event_log.all_events().await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { call_id, output, .. }
            if call_id.as_str() == "c-7" && output.content.contains("[Δ = 0]")
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { call_id, output, .. }
            if call_id.as_str() == "c-read-spill" && output.content.contains("Compiling crate_x")
    )));

    // Real /usr/bin/rtk smoke check (with repeated lines so rtk log deduplicates >50%)
    if Path::new("/usr/bin/rtk").is_file() {
        let real_bridge = HostRtkBridge::new().with_binary("/usr/bin/rtk");
        let rtk_m13 = OutputCompressorPlugin::new(
            OutputCompressorConfig::default()
                .with_min_compress_bytes(64)
                .with_min_spill_bytes(128),
        )
        .with_rtk_bridge(Arc::new(real_bridge));
        let repeated = "INFO repeated log line for rtk dedup test\n".repeat(30);
        let pctx = super::common::pctx_from_exec(&ctx);
        let tctx = ToolContext::new(
            ctx.session_id.clone(),
            ctx.agent_id.clone(),
            ws.path().to_path_buf(),
        );
        let out = rtk_m13
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(
                    ToolCallId::from_string("real-rtk"),
                    "bash_pty",
                    json!({"command": "cat repeated.log"}),
                ),
                qioqio_core::ToolCallNext::new(move |_| {
                    let r = repeated.clone();
                    Box::pin(async move { Ok(ToolOutput::ok(r).with_metadata("exit_code", json!(0))) })
                }),
            )
            .await
            .unwrap();
        assert!(out.content.len() < 300);
        assert!(
            out.content.contains("Log Summary"),
            "expected real /usr/bin/rtk Log Summary, got: {}",
            out.content
        );
        assert!(ws.path().join(".qioqio/spills/real-rtk.raw.log").is_file());
    }
}

#[tokio::test]
async fn t4_06_persistent_mux_real_tmux_and_builtin_mux_parity_under_engine() {
    let mut backends = vec![(true, MuxBackendKind::BuiltinMux)];
    if detect_tmux(Path::new("tmux")) {
        backends.push((false, MuxBackendKind::Tmux));
    }

    for (force_builtin, expected_kind) in backends {
        let ws = TempDir::new().unwrap();
        let mux = Arc::new(
            MuxSessionManager::new(
                MuxConfig {
                    prefer_tmux: !force_builtin,
                    force_builtin,
                    ..MuxConfig::default()
                },
                ws.path(),
            )
            .unwrap(),
        );
        assert_eq!(mux.backend_kind(), expected_kind);
        let sock_opt = mux.socket_path().map(Path::to_path_buf);

        let bb = Arc::new(InMemoryBlackboardStore::new());
        let ctx = make_exec_ctx(ws.path(), bb);
        let mut reg = ToolRegistry::new();
        register_atomic_tools(&mut reg).unwrap();
        register_session_tools(&mut reg, Arc::clone(&mux), None).unwrap();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(Arc::new(ProgressiveSkillsPlugin::default()), &mut reg)
            .unwrap();

        let scripted = Arc::new(ScriptedLlm::new(vec![
            LlmResponse {
                model: "m".to_owned(),
                content: "new".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("mx1"),
                    "mux_session",
                    json!({"action": "new_session", "session_id": "repl", "command": "sh", "wait_ms": 100}),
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
                    ToolCallId::from_string("mx2"),
                    "mux_session",
                    json!({"action": "send_keys", "session_id": "repl", "keys": "echo PARITY_OK_99", "enter": true, "wait_ms": 250}),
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
                    ToolCallId::from_string("mx2_cap"),
                    "mux_session",
                    json!({"action": "capture_pane", "session_id": "repl", "tail_lines": 50, "wait_ms": 150}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "list".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("mx3"),
                    "mux_session",
                    json!({"action": "list_sessions"}),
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
                    ToolCallId::from_string("mx4"),
                    "mux_session",
                    json!({"action": "kill_session", "session_id": "repl"}),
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
        let guard = Arc::new(PrefixStabilityGuard::new(
            Arc::clone(&scripted) as Arc<dyn LlmProvider>
        ));
        let engine =
            HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
        let outcome = engine
            .run(make_agent_task("mux parity", "MUX_SYS", BTreeMap::new()), &ctx)
            .await
            .unwrap();
        assert!(outcome.verified);
        assert!(
            scripted.recorded_requests()[0]
                .static_system_prefix
                .contains(INTERACTIVE_TERMINAL_RULE)
        );
        let events = ctx.event_log.all_events().await.unwrap();
        let mux_results: Vec<(&str, &ToolOutput)> = events
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::ToolResult {
                    call_id,
                    tool_name,
                    output,
                    ..
                } if tool_name == "mux_session" => Some((call_id.as_str(), output)),
                _ => None,
            })
            .collect();
        assert_eq!(mux_results.len(), 5, "expected 5 mux_session ToolResults");
        for (cid, out) in &mux_results {
            assert!(!out.is_error, "mux_session call {cid} failed: {}", out.content);
        }
        let cap_out = mux_results
            .iter()
            .find(|(cid, _)| *cid == "mx2_cap")
            .expect("capture_pane result")
            .1;
        assert!(
            cap_out.content.contains("PARITY_OK_99"),
            "capture_pane missing PARITY_OK_99: {}",
            cap_out.content
        );
        let list_out = mux_results
            .iter()
            .find(|(cid, _)| *cid == "mx3")
            .expect("list_sessions result")
            .1;
        assert!(
            list_out.content.contains("repl"),
            "list_sessions missing repl: {}",
            list_out.content
        );
        // Verify capture_pane directly or via session lifecycle
        mux.new_session("verify", "sh", ws.path(), &BTreeMap::new())
            .await
            .unwrap();
        mux.send_keys("verify", "echo DIRECT_CHECK", true)
            .await
            .unwrap();
        let pane = wait_for_pane_contains(&mux, "verify", "DIRECT_CHECK", Duration::from_secs(3)).await;
        assert!(pane.contains("DIRECT_CHECK"));
        mux.cleanup_all().await.unwrap();
        if let Some(sock) = sock_opt {
            assert!(!sock.exists(), "socket should be cleaned up: {}", sock.display());
        }
    }
}

#[test]
fn t4_07_cross_track_r1_isolation_line_counts_unsafe_forbid_and_zero_vertical_rust() {
    let root = repo_root();

    // 1. Root Cargo.toml forbids unsafe_code and target crates inherit workspace lints
    let root_toml = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(root_toml.contains("unsafe_code = \"forbid\""));
    for crate_name in ["sandbox", "llm", "tools", "plugins"] {
        let toml_text =
            fs::read_to_string(root.join(format!("crates/{crate_name}/Cargo.toml"))).unwrap();
        assert!(
            toml_text.contains("[lints]\nworkspace = true")
                || toml_text.contains("unsafe_code = \"forbid\""),
            "crate {crate_name} missing unsafe_code forbid"
        );
    }

    // 2. All newly created or modified .rs files in wt-engine-skills <= 800 lines & zero unsafe blocks.
    let unsafe_pat = concat!("unsafe", " {");
    for dir_rel in [
        "crates/plugins/src/m02_progressive_skills",
        "crates/plugins/src/m04_state_blackboard",
        "crates/plugins/src/m07_deterministic_verifier",
        "crates/plugins/src/m08_clean_critic",
        "crates/plugins/src/m10_safety_guard",
        "crates/plugins/src/m11_multi_agent_orchestrator",
        "crates/plugins/src/m13_output_compressor",
        "crates/tools/src/mux_session",
        "crates/plugins/tests/e2e_acceptance",
    ] {
        let mut files = Vec::new();
        collect_rs_files(&root.join(dir_rel), &mut files);
        assert!(!files.is_empty(), "empty dir {dir_rel}");
        for f in files {
            let content = fs::read_to_string(&f).unwrap();
            let line_count = content.lines().count();
            assert!(
                line_count <= 800,
                "file exceeds 800 lines ({line_count}): {}",
                f.display()
            );
            assert!(
                !content.contains(unsafe_pat),
                "unsafe block found in {}",
                f.display()
            );
        }
    }
    for rel in [
        "crates/plugins/src/lib.rs",
        "crates/sandbox/src/lib.rs",
        "crates/sandbox/src/net_proxy.rs",
        "crates/sandbox/src/net_proxy_guard.rs",
        "crates/llm/src/lib.rs",
        "crates/llm/src/failover.rs",
        "crates/tools/src/lib.rs",
        "crates/tools/src/rule_globs.rs",
        "crates/tools/src/test_guard.rs",
        "crates/tools/src/subagent.rs",
        "crates/plugins/tests/e2e_engine_skills_acceptance.rs",
    ] {
        let f = root.join(rel);
        let content = fs::read_to_string(&f).unwrap();
        let line_count = content.lines().count();
        assert!(line_count <= 800, "{rel} exceeds 800 lines ({line_count})");
        assert!(!content.contains(unsafe_pat), "unsafe block found in {rel}");
    }

    // 3. Zero vertical smart-contract/CTF Rust modules in crates/plugins/src; skills/ discoverable
    let plugins_src = root.join("crates/plugins/src");
    for entry in fs::read_dir(&plugins_src).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        for forbidden in ["heimdall", "foundry", "solidity", "ctf_tactics"] {
            assert!(!name.contains(forbidden), "unexpected vertical rust module {name}");
        }
    }
    let skills_dir = builtin_skills_root();
    let cfg = ProgressiveSkillsConfig {
        skill_roots: vec![skills_dir.clone()],
        ..Default::default()
    };
    let catalog = discover_skills(&root, &root, &cfg);
    assert!(catalog.skills.contains_key("smart-contract-audit"));
    assert!(catalog.skills.contains_key("ctf-pentest"));
    for rel in ["smart-contract-audit/SKILL.md", "ctf-pentest/SKILL.md"] {
        let raw = fs::read_to_string(skills_dir.join(rel)).unwrap();
        assert!(parse_skill_md(&raw).is_ok());
    }

    // 4. Frozen crates & root Cargo.toml untouched in git diff (unstaged and staged vs HEAD)
    for git_args in [vec!["diff", "--name-only"], vec!["diff", "--name-only", "HEAD"]] {
        if let Ok(out) = Command::new("git")
            .args(&git_args)
            .current_dir(&root)
            .output()
            && out.status.success()
        {
            let diff = String::from_utf8_lossy(&out.stdout);
            for line in diff.lines() {
                let trimmed = line.trim();
                assert!(
                    !trimmed.starts_with("crates/core/")
                        && !trimmed.starts_with("crates/cli/")
                        && !trimmed.starts_with("crates/profiles/")
                        && !trimmed.starts_with("crates/adapters/")
                        && !trimmed.starts_with("crates/evals/")
                        && trimmed != "Cargo.toml",
                    "frozen file modified ({git_args:?}): {trimmed}"
                );
            }
        }
    }
}
