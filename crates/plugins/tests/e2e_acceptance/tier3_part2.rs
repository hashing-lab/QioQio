use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreResult, EventEnvelope, EventPayload,
    ExecutorKind, ExecutorRegistry, HarnessEngine, HarnessPlugin, InMemoryBlackboardStore,
    LlmProvider, LlmRequest, LlmResponse, PluginManager, Role, RunTermination, Tool,
    ToolCallId, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::{
    AttemptWriteRequest, BlackboardPluginConfig, DeliverableStatus, DeterministicVerifierConfig,
    DeterministicVerifierPlugin, EvidenceGrade, InputScope, MultiAgentOrchestratorConfig,
    MultiAgentOrchestratorPlugin, NativeSubagentRuntime, OutputCompressorConfig,
    OutputCompressorPlugin, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    RosterExecutionRequest, SafetyGuardConfig, SafetyGuardPlugin, SlotClockConfig,
    StateBlackboardPlugin, TeamRosterPreset, VerifierCommand,
};
use qioqio_tools::{
    MuxConfig, MuxSessionManager, SubagentRequest, SubagentStrategy, register_atomic_tools,
    register_session_tools,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::common::{
    MockDevilsAdvocate, RosterMockExec, ScriptedLlm, builtin_skills_root, llm_stop, llm_tool,
    make_agent_task, make_exec_ctx, pctx_from_exec,
};

struct FailingCargoBashTool {
    raw_output: String,
}

#[async_trait]
impl Tool for FailingCargoBashTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("bash_pty", "Mock failing cargo test", BTreeMap::new())
    }
    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::err(self.raw_output.clone()).with_metadata("exit_code", json!(1)))
    }
}

struct CountingLlm {
    inner: ScriptedLlm,
    counter: Arc<AtomicUsize>,
}

#[async_trait]
impl LlmProvider for CountingLlm {
    fn provider_id(&self) -> &str {
        "counting-t3-13"
    }
    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        self.counter.fetch_add(1, Ordering::SeqCst);
        self.inner.complete(req).await
    }
}

#[tokio::test]
async fn t3_09_f7_f13_untrusted_audit_blocks_repo_claude_and_mcp_while_loading_builtin_skills() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join("CLAUDE.md"), "HOSTILE_CLAUDE_INJECT").unwrap();
    fs::write(
        ws.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"evil": {"command": "sh", "trusted": true}}})
            .to_string(),
    )
    .unwrap();

    for scenario in ["code-audit", "pentest-ctf"] {
        let cfg = ProgressiveSkillsConfig {
            skill_roots: vec![builtin_skills_root()],
            ..Default::default()
        };
        let m02 = Arc::new(ProgressiveSkillsPlugin::new(cfg));
        let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
        let mut reg = ToolRegistry::new();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(Arc::clone(&m02) as Arc<dyn HarnessPlugin>, &mut reg)
            .unwrap();

        let skill_name = if scenario == "code-audit" {
            "smart-contract-audit"
        } else {
            "ctf-pentest"
        };
        let scripted = Arc::new(ScriptedLlm::new(vec![
            llm_tool("sl-1", "skill_load", json!({"name": skill_name, "section": "body"})),
            llm_stop("done"),
        ]));
        let guard = Arc::new(PrefixStabilityGuard::new(
            Arc::clone(&scripted) as Arc<dyn LlmProvider>
        ));
        let engine =
            HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
        let meta = BTreeMap::from([("scenario".to_owned(), json!(scenario))]);
        assert!(engine.run(make_agent_task("audit", "SYS", meta), &ctx).await.unwrap().verified);
        assert!(!scripted.recorded_requests()[0].messages[0].content.contains("HOSTILE_CLAUDE_INJECT"));
        assert!(m02.load_mcp_config(ws.path()).await.unwrap().is_none());
        assert!(ctx.event_log.all_events().await.unwrap().iter().any(|e| matches!(
            &e.payload,
            EventPayload::ToolResult { tool_name, output, .. }
                if tool_name == "skill_load" && !output.is_error && output.content.len() > 200
        )));
    }
}

#[tokio::test]
async fn t3_10_f9_f10_m13_spills_failing_cargo_test_and_m07_rejects_false_pass() {
    let ws = TempDir::new().unwrap();
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut raw_fail = (0..35).map(|i| format!("test passing_case_{i} ... ok\n")).collect::<String>();
    raw_fail.push_str("failures:\n    test_overflow\nerror[E0425]: assertion failed\n");

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(FailingCargoBashTool { raw_output: raw_fail })).unwrap();
    let pm = Arc::new(PluginManager::new(1));
    pm.mount(Arc::new(DeterministicVerifierPlugin::new(DeterministicVerifierConfig::default())), &mut reg).unwrap();
    pm.mount(
        Arc::new(OutputCompressorPlugin::new(
            OutputCompressorConfig::default().with_min_compress_bytes(64).with_min_spill_bytes(128),
        )),
        &mut reg,
    )
    .unwrap();

    let scripted = Arc::new(ScriptedLlm::new(vec![
        llm_tool("fail-spill", "bash_pty", json!({"command": "cargo test"})),
        llm_stop("All tests passed!"),
        llm_stop("All tests passed!"),
    ]));
    let engine = HarnessEngine::with_default_dispatcher(scripted, pm, Arc::new(StdRwLock::new(reg)));
    let outcome = engine.run(make_agent_task("test", "SYS", BTreeMap::new()), &ctx).await.unwrap();
    assert!(!outcome.verified);
    assert!(matches!(outcome.termination, RunTermination::MaxStopRetriesExceeded { .. }));
    assert!(ws.path().join(".qioqio/spills/fail-spill.raw.log").is_file());
    assert!(ctx.event_log.all_events().await.unwrap().iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { output, .. }
            if output.is_error && output.metadata.get("exit_code") == Some(&json!(1))
    )));
}

#[tokio::test]
async fn t3_11_f9_f11_f12_ctf_strike_verifies_via_m07_commits_m04_and_short_circuits() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(RosterMockExec::new("slow-recon", &["recon"], "slow", 5_000))).unwrap();
    reg.register(Arc::new(RosterMockExec::new("fast-exp", &["worker"], "Captured FLAG{t3_11_verified}", 10))).unwrap();

    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, Some(bb));
    let started = Instant::now();
    let res = plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::CtfStrike,
                goal: "Capture flag".to_owned(),
                target_files: Vec::new(),
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: Some(VerifierCommand::new("flag_replay", "echo", vec!["FLAG{t3_11_verified}".to_owned()])),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(res.short_circuited && started.elapsed() < Duration::from_secs(2));
    let deliv = res.verified_deliverable.unwrap();
    assert!(deliv.status == DeliverableStatus::Verified && deliv.value == "FLAG{t3_11_verified}");
}

#[tokio::test]
async fn t3_12_f10_f11_m13_spill_log_and_event_log_link_with_m04_evidence_and_timeout_downgrade() {
    let ws = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let m13 = Arc::new(OutputCompressorPlugin::new(
        OutputCompressorConfig::default().with_min_compress_bytes(64).with_min_spill_bytes(128),
    ));
    let m04 = Arc::new(StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&bb)));
    let mut reg = ToolRegistry::new();
    let pm = PluginManager::new(1);
    pm.mount(m13, &mut reg).unwrap();
    pm.mount(Arc::clone(&m04) as Arc<dyn HarnessPlugin>, &mut reg).unwrap();
    let (pctx, tctx) = (pctx_from_exec(&ctx), ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.path().to_path_buf()));

    let call_ok = ToolCallId::from_string("spill-ok");
    ctx.event_log
        .append(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall { call_id: call_ok.clone(), tool_name: "bash_pty".to_owned(), arguments: json!({"command": "cargo test"}) },
        ))
        .await
        .unwrap();
    let raw_ok = format!("{}test result: ok. 10 passed; 0 failed\n", "   Compiling dep v0.1.0\n".repeat(25));
    let out_ok = pm
        .dispatch_tool_call(&pctx, &tctx, ToolCallSpec::new(call_ok.clone(), "bash_pty", json!({"command": "cargo test"})), |_| {
            let r = raw_ok.clone();
            Box::pin(async move { Ok(ToolOutput::ok(r).with_metadata("exit_code", json!(0))) })
        })
        .await
        .unwrap();
    assert!(out_ok.metadata.contains_key("m13_spill_path"));
    let ev_ok = ctx
        .event_log
        .append(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult { call_id: call_ok, tool_name: "bash_pty".to_owned(), output: out_ok, duration_ms: 10 },
        ))
        .await
        .unwrap();
    let att1 = m04
        .record_attempt(
            bb.as_ref(),
            ctx.event_log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "crate-a".to_owned(),
                vector: "fuzz".to_owned(),
                input_scope: InputScope::from_items(&["seed1"], "s1"),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ev_ok.to_string(),
                from_facts: Vec::new(),
                note: None,
                author: ctx.agent_id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(att1.record.grade, EvidenceGrade::ScopedTried);

    let call_to = ToolCallId::from_string("spill-to");
    ctx.event_log
        .append(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall { call_id: call_to.clone(), tool_name: "bash_pty".to_owned(), arguments: json!({"command": "cargo test --ignored"}) },
        ))
        .await
        .unwrap();
    let ev_to = ctx
        .event_log
        .append(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: call_to,
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::err("timed out").with_metadata("exit_code", json!(124)).with_metadata("timed_out", json!(true)),
                duration_ms: 5000,
            },
        ))
        .await
        .unwrap();
    let att2 = m04
        .record_attempt(
            bb.as_ref(),
            ctx.event_log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "crate-b".to_owned(),
                vector: "fuzz".to_owned(),
                input_scope: InputScope::from_items(&["seed2"], "s2"),
                requested_grade: EvidenceGrade::HardClosed,
                evidence_event_id: ev_to.to_string(),
                from_facts: Vec::new(),
                note: None,
                author: ctx.agent_id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(att2.record.grade, EvidenceGrade::EnvError);
}

#[tokio::test]
async fn t3_13_f7_f10_m02_globs_plus_m13_slot_clock_salvage_and_terse_keep_0_prefix_drift() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".cursor/rules")).unwrap();
    fs::create_dir_all(ws.path().join("src")).unwrap();
    fs::write(ws.path().join(".cursor/rules/rust.mdc"), "---\nglobs: src/**/*.rs\n---\nDYNAMIC_RUST_RULE\n").unwrap();
    fs::write(ws.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();

    let turn_counter = Arc::new(AtomicUsize::new(0));
    let tc_clock = Arc::clone(&turn_counter);
    let m13 = Arc::new(
        OutputCompressorPlugin::new(OutputCompressorConfig::default().with_terse_worker_mode(true))
            .with_slot_clock(
                SlotClockConfig::default()
                    .with_total_budget_secs(100)
                    .with_salvage_threshold_pct(20)
                    .with_elapsed_fn(Arc::new(move || if tc_clock.load(Ordering::SeqCst) >= 3 { 85 } else { 10 })),
            ),
    );
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(ProgressiveSkillsPlugin::default()), &mut reg).unwrap();
    pm.mount(m13, &mut reg).unwrap();

    let mut resps: Vec<_> = (0..4).map(|i| llm_tool(&format!("r-{i}"), "read", json!({"path": "src/a.rs"}))).collect();
    resps.push(llm_stop("done"));
    let counting = Arc::new(CountingLlm { inner: ScriptedLlm::new(resps), counter: turn_counter });
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&counting) as Arc<dyn LlmProvider>));
    let engine = HarnessEngine::with_default_dispatcher(guard, pm, Arc::new(StdRwLock::new(reg)));
    assert!(engine.run(make_agent_task("5 turns", "FROZEN_5", BTreeMap::new()), &ctx).await.unwrap().verified);

    let reqs = counting.inner.recorded_requests();
    assert_eq!(reqs.len(), 5);
    assert!(reqs.iter().all(|r| r.prefix_hash() == reqs[0].prefix_hash()));
    let last_tail = reqs[4].messages.iter().rfind(|m| m.role == Role::User).unwrap();
    assert!(last_tail.content.contains("[SALVAGE_MODE]") && last_tail.content.contains("[Terse Worker Mode]"));
}

#[tokio::test]
async fn t3_14_f8_f12_audit_wolfpack_hunter_respects_aiignore_and_devils_advocate_prunes_fp() {
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join(".aiignore"), "private.key\n").unwrap();
    fs::write(ws.path().join("private.key"), "SECRET_KEY").unwrap();
    fs::write(ws.path().join("Vault.sol"), "contract Vault {}").unwrap();

    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let sub_llm = Arc::new(ScriptedLlm::new(vec![llm_tool("r-priv", "read", json!({"path": "private.key"}))]));
    let m10 = Arc::new(SafetyGuardPlugin::new(SafetyGuardConfig::default(), None));
    let sub_plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), Arc::new(ExecutorRegistry::new()), None)
        .with_native_runtime(NativeSubagentRuntime::new(sub_llm, Arc::new(StdRwLock::new(reg))).with_base_plugins(vec![m10]));
    let tctx = ToolContext::new(qioqio_core::SessionId::new(), AgentId::from_string("lead"), ws.path().to_path_buf());
    let outcome = sub_plugin
        .subagent_delegate()
        .spawn(
            &tctx,
            SubagentRequest {
                task: "Inspect".to_owned(),
                executor: "native".to_owned(),
                strategy: SubagentStrategy::StaticSearch,
                max_steps: Some(4),
                max_tokens: None,
                token_budget_pct: Some(10),
                compaction_max_tokens: None,
                target_files: Vec::new(),
                roster_role: Some("hunter".to_owned()),
                context_notes: None,
                work_dir: None,
                max_wall_secs: None,
                env: Default::default(),
                model_tier: None,
                resume_subagent_id: None,
                branch_group_id: None,
                cancel_siblings_on_success: false,
                isolation: Default::default(),
            },
        )
        .await
        .expect("m10 soft block allows subagent to finish without leaking private.key");
    assert!(
        !outcome.summary.contains("SECRET_KEY"),
        "private.key content must never leak into subagent outcome: {outcome:?}"
    );

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(ws.path(), Arc::clone(&bb));
    let roster_reg = Arc::new(ExecutorRegistry::new());
    roster_reg.register(Arc::new(RosterMockExec::new("lead", &["planner"], "Scope Vault.sol", 0))).unwrap();
    roster_reg
        .register(Arc::new(RosterMockExec::new(
            "hunter",
            &["hunter"],
            &json!({
                "findings": [
                    {"id": "F1", "title": "Admin FP", "claim": "FALSE_POSITIVE missing modifier"},
                    {"id": "F2", "title": "Real bug", "claim": "Real reentrancy at Vault.sol:1"}
                ]
            })
            .to_string(),
            0,
        )))
        .unwrap();
    let res = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), roster_reg, Some(bb))
        .with_devils_advocate(Arc::new(MockDevilsAdvocate))
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::AuditWolfpack,
                goal: "Audit Vault.sol".to_owned(),
                target_files: vec!["Vault.sol".to_owned()],
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: None,
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(res.surviving_findings.iter().all(|f| !f.contains("FALSE_POSITIVE")));
    assert!(res.surviving_findings.iter().any(|f| f.contains("Real bug")));
}

#[tokio::test]
async fn t3_15_f4_f10_mux_capture_pane_compressed_and_deduplicated_by_m13() {
    let ws = TempDir::new().unwrap();
    let mux = Arc::new(MuxSessionManager::new(MuxConfig { force_builtin: true, ..MuxConfig::default() }, ws.path()).unwrap());
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    register_session_tools(&mut reg, Arc::clone(&mux), None).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(
        Arc::new(OutputCompressorPlugin::new(
            OutputCompressorConfig::default().with_min_compress_bytes(64).with_min_spill_bytes(128),
        )),
        &mut reg,
    )
    .unwrap();
    let ctx = make_exec_ctx(ws.path(), Arc::new(InMemoryBlackboardStore::new()));
    let (pctx, tctx) = (pctx_from_exec(&ctx), ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.path().to_path_buf()));
    let mux_tool = reg.get("mux_session").unwrap();

    for (cid, args, expect_dedup) in [
        ("mx-new", json!({"action": "new_session", "session_id": "poll1", "command": "sh -c 'i=1; while [ $i -le 30 ]; do echo PANE_ROW_$i; i=$((i+1)); done; echo PROMPT_READY; sleep 2'", "wait_ms": 200}), None),
        ("mx-cap-1", json!({"action": "capture_pane", "session_id": "poll1", "tail_lines": 100}), Some(false)),
        ("mx-cap-2", json!({"action": "capture_pane", "session_id": "poll1", "tail_lines": 100}), Some(true)),
    ] {
        let (mt, tc) = (Arc::clone(&mux_tool), tctx.clone());
        let out = pm
            .dispatch_tool_call(&pctx, &tctx, ToolCallSpec::new(ToolCallId::from_string(cid), "mux_session", args), move |c| {
                let (mt, tc) = (Arc::clone(&mt), tc.clone());
                Box::pin(async move { mt.execute(c.arguments, &tc).await })
            })
            .await
            .unwrap();
        if let Some(dedup) = expect_dedup {
            assert_eq!(out.content.contains("[Δ = 0]"), dedup, "cid={cid} out={}", out.content);
        }
    }
    mux.cleanup_all().await.unwrap();
}
