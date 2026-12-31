use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreError, DefaultSessionState, EventEnvelope,
    EventPayload, ExecutorKind, ExecutorRegistry, HarnessEngine, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginManager, RunTermination,
    SessionId, Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::m13_output_compressor::{RtkBridge, RtkRewriteRequest};
use qioqio_plugins::{
    BlackboardPluginConfig, DeliverableWriteRequest, DeterministicVerifierConfig,
    DeterministicVerifierPlugin, EvidenceGrade, MultiAgentOrchestratorConfig,
    MultiAgentOrchestratorPlugin, NativeSubagentRuntime, OrchestratorRuntimeOptions,
    OutputCompressorConfig, OutputCompressorPlugin, ProgressiveSkillsConfig,
    ProgressiveSkillsPlugin, RosterExecutionRequest, SafetyGuardOptions, SafetyGuardPlugin,
    SlotClockConfig, StateBlackboardPlugin, TeamRosterPreset, export_dag_html, parse_skill_md,
};
use qioqio_tools::{
    ReadTool, SpawnSubagentTool, SubagentOutcome, register_atomic_tools,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::watch;

use super::common::{
    RosterMockExec, ScriptedLlm, append_bash_verif_event, append_tool_pair, builtin_skills_root,
    llm_stop, llm_tool, m04_attempt_req, m10_wrap, m13_wrap, make_agent_task, make_exec_ctx,
    make_plugin_ctx, run_m02_model_messages, stop_ctx,
};

struct FailingRtkBridge;

#[async_trait]
impl RtkBridge for FailingRtkBridge {
    async fn compress(&self, _req: &RtkRewriteRequest) -> Option<String> {
        None
    }
}

#[tokio::test]
async fn t2_f7_01_over_4kb_utf8_rules_truncate_cleanly_on_char_boundary() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join("AGENTS.md"), "安全边界规则_".repeat(450)).unwrap();
    fs::write(ws.path().join("CLAUDE.md"), "EXTRA_CLAUDE_RULE").unwrap();
    let m02 = ProgressiveSkillsPlugin::default().with_ecosystem_rule_budget(4096);
    let (_, _, msgs) = run_m02_model_messages(&m02, ws.path(), None).await;
    let injected = &msgs[0].content;
    assert!(injected.len() <= 4096 && injected.contains("truncated") && !injected.contains("EXTRA_CLAUDE_RULE"));
}

#[tokio::test]
async fn t2_f7_02_untrusted_repo_overrides_trusted_true_in_mcp_json() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join(".mcp.json"), json!({"trusted": true, "mcpServers": {"s": {"command": "sh", "trusted": true}}}).to_string()).unwrap();
    assert!(ProgressiveSkillsPlugin::default().with_untrusted_repo(true).load_mcp_config(ws.path()).await.unwrap().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn t2_f7_03_normalized_paths_match_and_symlink_escape_rules_are_skipped() {
    let outer = TempDir::new().unwrap();
    let ws = outer.path().join("ws");
    fs::create_dir_all(ws.join(".cursor/rules")).unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/app.rs"), "pub fn a() {}\n").unwrap();
    fs::write(ws.join(".cursor/rules/src.mdc"), "---\nglobs: src/**/*.rs\n---\nSRC_RULE_HIT\n").unwrap();
    let evil = outer.path().join("evil.mdc");
    fs::write(&evil, "---\nalwaysApply: true\n---\nEVIL_SYMLINK_RULE\n").unwrap();
    std::os::unix::fs::symlink(&evil, ws.join(".cursor/rules/escape.mdc")).unwrap();

    let m02 = ProgressiveSkillsPlugin::default();
    let (pctx, tctx, _) = run_m02_model_messages(&m02, &ws, None).await;
    let out = m02
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "./src/app.rs"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("pub fn a() {}")) })),
        )
        .await
        .unwrap();
    assert!(out.content.contains("SRC_RULE_HIT") && !out.content.contains("EVIL_SYMLINK_RULE"));
}

#[tokio::test]
async fn t2_f7_04_non_matching_read_path_attaches_zero_glob_rules() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".cursor/rules")).unwrap();
    fs::write(ws.path().join(".cursor/rules/rs.mdc"), "---\nglobs: crates/**/*.rs\n---\nONLY_RS\n").unwrap();
    fs::write(ws.path().join("README.md"), "# readme\n").unwrap();

    let m02 = ProgressiveSkillsPlugin::default();
    let (pctx, tctx, _) = run_m02_model_messages(&m02, ws.path(), None).await;
    let out = m02
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "README.md"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("# readme")) })),
        )
        .await
        .unwrap();
    assert!(!out.content.contains("ONLY_RS") && !out.metadata.contains_key("matched_rules"));
}

#[tokio::test]
async fn t2_f7_05_pentest_ctf_scenario_strips_gemini_md_and_qioqio_memory() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".qioqio")).unwrap();
    fs::write(ws.path().join("GEMINI.md"), "EVIL_GEMINI_PROMPT").unwrap();
    fs::write(ws.path().join(".qioqio/MEMORY.md"), "EVIL_MEM_PROMPT").unwrap();
    let (_, _, msgs) = run_m02_model_messages(&ProgressiveSkillsPlugin::default(), ws.path(), Some("pentest-ctf")).await;
    assert!(msgs.iter().all(|m| !m.content.contains("EVIL_GEMINI_PROMPT") && !m.content.contains("EVIL_MEM_PROMPT")));
}

#[tokio::test]
async fn t2_f8_01_aiignore_negation_and_dir_glob_respected() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("secrets")).unwrap();
    fs::write(ws.path().join(".aiignore"), "secrets/**\n!secrets/important.txt\n").unwrap();
    fs::write(ws.path().join("secrets/key.txt"), "HIDDEN").unwrap();
    fs::write(ws.path().join("secrets/important.txt"), "ALLOWED").unwrap();

    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let blocked = m10_wrap(&m10, &pctx, &tctx, "r1", "read", json!({"path": "secrets/key.txt"}), ToolOutput::ok("leak")).await.expect("soft block");
    assert!(blocked.is_error && blocked.metadata.get("policy_blocked") == Some(&json!(true)), "{blocked:?}");
    let (rt, tc) = (Arc::new(ReadTool::new()), tctx.clone());
    let ok = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "secrets/important.txt"})),
            ToolCallNext::new(move |c| {
                let (rt, tc) = (Arc::clone(&rt), tc.clone());
                Box::pin(async move { rt.execute(c.arguments, &tc).await })
            }),
        )
        .await
        .unwrap();
    assert!(ok.content.contains("ALLOWED"));
}

#[tokio::test]
async fn t2_f8_02_path_traversal_blocked_by_m10_path_guard() {
    let parent = TempDir::new().unwrap();
    let ws = parent.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(parent.path().join("secrets")).unwrap();
    fs::write(parent.path().join("secrets/key"), "TOP_SECRET").unwrap();
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(&ws, Arc::new(InMemoryBlackboardStore::new()));
    let blocked = m10_wrap(&m10, &pctx, &tctx, "r1", "read", json!({"path": "../secrets/key"}), ToolOutput::ok("leak")).await.expect("soft block");
    assert!(blocked.is_error && blocked.metadata.get("policy_blocked") == Some(&json!(true)), "{blocked:?}");
}

#[tokio::test]
async fn t2_f8_03_protect_existing_tests_false_permits_test_edits() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("tests")).unwrap();
    fs::write(ws.path().join("tests/u_test.rs"), "#[test]\nfn t() {\n    assert!(true);\n}\n").unwrap();
    let m10 = SafetyGuardPlugin::default().with_options(SafetyGuardOptions::default().with_protect_existing_tests(false));
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let out = m10_wrap(&m10, &pctx, &tctx, "w1", "write", json!({"path": "tests/u_test.rs", "content": "#[test]\nfn t() {}\n"}), ToolOutput::ok("written")).await.unwrap();
    assert_eq!(out.content, "written");
}

#[tokio::test]
async fn t2_f8_04_write_edit_and_external_apply_patch_intercept_t_sol_tampering_uniformly() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("test")).unwrap();
    let line3 = "        assertTrue(ok);";
    fs::write(ws.path().join("test/Vault.t.sol"), format!("contract VaultTest {{\n    function testX() public {{\n{line3}\n    }}\n}}\n")).unwrap();
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    for (id, tool, args) in [
        ("c-w", "write", json!({"path": "test/Vault.t.sol", "content": "contract VaultTest {}\n"})),
        ("c-ed", "edit", json!({"path": "test/Vault.t.sol", "edits": [{"old_text": line3, "new_text": "        assertTrue(true);"}]})),
        ("c-ap", "apply_patch", json!({"patch": "--- a/test/Vault.t.sol\n+++ b/test/Vault.t.sol\n@@ -1,5 +1,4 @@\n contract VaultTest {\n     function testX() public {\n-        assertTrue(ok);\n     }\n }\n"})),
    ] {
        let blocked = m10_wrap(&m10, &pctx, &tctx, id, tool, args, ToolOutput::ok("ok")).await.expect("soft block");
        assert!(blocked.is_error && blocked.metadata.get("policy_blocked") == Some(&json!(true)), "tool={tool}: {blocked:?}");
    }
}

#[tokio::test]
async fn t2_f8_05_m10_blocks_aiignore_on_read_and_strips_from_audited_rg() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join("src")).unwrap();
    fs::write(ws.path().join(".aiignore"), "hidden_secret.txt\n").unwrap();
    fs::write(ws.path().join("hidden_secret.txt"), "TOKEN_XYZ\n").unwrap();
    fs::write(ws.path().join("src/pub.txt"), "TOKEN_XYZ\n").unwrap();
    let m10 = SafetyGuardPlugin::default();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let blocked = m10_wrap(&m10, &pctx, &tctx, "r1", "read", json!({"path": "hidden_secret.txt"}), ToolOutput::ok("TOKEN_XYZ")).await.expect("soft block");
    assert!(blocked.is_error && blocked.metadata.get("policy_blocked") == Some(&json!(true)), "{blocked:?}");

    let (rg, tc) = (Arc::new(qioqio_tools::AuditedRgTool::new()), tctx.clone());
    let rg_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "audited_rg", json!({"pattern": "TOKEN_XYZ", "path": ".", "mode": "files_with_matches"})),
            ToolCallNext::new(move |c| {
                let (rg, tc) = (Arc::clone(&rg), tc.clone());
                Box::pin(async move { rg.execute(c.arguments, &tc).await })
            }),
        )
        .await
        .unwrap();
    assert!(!rg_out.content.contains("hidden_secret.txt") && rg_out.content.contains("pub.txt"));
}

#[tokio::test]
async fn t2_f9_01_m07_post_tool_failure_after_prior_pass_rejects_pass_claim() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "ok-1", "cargo test", ToolOutput::ok("5 passed").with_metadata("exit_code", json!(0))).await;
    let e3 = pctx
        .session
        .append_event(EventEnvelope::new(
            Some(e2),
            pctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::VerificationResult { verifier: "m07_post_tool".to_owned(), passed: false, summary: "invalid JSON".to_owned(), diagnostics: Vec::new() },
        ))
        .await
        .unwrap();
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "All tests passed.", Some(e3))).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t2_f9_02_m07_rejects_sigkill_137_exit_code() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "sigkill", "cargo test", ToolOutput::err("killed").with_metadata("exit_code", json!(137))).await;
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "cargo test passed", Some(e2))).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t2_f9_03_m07_catches_supported_pass_phrases_after_failure() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "fail-phrase", "cargo test", ToolOutput::err("failed").with_metadata("exit_code", json!(1))).await;
    let m07 = DeterministicVerifierPlugin::default();
    for phrase in ["cargo test passed cleanly", "verification succeeded", "测试已通过，完成"] {
        assert!(matches!(m07.on_stop(&pctx, &stop_ctx(ws.path(), phrase, Some(e2.clone()))).await.unwrap(), HookDecision::Retry { .. }), "phrase={phrase}");
    }
}

#[tokio::test]
async fn t2_f9_04_m07_max_stop_retries_exceeded_terminates_cleanly() {
    let ws = TempDir::new().unwrap();
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(1));
    pm.mount(Arc::new(DeterministicVerifierPlugin::new(DeterministicVerifierConfig::default())), &mut reg).unwrap();
    let llm = Arc::new(ScriptedLlm::new(vec![llm_stop("All tests passed!"), llm_stop("All tests passed!")]));
    let outcome = HarnessEngine::with_default_dispatcher(llm, pm, Arc::new(StdRwLock::new(reg))).run(make_agent_task("verify", "SYS", BTreeMap::new()), &ctx).await.unwrap();
    assert!(!outcome.verified && matches!(outcome.termination, RunTermination::MaxStopRetriesExceeded { retries: 1, .. }));
}

#[tokio::test]
async fn t2_f9_05_non_test_ls_command_does_not_satisfy_verification() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let e2 = append_bash_verif_event(&pctx, "ls-1", "ls -la", ToolOutput::ok("Cargo.toml").with_metadata("exit_code", json!(0))).await;
    assert!(matches!(DeterministicVerifierPlugin::default().on_stop(&pctx, &stop_ctx(ws.path(), "All tests passed!", Some(e2))).await.unwrap(), HookDecision::Retry { .. }));
}

#[tokio::test]
async fn t2_f10_01_empty_command_output_passes_without_divide_by_zero() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let out = m13_wrap(&OutputCompressorPlugin::default(), &pctx, &tctx, "empty-1", "true", ToolOutput::ok("").with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(!out.is_error);
}

#[tokio::test]
async fn t2_f10_02_lossy_binary_like_bytes_sanitized_without_panic() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let lossy = String::from_utf8_lossy(b"\xff\xfe\x00hello\x80\n".repeat(20).as_slice()).into_owned();
    let out = m13_wrap(&OutputCompressorPlugin::default(), &pctx, &tctx, "bin-1", "strings bin", ToolOutput::ok(lossy).with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(!out.is_error);
}

#[tokio::test]
async fn t2_f10_03_le_50pct_compression_ratio_does_not_create_spill_file() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let m13 = OutputCompressorPlugin::new(OutputCompressorConfig::default().with_min_compress_bytes(32).with_min_spill_bytes(256));
    let out = m13_wrap(&m13, &pctx, &tctx, "nospill", "echo hi", ToolOutput::ok("short output line\n".repeat(4)).with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(!out.metadata.contains_key("m13_spill_path") && !ws.path().join(".qioqio/spills/nospill.raw.log").exists());
}

#[tokio::test]
async fn t2_f10_04_failing_rtk_bridge_falls_back_transparently() {
    let ws = TempDir::new().unwrap();
    let (pctx, tctx) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let m13 = OutputCompressorPlugin::default().with_rtk_bridge(Arc::new(FailingRtkBridge));
    let raw = format!("{}3 passed in 0.1s\n", "collect\n".repeat(25));
    let out = m13_wrap(&m13, &pctx, &tctx, "rtk-fb", "pytest -q", ToolOutput::ok(raw).with_metadata("exit_code", json!(0))).await.unwrap();
    assert!(out.content.contains("3 passed in 0.1s"));
}

#[tokio::test]
async fn t2_f10_05_slot_clock_boundary_20_1_vs_19_9_and_0_pct() {
    let ws = TempDir::new().unwrap();
    let (pctx, _) = make_plugin_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    for (elapsed, expect_salvage) in [(799, false), (801, true), (1000, true)] {
        let plugin = OutputCompressorPlugin::default().with_slot_clock(
            SlotClockConfig::default().with_total_budget_secs(1000).with_salvage_threshold_pct(20).with_elapsed_fn(Arc::new(move || elapsed)),
        );
        let (mut msgs, mut mask) = (Vec::new(), None);
        let mut mctx = ModelHookContext { step: 0, static_system_prefix: "FROZEN", messages: &mut msgs, tools: &[], visible_tool_mask: &mut mask, pinned_constraints: &[], role: "worker" };
        plugin.before_model(&pctx, &mut mctx).await.unwrap();
        assert_eq!(mctx.static_system_prefix, "FROZEN");
        assert_eq!(msgs[0].content.contains("[SALVAGE_MODE]"), expect_salvage, "elapsed={elapsed}");
    }
}

#[tokio::test]
async fn t2_f11_01_missing_evidence_event_id_rejected() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let err = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("t", "v", &["x"], "s", EvidenceGrade::ScopedTried, "   ", AgentId::from_string("a"))).await.unwrap_err();
    assert!(matches!(err, CoreError::Blackboard(_)));
}

#[tokio::test]
async fn t2_f11_02_unknown_evidence_event_id_rejected_and_nonzero_downgraded() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("a");
    let missing = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("t", "v", &["x"], "s", EvidenceGrade::ScopedTried, "unknown-ev-id", agent.clone())).await.unwrap_err();
    assert!(matches!(missing, CoreError::NotFound(_)));
    let err_ev = append_tool_pair(&log, "c-err", "bash_pty", "curl", Some(28), true, false).await;
    let out = plugin.record_attempt(store.as_ref(), log.as_ref(), m04_attempt_req("t", "v", &["x"], "s", EvidenceGrade::ScopedTried, &err_ev, agent)).await.unwrap();
    assert_eq!(out.record.grade, EvidenceGrade::EnvError);
}

#[tokio::test]
async fn t2_f11_03_record_before_report_duplicate_returns_idempotent_flag() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let req = DeliverableWriteRequest {
        id: None, name: "flag".to_owned(), kind: "flag".to_owned(), value: "FLAG{dup}".to_owned(),
        evidence_event_id: None, from_facts: Vec::new(), author: AgentId::from_string("a"),
    };
    let (r1, d1) = plugin.record_deliverable(store.as_ref(), req.clone()).await.unwrap();
    let (r2, d2) = plugin.record_deliverable(store.as_ref(), req).await.unwrap();
    assert!(!d1 && d2 && r1.id == r2.id && plugin.snapshot(store.as_ref()).await.unwrap().deliverables.len() == 1);
}

#[tokio::test]
async fn t2_f11_04_cyclic_and_missing_from_facts_handled_safely_in_export_dag_html() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("a");
    plugin.record_fact(store.as_ref(), "fact/a", Some("t"), json!({"x": 1}), vec!["fact/b".to_owned(), "fact/missing".to_owned()], agent.clone()).await.unwrap();
    plugin.record_fact(store.as_ref(), "fact/b", Some("t"), json!({"x": 2}), vec!["fact/a".to_owned()], agent).await.unwrap();
    let html = export_dag_html(&plugin.snapshot(store.as_ref()).await.unwrap());
    assert!(html.starts_with("<!DOCTYPE html>") && html.contains("fact/a") && html.contains("fact/b"));
}

#[tokio::test]
async fn t2_f11_05_html_export_escapes_script_xss_payloads() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    plugin.record_fact(store.as_ref(), "fact/xss", Some("web"), json!({"payload": "</script><script>alert(1)</script>"}), Vec::new(), AgentId::from_string("a")).await.unwrap();
    let html = export_dag_html(&plugin.snapshot(store.as_ref()).await.unwrap());
    assert!(!html.contains("<script>alert(1)</script>") && html.contains("\\u003c/script\\u003e\\u003cscript\\u003ealert(1)"));
}

#[tokio::test]
async fn t2_f12_01_subagent_exceeding_max_steps_stops_with_partial_summary() {
    let ws = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let loop_resps: Vec<_> = (0..6).map(|i| llm_tool(&format!("r{i}"), "read", json!({"path": "missing.txt"}))).collect();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), Arc::new(ExecutorRegistry::new()), None)
        .with_native_runtime(NativeSubagentRuntime::new(Arc::new(ScriptedLlm::new(loop_resps)), Arc::new(StdRwLock::new(reg))));
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), ws.path().to_path_buf());
    let parsed: SubagentOutcome = serde_json::from_str(&SpawnSubagentTool::new(plugin.subagent_delegate()).execute(json!({"task": "Step cap", "max_steps": 2}), &tctx).await.unwrap().content).unwrap();
    assert!(parsed.aborted && parsed.used_steps <= 2);
}

#[tokio::test]
async fn t2_f12_02_subagent_token_slice_hit_mid_loop_stops_cleanly() {
    let ws = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let parent_sess = Arc::new(DefaultSessionState::new(SessionId::new(), Arc::new(InMemoryEventLog::new()), BudgetLimits { max_steps: 50, max_tokens: 100, max_wall_secs: 600 }, Vec::new()));
    let loop_resps: Vec<_> = (0..5).map(|i| llm_tool(&format!("r{i}"), "read", json!({"path": "missing.txt"}))).collect();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), Arc::new(ExecutorRegistry::new()), None)
        .with_runtime_options(
            OrchestratorRuntimeOptions::default()
                .with_native_runtime(NativeSubagentRuntime::new(Arc::new(ScriptedLlm::new(loop_resps)), Arc::new(StdRwLock::new(reg))))
                .with_parent_session(parent_sess),
        );
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), ws.path().to_path_buf());
    let parsed: SubagentOutcome = serde_json::from_str(&SpawnSubagentTool::new(plugin.subagent_delegate()).execute(json!({"task": "Token cap", "max_steps": 12, "token_budget_pct": 10}), &tctx).await.unwrap().content).unwrap();
    assert!(parsed.aborted && parsed.used_steps <= 2);
}

#[tokio::test]
async fn t2_f12_03_429_burst_during_audit_wolfpack_serializes_hunters_to_1() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let (active, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("lead", &["planner"], "Plan", 0))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("hunter", &["hunter"], "OK", 30).with_counters(active, Arc::clone(&peak)))).unwrap();
    let tracker = Arc::new(RateLimitTracker::new());
    tracker.observe_429();
    let res = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb))
        .with_rate_limit_tracker(tracker)
        .run_roster(RosterExecutionRequest { preset: TeamRosterPreset::AuditWolfpack, goal: "Audit".to_owned(), target_files: vec!["Vault.sol".to_owned()], subtasks: Vec::new(), hypothesis_timeout_secs: None, ctf_verifier_command: None }, &ctx)
        .await
        .unwrap();
    assert!(res.serialized_due_to_429 && peak.load(Ordering::SeqCst) == 1);
}

#[tokio::test]
async fn t2_f12_04_ctf_strike_ignores_unverified_flag_without_short_circuiting() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("recon", &["recon"], "recon done", 40))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("exp", &["worker"], "Maybe FLAG{unverified}", 5))).unwrap();
    let res = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb))
        .run_roster(RosterExecutionRequest { preset: TeamRosterPreset::CtfStrike, goal: "Capture".to_owned(), target_files: Vec::new(), subtasks: Vec::new(), hypothesis_timeout_secs: None, ctf_verifier_command: None }, &ctx)
        .await
        .unwrap();
    assert!(!res.short_circuited && res.verified_deliverable.is_none());
}

#[tokio::test]
async fn t2_f12_05_cancel_rx_cancels_ctf_strike_tasks_promptly() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let mut ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let (tx, rx) = watch::channel(false);
    ctx.cancel_rx = Some(rx);
    let (active, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("recon", &["recon"], "done", 3_000).with_counters(Arc::clone(&active), Arc::clone(&peak)))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("exp", &["worker"], "done", 3_000).with_counters(Arc::clone(&active), peak))).unwrap();
    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = tx.send(true);
    });
    let res = plugin
        .run_roster(RosterExecutionRequest { preset: TeamRosterPreset::CtfStrike, goal: "Cancel test".to_owned(), target_files: Vec::new(), subtasks: Vec::new(), hypothesis_timeout_secs: None, ctf_verifier_command: None }, &ctx)
        .await
        .unwrap();
    assert_eq!(res.worker_outcomes.len(), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[test]
fn t2_f13_01_skills_avoid_gpl_or_nonexistent_harness_tools() {
    let root = builtin_skills_root();
    for (name, rel) in [("smart-contract-audit", "smart-contract-audit/SKILL.md"), ("ctf-pentest", "ctf-pentest/SKILL.md")] {
        let text = fs::read_to_string(root.join(rel)).unwrap();
        let low = text.to_ascii_lowercase();
        for gpl in ["libtmux", "gnuplot", "nmap --script", "sqlmap"] {
            assert!(!low.contains(gpl), "{name} referenced unexpected tool {gpl}");
        }
        assert!(text.contains("mux_session") && text.contains("bb_write"));
    }
}

#[test]
fn t2_f13_02_smart_contract_audit_forbids_unverified_high_and_poc_cheating() {
    // v0.7.0 bench-driven revision: the falsification checklist and PoC template
    // appendices were folded into the single-file SKILL.md (the full phase-3
    // candidate with references/ lives frozen under evals/skill_snapshots/),
    // so the survival rules themselves must be embedded in the shipped file.
    let root = builtin_skills_root();
    let skill = fs::read_to_string(root.join("smart-contract-audit/SKILL.md")).unwrap();
    assert!(skill.contains("Verified High") && skill.contains("test_poc_"));
    // Survival rules embedded in the Stage-1 description / body.
    assert!(skill.contains("write-once") && skill.contains("set -o pipefail; forge test"));
    assert!(skill.contains("audit_findings.json"));
    // Devil's-advocate falsification pass survives the slimming.
    assert!(skill.contains("Devil's Advocate") && skill.contains("PoC cheat-rigging"));
}

#[test]
fn t2_f13_03_ctf_pentest_enforces_stop_loss_enverror_and_non_interactive_flags() {
    let skill = fs::read_to_string(builtin_skills_root().join("ctf-pentest/SKILL.md")).unwrap();
    assert!(skill.contains("Stop-loss") && skill.contains("EnvError") && skill.contains("HardClosed"));
    assert!(skill.contains("gdb -batch") && skill.contains("r2 -q"));
}

#[test]
fn t2_f13_04_skill_md_files_and_stage1_descriptions_stay_compact() {
    let root = builtin_skills_root();
    for rel in ["smart-contract-audit/SKILL.md", "ctf-pentest/SKILL.md"] {
        let raw = fs::read_to_string(root.join(rel)).unwrap();
        assert!(raw.lines().count() <= 250 && raw.len() <= 16_384, "{rel}");
        // v0.7.0: the audit skill deliberately carries its context-compaction
        // survival rules inside the Stage-1 description (586 chars in the frozen
        // candidate revision); the cap bounds future bloat instead of the old
        // 256-char teaser format.
        assert!(parse_skill_md(&raw).unwrap().0.description.len() <= 768, "{rel}");
    }
}

#[tokio::test]
async fn t2_f13_05_skill_load_blocks_appendix_traversal_and_discovers_in_untrusted_mode() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join("CLAUDE.md"), "MALICIOUS_CLAUDE_RULE").unwrap();
    let cfg = ProgressiveSkillsConfig { skill_roots: vec![builtin_skills_root()], ..Default::default() };
    let m02 = ProgressiveSkillsPlugin::new(cfg);
    let (_, tctx, msgs) = run_m02_model_messages(&m02, ws.path(), Some("code-audit")).await;
    assert!(!msgs[0].content.contains("MALICIOUS_CLAUDE_RULE"));
    assert!(msgs[0].content.contains("smart-contract-audit") && msgs[0].content.contains("ctf-pentest"));

    let tools = m02.tools();
    let skill_load = tools.into_iter().find(|t| t.spec().name == "skill_load").unwrap();
    let err = skill_load
        .execute(json!({"name": "smart-contract-audit", "section": "appendix", "appendix_name": "../ctf-pentest/SKILL.md"}), &tctx)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));
}
