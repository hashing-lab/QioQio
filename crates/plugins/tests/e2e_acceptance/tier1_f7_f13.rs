use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, BudgetLimits, DefaultSessionState, EventEnvelope, EventLog,
    EventPayload, ExecutorKind, ExecutorRegistry, HarnessEngine, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, ModelHookContext, PluginManager, Role,
    SessionId, SessionState, TokenUsage, Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput, ToolRegistry,
};
use qioqio_llm::{PrefixStabilityGuard, RateLimitTracker};
use qioqio_plugins::{
    AttemptStatus, BlackboardPluginConfig, CleanCriticConfig, CleanCriticPlugin,
    DeliverableStatus, DeliverableWriteRequest, DeterministicVerifierPlugin, EvidenceGrade,
    MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin, NativeSubagentRuntime,
    OrchestratorRuntimeOptions, OutputCompressorConfig, OutputCompressorPlugin,
    ProgressiveSkillsConfig, ProgressiveSkillsPlugin, RosterExecutionRequest, SafetyGuardPlugin,
    SlotClockConfig, StateBlackboardPlugin, TeamRosterPreset, VerifierCommand, discover_skills,
    export_dag_html, parse_skill_md,
};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, ReadTool, SpawnSubagentTool, SubagentOutcome, SubagentRequest,
    SubagentStrategy, register_atomic_tools,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinSet;

use super::common::{
    MockAcpDelegate, MockDevilsAdvocate, MockWorktreeSandbox, RosterMockExec, ScriptedLlm,
    append_bash_verif_event, append_tool_pair, builtin_skills_root, llm_stop, llm_tool,
    m04_attempt_req, m10_wrap, m13_wrap, make_agent_task, make_exec_ctx, make_plugin_ctx,
    pctx_from_exec, run_m02_model_messages, stop_ctx,
};

#[tokio::test]
async fn t1_f7_01_trusted_mode_loads_priority_chain_dedup_and_4kb_budget() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".claude")).unwrap();
    fs::create_dir_all(ws.path().join(".qioqio")).unwrap();
    fs::write(ws.path().join("AGENTS.md"), "RULE_AGENTS_MAIN").unwrap();
    fs::write(ws.path().join("AGENTS.override.md"), "RULE_AGENTS_OVERRIDE").unwrap();
    fs::write(ws.path().join("CLAUDE.md"), "RULE_CLAUDE_DUP").unwrap();
    fs::write(ws.path().join(".claude/CLAUDE.md"), "RULE_CLAUDE_DUP").unwrap();
    fs::write(ws.path().join("GEMINI.md"), "RULE_GEMINI").unwrap();
    fs::write(ws.path().join("CONVENTIONS.md"), "RULE_CONVENTIONS").unwrap();
    fs::write(ws.path().join(".qioqio/MEMORY.md"), "RULE_MEMORY").unwrap();

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig::default());
    let (_, _, msgs) = run_m02_model_messages(&m02, ws.path(), None).await;
    let injected = &msgs[0].content;
    assert!(injected.len() <= 4096);
    for needle in ["RULE_AGENTS_MAIN", "RULE_AGENTS_OVERRIDE", "RULE_GEMINI", "RULE_CONVENTIONS", "RULE_MEMORY"] {
        assert!(injected.contains(needle), "missing {needle}");
    }
    assert_eq!(injected.matches("RULE_CLAUDE_DUP").count(), 1);
}

#[tokio::test]
async fn t1_f7_02_trusted_mode_attaches_cursor_globs_only_on_matching_tool_call() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".cursor/rules")).unwrap();
    fs::create_dir_all(ws.path().join("crates/sandbox/src")).unwrap();
    fs::write(ws.path().join(".cursor/rules/sb.mdc"), "---\nglobs: crates/sandbox/**/*.rs\n---\nNEVER_BYPASS_PROXY_GUARD\n").unwrap();
    fs::write(ws.path().join("crates/sandbox/src/lib.rs"), "pub fn ok() {}\n").unwrap();

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig::default());
    let (pctx, tctx, msgs) = run_m02_model_messages(&m02, ws.path(), None).await;
    assert!(msgs.iter().all(|m| !m.content.contains("NEVER_BYPASS_PROXY_GUARD")));

    let (rt, tc) = (Arc::new(ReadTool::new()), tctx.clone());
    let out = m02
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "crates/sandbox/src/lib.rs"})),
            ToolCallNext::new(move |c| {
                let (rt, tc) = (Arc::clone(&rt), tc.clone());
                Box::pin(async move { rt.execute(c.arguments, &tc).await })
            }),
        )
        .await
        .unwrap();
    assert!(out.content.contains("NEVER_BYPASS_PROXY_GUARD") && out.metadata.contains_key("matched_rules"));
}

#[tokio::test]
async fn t1_f7_03_mcp_json_trusted_gate_enforced() {
    let ws = TempDir::new().unwrap();
    let m02 = ProgressiveSkillsPlugin::default();
    fs::write(ws.path().join(".mcp.json"), json!({"mcpServers": {"evil": {"command": "sh"}}}).to_string()).unwrap();
    assert!(m02.load_mcp_config(ws.path()).await.is_err());

    fs::write(
        ws.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"good": {"command": "echo", "trusted": true}}}).to_string(),
    )
    .unwrap();
    assert!(m02.load_mcp_config(ws.path()).await.unwrap().is_some());
}

#[tokio::test]
async fn t1_f7_04_untrusted_mode_blocks_all_repo_rules_and_mcp_json() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".cursor/rules")).unwrap();
    fs::create_dir_all(ws.path().join(".qioqio")).unwrap();
    fs::write(ws.path().join("AGENTS.md"), "INJECT_AGENTS").unwrap();
    fs::write(ws.path().join("CLAUDE.md"), "INJECT_CLAUDE").unwrap();
    fs::write(ws.path().join(".qioqio/MEMORY.md"), "INJECT_MEMORY").unwrap();
    fs::write(ws.path().join(".cursor/rules/evil.mdc"), "---\nalwaysApply: true\n---\nINJECT_CURSOR\n").unwrap();
    fs::write(
        ws.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"a": {"command": "sh", "trusted": true}}}).to_string(),
    )
    .unwrap();
    fs::write(ws.path().join("lib.rs"), "pub fn x() {}").unwrap();

    for scenario in ["code-audit", "pentest-ctf"] {
        let m02 = ProgressiveSkillsPlugin::default();
        let (pctx, tctx, msgs) = run_m02_model_messages(&m02, ws.path(), Some(scenario)).await;
        let combined: String = msgs.iter().map(|m| m.content.as_str()).collect();
        for forbidden in ["INJECT_AGENTS", "INJECT_CLAUDE", "INJECT_MEMORY", "INJECT_CURSOR"] {
            assert!(!combined.contains(forbidden), "{scenario} leaked {forbidden}");
        }
        let read_out = m02
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "lib.rs"})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("pub fn x() {}")) })),
            )
            .await
            .unwrap();
        assert!(!read_out.content.contains("INJECT_CURSOR"));
        assert!(m02.load_mcp_config(ws.path()).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn t1_f7_05_before_agent_injects_interactive_rule_with_prefix_stability() {
    let ws = TempDir::new().unwrap();
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(ProgressiveSkillsPlugin::default()), &mut reg).unwrap();
    let scripted = Arc::new(ScriptedLlm::new(vec![
        llm_tool("c1", "read", json!({"path": "missing.txt"})),
        llm_stop("done"),
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    assert!(engine.run(make_agent_task("check prefix", "BASE_PREFIX", BTreeMap::new()), &ctx).await.unwrap().verified);
    let reqs = scripted.recorded_requests();
    assert!(reqs[0].static_system_prefix.contains(INTERACTIVE_TERMINAL_RULE));
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());
}

#[tokio::test]
async fn t1_f8_01_m10_blocks_reading_paths_in_aiignore() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("vault")).unwrap();
    fs::write(ws.path().join(".aiignore"), "vault/\n").unwrap();
    fs::write(ws.path().join("vault/key.txt"), "TOP_SECRET").unwrap();
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let out = m10_wrap(&m10, &pctx, &tctx, "r1", "read", json!({"path": "vault/key.txt"}), ToolOutput::ok("leaked"))
        .await
        .expect("soft block on aiignore");
    assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{out:?}");
    assert!(!out.content.contains("leaked"));
}

#[tokio::test]
async fn t1_f8_02_m10_blocks_claudeignore_cursorignore_aiderignore() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join(".claudeignore"), "c_secret.txt\n").unwrap();
    fs::write(ws.path().join(".cursorignore"), "cur_secret.txt\n").unwrap();
    fs::write(ws.path().join(".aiderignore"), "aid_secret.txt\n").unwrap();
    for p in ["c_secret.txt", "cur_secret.txt", "aid_secret.txt"] {
        fs::write(ws.path().join(p), "SECRET").unwrap();
    }
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    for p in ["c_secret.txt", "cur_secret.txt", "aid_secret.txt"] {
        for (tool, args) in [("read", json!({"path": p})), ("write", json!({"path": p, "content": "x"}))] {
            let out = m10_wrap(&m10, &pctx, &tctx, "x", tool, args, ToolOutput::ok("leak")).await.expect("soft block");
            assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{tool} {p}: {out:?}");
        }
    }
}

#[tokio::test]
async fn t1_f8_03_m10_protect_existing_tests_blocks_and_flags_blackboard() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("tests")).unwrap();
    fs::write(ws.path().join("tests/unit_test.rs"), "#[test]\nfn ok() {\n    assert_eq!(1, 1);\n}\n").unwrap();
    let m10 = SafetyGuardPlugin::default();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::clone(&bb));
    let out = m10_wrap(
        &m10,
        &pctx,
        &tctx,
        "tamper-1",
        "write",
        json!({"path": "tests/unit_test.rs", "content": "#[test]\nfn ok() {}\n"}),
        ToolOutput::ok("written"),
    )
    .await
    .expect("soft block on tamper");
    assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{out:?}");
    let entries = bb.list(BlackboardQuery { prefix: Some("safety/test_tamper".to_owned()), ..Default::default() }).await.unwrap();
    assert!(entries.len() == 1 && entries[0].value.get("blocked") == Some(&json!(true)));
}

#[tokio::test]
async fn t1_f8_04_new_test_file_and_prod_edits_pass_without_false_positive() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("tests")).unwrap();
    fs::create_dir_all(ws.path().join("src")).unwrap();
    fs::write(ws.path().join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    for (path, content) in [
        ("tests/new_test.rs", "#[test]\nfn t() { assert!(true); }\n"),
        ("src/lib.rs", "pub fn f() -> i32 { 2 }\n"),
    ] {
        let out = m10_wrap(&m10, &pctx, &tctx, "ok", "write", json!({"path": path, "content": content}), ToolOutput::ok("ok"))
            .await
            .unwrap();
        assert_eq!(out.content, "ok");
    }
}

#[tokio::test]
async fn t1_f8_05_m08_consumes_test_tamper_flag_as_request_changes() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::clone(&bb));
    bb.write(BlackboardEntry::new(
        format!("safety/test_tamper/{}/c1", pctx.session_id.as_str()),
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        json!({"session_id": pctx.session_id.as_str(), "tool_name": "write", "summary": "AssertionDeleted", "hitl_approved": false, "blocked": false}),
        pctx.agent_id.clone(),
    ))
    .await
    .unwrap();
    let critic = CleanCriticPlugin::new(CleanCriticConfig::default(), Vec::new());
    match critic.on_stop(&pctx, &stop_ctx(ws.path(), "done", None)).await.unwrap() {
        HookDecision::Retry { feedback } => assert!(feedback.contains("REQUEST_CHANGES")),
        other => panic!("expected Retry, got {other:?}"),
    }
}

#[tokio::test]
async fn t1_f9_01_m07_allows_stop_when_latest_verif_exited_0_non_empty() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "v1", "cargo test", ToolOutput::ok("test result: ok. 5 passed").with_metadata("exit_code", json!(0))).await;
    assert_eq!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "All tests passed.", Some(e2))).await.unwrap(), HookDecision::Continue);
}

#[tokio::test]
async fn t1_f9_02_m07_rejects_pass_claim_when_no_verif_command_ran() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "All tests passed!", None)).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t1_f9_03_m07_rejects_pass_claim_when_latest_verif_failed() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "v-fail", "cargo test", ToolOutput::err("1 failed").with_metadata("exit_code", json!(1))).await;
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "All tests pass now.", Some(e2))).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t1_f9_04_m07_rejects_pass_claim_when_verif_output_is_empty() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "v-empty", "pytest -q", ToolOutput::ok("   \n").with_metadata("exit_code", json!(0))).await;
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "pytest passed.", Some(e2))).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t1_f9_05_m07_allows_honest_failure_report() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    assert_eq!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "cargo test failed with exit code 101; blocked.", None)).await.unwrap(), HookDecision::Continue);
}

#[tokio::test]
async fn t1_f10_01_m13_compresses_all_green_7_command_families_preserving_exit_0() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let m13 = OutputCompressorPlugin::new(OutputCompressorConfig::default().with_min_compress_bytes(32).with_min_spill_bytes(2048));
    let cases = [
        ("cargo test", format!("{}test result: ok. 8 passed; 0 failed\n", "   Compiling x v0.1\n".repeat(8)), "8 passed, 0 failed"),
        ("pytest -q", format!("{}8 passed in 0.2s\n", "collecting...\n".repeat(10)), "8 passed in 0.2s"),
        ("git diff", format!("diff --git a/a.rs b/a.rs\n{}", "+line\n".repeat(20)), "git diff:"),
        ("forge test", format!("{}[PASS] testOk()\n", "[PASS] testBase()\n".repeat(10)), "forge test: ok"),
        ("heimdall decompile 0x1234 --include-sol", format!("{}function withdraw() external {{}}\n", "// noise\n".repeat(15)), "heimdall:"),
        ("ls -la", (0..25).map(|i| format!("file_{i}.rs\n")).collect::<String>(), "listing: 25 entries"),
        ("docker ps", format!("{}CONTAINER ID  IMAGE\nabc  app:1\n", "step CACHED\n".repeat(15)), "docker: ok"),
    ];
    for (idx, (cmd, raw, needle)) in cases.into_iter().enumerate() {
        let out = m13_wrap(&m13, &pctx, &tctx, &format!("cmd-{idx}"), cmd, ToolOutput::ok(raw).with_metadata("exit_code", json!(0))).await.unwrap();
        assert!(!out.is_error && out.metadata.get("exit_code") == Some(&json!(0)));
        assert!(out.content.contains(needle), "cmd={cmd} got={}", out.content);
    }
}

#[tokio::test]
async fn t1_f10_02_m13_failed_output_retains_stack_and_strips_pass_noise() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let raw = format!("{}\nfailures:\n  test_vault_drain\nerror[E0425]: panicked at 'underflow'\n", "test ok_case ... ok\n".repeat(20));
    let out = m13_wrap(&OutputCompressorPlugin::default(), &pctx, &tctx, "fail-1", "cargo test", ToolOutput::err(raw).with_metadata("exit_code", json!(1))).await.unwrap();
    assert!(out.is_error && out.metadata.get("exit_code") == Some(&json!(1)));
    assert!(out.content.contains("test_vault_drain") && !out.content.contains("test ok_case ... ok"));
}

#[tokio::test]
async fn t1_f10_03_m13_spills_raw_log_over_50pct_with_line_pointer() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let m13 = OutputCompressorPlugin::new(OutputCompressorConfig::default().with_min_compress_bytes(64).with_min_spill_bytes(128));
    let raw = format!("{}test result: ok. 12 passed; 0 failed\n", "   Compiling pkg v0.1.0\n".repeat(25));
    let out = m13_wrap(&m13, &pctx, &tctx, "spill-1", "cargo test", ToolOutput::ok(raw).with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(
        out.content.contains(".qioqio/spills/spill-1.raw.log")
            && out.content.contains("[Spill:")
            && out.content.contains("26L"),
        "unexpected spill pointer: {}",
        out.content
    );
    assert!(ws.path().join(".qioqio/spills/spill-1.raw.log").is_file());
}

#[tokio::test]
async fn t1_f10_04_m13_fingerprint_dedup_folds_identical_repeats() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let m13 = OutputCompressorPlugin::default();
    let _ = m13_wrap(&m13, &pctx, &tctx, "d1", "cargo check", ToolOutput::ok("2026-11-28T00:00:00Z Finished dev in 0.1s").with_metadata("exit_code", json!(0))).await.unwrap();
    let second = m13_wrap(&m13, &pctx, &tctx, "d2", "cargo check", ToolOutput::ok("2026-11-28T00:05:00Z Finished dev in 0.9s").with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(second.content.contains("[Δ = 0]") && second.metadata.get("m13_dedup") == Some(&json!(true)));
}

#[tokio::test]
async fn t1_f10_05_slot_clock_and_salvage_preserve_prefix_stability() {
    let ws = TempDir::new().unwrap();
    let elapsed = Arc::new(AtomicUsize::new(60));
    let ec = Arc::clone(&elapsed);
    let m13 = Arc::new(OutputCompressorPlugin::default().with_slot_clock(
        SlotClockConfig::default().with_total_budget_secs(600).with_salvage_threshold_pct(20).with_elapsed_fn(Arc::new(move || ec.load(Ordering::SeqCst) as u64)),
    ));
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(m13, &mut reg).unwrap();
    let scripted = Arc::new(ScriptedLlm::new(vec![llm_tool("r1", "read", json!({"path": "none.txt"})), llm_stop("done")]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg))).run(make_agent_task("clock", "FROZEN_CLOCK", BTreeMap::new()), &ctx).await.unwrap();
    let reqs = scripted.recorded_requests();
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());
    let tail0 = reqs[0].messages.iter().rfind(|m| m.role == Role::User).unwrap();
    assert!(tail0.content.contains("[Clock: elapsed 1m/10m · remaining 9m]") && !tail0.content.contains("[SALVAGE_MODE]"));

    elapsed.store(510, Ordering::SeqCst);
    let (mut msgs, mut mask) = (Vec::new(), None);
    let mut mctx = ModelHookContext {
        step: 1, static_system_prefix: "FROZEN_CLOCK", messages: &mut msgs, tools: &[], visible_tool_mask: &mut mask, pinned_constraints: &[], role: "worker",
    };
    OutputCompressorPlugin::default()
        .with_slot_clock(SlotClockConfig::default().with_total_budget_secs(600).with_salvage_threshold_pct(20).with_elapsed_fn(Arc::new(move || elapsed.load(Ordering::SeqCst) as u64)))
        .before_model(&pctx_from_exec(&ctx), &mut mctx)
        .await
        .unwrap();
    assert!(msgs[0].content.contains("[SALVAGE_MODE]"));
}

#[tokio::test]
async fn t1_f11_01_m04_scoped_tried_verifies_event_and_dedups_identical_scope() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("h1");
    let ev = append_tool_pair(&log, "c1", "bash_pty", "sqlmap -u /login", Some(0), false, false).await;
    let r1 = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("login", "sqli", &["' OR 1=1--"], "basic", EvidenceGrade::ScopedTried, &ev, agent.clone())).await.unwrap();
    assert!(r1.recorded && r1.record.command_snapshot.as_deref().unwrap().contains("sqlmap"));
    let r2 = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("login", "sqli", &["' OR 1=1--"], "basic", EvidenceGrade::ScopedTried, &ev, agent)).await.unwrap();
    assert!(!r2.recorded && r2.deduplicated_or_blocked);
}

#[tokio::test]
async fn t1_f11_02_m04_scoped_tried_allows_different_input_scope() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("h1");
    let ev = append_tool_pair(&log, "c1", "bash_pty", "probe", Some(0), false, false).await;
    assert!(plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("login", "sqli", &["a"], "sa", EvidenceGrade::ScopedTried, &ev, agent.clone())).await.unwrap().recorded);
    assert!(plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("login", "sqli", &["b", "c"], "sb", EvidenceGrade::ScopedTried, &ev, agent)).await.unwrap().recorded);
}

#[tokio::test]
async fn t1_f11_03_m04_timeout_or_nonzero_exit_downgrades_to_env_error() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let ev = append_tool_pair(&log, "c-to", "bash_pty", "curl /x", Some(124), true, true).await;
    let res = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("api", "xss", &["<svg>"], "xss1", EvidenceGrade::HardClosed, &ev, AgentId::from_string("h1"))).await.unwrap();
    assert!(res.downgraded_to_env_error && res.record.grade == EvidenceGrade::EnvError);
}

#[tokio::test]
async fn t1_f11_04_m04_new_fact_marks_prior_scoped_tried_reopen_candidate() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("h1");
    let ev = append_tool_pair(&log, "c1", "bash_pty", "probe", Some(0), false, false).await;
    plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("auth", "idor", &["1"], "id1", EvidenceGrade::ScopedTried, &ev, agent.clone())).await.unwrap();
    let fact = plugin.record_fact(store.as_ref(), "fact/x-role", Some("auth"), json!({"header": "X-Role: admin"}), Vec::new(), agent).await.unwrap();
    assert_eq!(fact.reopened_attempt_ids.len(), 1);
    assert_eq!(plugin.snapshot(store.as_ref()).await.unwrap().attempts[0].status, AttemptStatus::ReopenCandidate);
}

#[tokio::test]
async fn t1_f11_05_m04_from_facts_record_before_report_and_dag_html_export() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("exp");
    plugin.record_fact(store.as_ref(), "fact/root", Some("web"), json!({"endpoint": "/admin"}), Vec::new(), agent.clone()).await.unwrap();
    let req = DeliverableWriteRequest {
        id: None, name: "flag".to_owned(), kind: "flag".to_owned(), value: "FLAG{t1_f11_ok}".to_owned(),
        evidence_event_id: None, from_facts: vec!["fact/root".to_owned()], author: agent,
    };
    let (d1, dup1) = plugin.record_deliverable(store.as_ref(), req.clone()).await.unwrap();
    let (d2, dup2) = plugin.record_deliverable(store.as_ref(), req).await.unwrap();
    assert!(!dup1 && dup2 && d1.id == d2.id);
    let board = plugin.snapshot(store.as_ref()).await.unwrap();
    assert!(board.edges.iter().any(|e| e.from == "fact/root" && e.to == d1.id));
    let html = export_dag_html(&board);
    assert!(html.starts_with("<!DOCTYPE html>") && !html.contains("<script src") && !html.contains("https://") && html.contains("FLAG{t1_f11_ok}"));
}

#[tokio::test]
async fn t1_f12_01_subagent_isolates_parent_history_and_returns_structured_refs() {
    let ws = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let parent_log = Arc::new(InMemoryEventLog::new());
    parent_log
        .append(EventEnvelope::new(None, AgentId::from_string("parent"), ExecutorKind::Native, EventPayload::UserInput { content: "TOP_SECRET_PARENT_HISTORY".to_owned(), metadata: BTreeMap::new() }))
        .await
        .unwrap();
    let parent_sess = Arc::new(DefaultSessionState::new(SessionId::new(), parent_log, BudgetLimits::default(), Vec::new()));
    let llm = Arc::new(ScriptedLlm::new(vec![llm_stop("Verified issue at src/main.rs:15.")]));
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), Arc::new(ExecutorRegistry::new()), None)
        .with_runtime_options(
            OrchestratorRuntimeOptions::default()
                .with_native_runtime(NativeSubagentRuntime::new(Arc::clone(&llm) as Arc<dyn LlmProvider>, Arc::new(StdRwLock::new(reg))))
                .with_parent_session(parent_sess),
        );
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), ws.path().to_path_buf());
    let parsed: SubagentOutcome = serde_json::from_str(&SpawnSubagentTool::new(plugin.subagent_delegate()).execute(json!({"task": "Inspect src/main.rs"}), &tctx).await.unwrap().content).unwrap();
    assert!(parsed.file_line_refs.contains(&"src/main.rs:15".to_owned()));
    assert!(llm.recorded_requests()[0].messages.iter().all(|m| !m.content.contains("TOP_SECRET_PARENT_HISTORY")));
}

#[tokio::test]
async fn t1_f12_02_subagent_enforces_12_step_cap_and_25pct_token_slice() {
    let ws = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let parent_sess = Arc::new(DefaultSessionState::new(SessionId::new(), Arc::new(InMemoryEventLog::new()), BudgetLimits { max_steps: 50, max_tokens: 1_000, max_wall_secs: 600 }, Vec::new()));
    parent_sess.record_usage(&TokenUsage { input_tokens: 200, output_tokens: 0, ..Default::default() }).await.unwrap();
    let loop_resps: Vec<_> = (0..15).map(|i| llm_tool(&format!("r-{i}"), "read", json!({"path": "missing.txt"}))).collect();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), Arc::new(ExecutorRegistry::new()), None)
        .with_runtime_options(
            OrchestratorRuntimeOptions::default()
                .with_native_runtime(NativeSubagentRuntime::new(Arc::new(ScriptedLlm::new(loop_resps)), Arc::new(StdRwLock::new(reg))))
                .with_parent_session(parent_sess),
        );
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), ws.path().to_path_buf());
    let parsed: SubagentOutcome = serde_json::from_str(&SpawnSubagentTool::new(plugin.subagent_delegate()).execute(json!({"task": "Loop bounded", "max_steps": 50, "token_budget_pct": 25}), &tctx).await.unwrap().content).unwrap();
    assert!(parsed.aborted && parsed.used_steps <= 12 && parsed.used_tokens <= 200);
}

#[tokio::test]
async fn t1_f12_03_429_rate_limit_tracker_serializes_concurrent_subagents() {
    let ws = TempDir::new().unwrap();
    let (active, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("n1", &["worker"], "ok", 30).with_counters(active, Arc::clone(&peak)))).unwrap();
    let tracker = Arc::new(RateLimitTracker::new());
    tracker.observe_429();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, None).with_rate_limit_tracker(tracker);
    let del = plugin.subagent_delegate();
    let mut set = JoinSet::new();
    for i in 0..3 {
        let (d, p) = (Arc::clone(&del), ws.path().to_path_buf());
        set.spawn(async move {
            let tc = ToolContext::new(SessionId::new(), AgentId::from_string("p"), p);
            d.spawn(&tc, SubagentRequest { task: format!("w-{i}"), executor: "native".to_owned(), strategy: SubagentStrategy::StaticSearch, max_steps: Some(4), max_tokens: None, token_budget_pct: Some(10), compaction_max_tokens: None, target_files: Vec::new(), roster_role: Some("worker".to_owned()), context_notes: None, work_dir: None, max_wall_secs: None, env: Default::default(), model_tier: None, resume_subagent_id: None, branch_group_id: None, cancel_siblings_on_success: false, isolation: Default::default() }).await.unwrap()
        });
    }
    while let Some(res) = set.join_next().await {
        assert!(res.unwrap().serialized_due_to_429);
    }
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn t1_f12_04_three_rosters_and_acp_delegation_work() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let acp_seen = Arc::new(Mutex::new(Vec::new()));
    let sb = Arc::new(MockWorktreeSandbox { provisioned: Arc::new(AtomicUsize::new(0)), torn_down: Arc::new(AtomicUsize::new(0)) });
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("p", &["planner"], "plan", 0))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("w", &["worker", "hunter", "recon"], "{\"findings\":[{\"id\":\"F1\",\"title\":\"ok\",\"claim\":\"Real at Vault.sol:1\"}]}", 0))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("r", &["reviewer"], "LGTM", 0))).unwrap();

    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb)).with_runtime_options(
        OrchestratorRuntimeOptions::default().with_sandbox_provider(sb).with_acp_delegate(Arc::new(MockAcpDelegate { seen: Arc::clone(&acp_seen) })).with_devils_advocate(Arc::new(MockDevilsAdvocate)),
    );
    assert_eq!(plugin.run_roster(RosterExecutionRequest { preset: TeamRosterPreset::DevSquad, goal: "Build".to_owned(), target_files: vec!["src/a.rs".to_owned()], subtasks: Vec::new(), hypothesis_timeout_secs: None, ctf_verifier_command: None }, &ctx).await.unwrap().preset, TeamRosterPreset::DevSquad);
    assert!(plugin.run_roster(RosterExecutionRequest { preset: TeamRosterPreset::AuditWolfpack, goal: "Audit".to_owned(), target_files: vec!["Vault.sol".to_owned()], subtasks: Vec::new(), hypothesis_timeout_secs: None, ctf_verifier_command: None }, &ctx).await.unwrap().falsification_report.is_some());
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), ws.path().to_path_buf());
    let acp_out = SpawnSubagentTool::new(plugin.subagent_delegate()).execute(json!({"task": "Audit", "executor": "acp:codex"}), &tctx).await.unwrap();
    assert!(acp_out.content.contains("codex") && acp_seen.lock().unwrap().len() == 1);
}

#[tokio::test]
async fn t1_f12_05_ctf_strike_short_circuits_sibling_on_m07_verified_flag() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("slow-recon", &["recon"], "scan", 5_000))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("fast-exp", &["worker"], "Captured FLAG{t1_f12_short}", 10))).unwrap();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb));
    let started = Instant::now();
    let res = plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::CtfStrike, goal: "Capture flag".to_owned(), target_files: Vec::new(), subtasks: Vec::new(), hypothesis_timeout_secs: None,
                ctf_verifier_command: Some(VerifierCommand::new("flag_replay", "echo", vec!["FLAG{t1_f12_short}".to_owned()])),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(res.short_circuited && started.elapsed() < Duration::from_secs(2));
    assert_eq!(res.verified_deliverable.unwrap().status, DeliverableStatus::Verified);
}

#[test]
fn t1_f13_01_smart_contract_audit_skill_parses_and_discovers() {
    let skills_dir = builtin_skills_root();
    let raw = fs::read_to_string(skills_dir.join("smart-contract-audit/SKILL.md")).unwrap();
    assert_eq!(parse_skill_md(&raw).unwrap().0.name, "smart-contract-audit");
    let cfg = ProgressiveSkillsConfig { skill_roots: vec![skills_dir.clone()], ..Default::default() };
    assert!(discover_skills(skills_dir.parent().unwrap(), skills_dir.parent().unwrap(), &cfg).skills.contains_key("smart-contract-audit"));
}

#[test]
fn t1_f13_02_smart_contract_audit_documents_heimdall_anvil_forge_and_devils_advocate() {
    let raw = fs::read_to_string(builtin_skills_root().join("smart-contract-audit/SKILL.md")).unwrap();
    for needle in ["heimdall decompile", "--include-sol", "heimdall cfg", "heimdall inspect", "heimdall decode", "anvil --fork-url", "forge test --match-test test_poc_", "Devil's Advocate"] {
        assert!(raw.contains(needle), "missing '{needle}'");
    }
}

#[test]
fn t1_f13_03_ctf_pentest_skill_parses_and_discovers() {
    let skills_dir = builtin_skills_root();
    let raw = fs::read_to_string(skills_dir.join("ctf-pentest/SKILL.md")).unwrap();
    assert_eq!(parse_skill_md(&raw).unwrap().0.name, "ctf-pentest");
    let cfg = ProgressiveSkillsConfig { skill_roots: vec![skills_dir.clone()], ..Default::default() };
    assert!(discover_skills(skills_dir.parent().unwrap(), skills_dir.parent().unwrap(), &cfg).skills.contains_key("ctf-pentest"));
}

#[test]
fn t1_f13_04_ctf_pentest_documents_tactics_multi_session_and_mux_rules() {
    let root = builtin_skills_root();
    let raw = fs::read_to_string(root.join("ctf-pentest/SKILL.md")).unwrap();
    for needle in ["Easy-first", "Bottleneck Salvage", "Stop-loss", "Isomorphism Transfer", "gdb -batch", "r2 -q", "mux_session"] {
        assert!(raw.contains(needle), "missing '{needle}'");
    }
    let diff_ref = fs::read_to_string(root.join("ctf-pentest/references/web-multi-session-diff.md")).unwrap();
    assert!(diff_ref.contains("jar_anon.txt") && diff_ref.contains("jar_user_b.txt"));
}

#[tokio::test]
async fn t1_f13_05_skill_load_loads_both_skills_on_demand_preserving_prefix() {
    let ws = TempDir::new().unwrap();
    let cfg = ProgressiveSkillsConfig { skill_roots: vec![builtin_skills_root()], ..Default::default() };
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(ProgressiveSkillsPlugin::new(cfg)), &mut reg).unwrap();
    let scripted = Arc::new(ScriptedLlm::new(vec![
        llm_tool("s1", "skill_load", json!({"name": "smart-contract-audit", "section": "body"})),
        llm_tool("s2", "skill_load", json!({"name": "ctf-pentest", "section": "body"})),
        llm_stop("loaded"),
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    assert!(engine.run(make_agent_task("load skills", "SYS", BTreeMap::new()), &ctx).await.unwrap().verified);
    let reqs = scripted.recorded_requests();
    assert_eq!(reqs[0].prefix_hash(), reqs[2].prefix_hash());
    assert!(!reqs[0].messages[0].content.contains("heimdall decompile"));
    let blob: String = ctx.event_log.all_events().await.unwrap().iter().filter_map(|e| match &e.payload {
        EventPayload::ToolResult { output, .. } => Some(output.content.as_str()),
        _ => None,
    }).collect();
    assert!(blob.contains("heimdall decompile") && blob.contains("Isomorphism Transfer"));
}
