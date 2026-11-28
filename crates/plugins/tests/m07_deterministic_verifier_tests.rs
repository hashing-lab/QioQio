use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BudgetLimits, CoreResult, DefaultSessionState, EventEnvelope,
    EventPayload, ExecutionContext, ExecutorKind, FinishReason, HarnessEngine, HarnessPlugin,
    HookDecision, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    PluginContext, PluginManager, RunTermination, SessionId, SessionState, StopContext,
    TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_plugins::m07_deterministic_verifier::{
    DeterministicVerifierConfig, DeterministicVerifierOptions, DeterministicVerifierPlugin,
    PLUGIN_ID, VerifierCommand, claims_verification_pass, run_commands_report,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct WriteBadJsonTool;

#[async_trait]
impl Tool for WriteBadJsonTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("write", "Writes file", BTreeMap::new())
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let rel = args.get("path").and_then(Value::as_str).unwrap();
        let content = args.get("content").and_then(Value::as_str).unwrap();
        let target = ctx.work_dir.join(rel);
        std::fs::write(&target, content)?;
        Ok(ToolOutput::ok("written"))
    }
}

struct ScriptedLlm {
    responses: Mutex<VecDeque<LlmResponse>>,
}

#[async_trait]
impl LlmProvider for ScriptedLlm {
    fn provider_id(&self) -> &str {
        "m07-mock"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        Ok(self.responses.lock().unwrap().pop_front().unwrap())
    }
}

fn make_ctx(dir: &Path) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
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
    }
}

#[tokio::test]
async fn m07_post_tool_and_on_stop_retry_limit_and_self_heal() {
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("pass.flag");

    let check_cmd = VerifierCommand::new(
        "flag_check",
        "sh",
        vec!["-c".to_owned(), "test -f pass.flag".to_owned()],
    );

    let cfg = DeterministicVerifierConfig {
        stop_checklist: vec![check_cmd],
        expose_verify_tool: true,
        ..Default::default()
    };
    let plugin = Arc::new(DeterministicVerifierPlugin::new(cfg));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(WriteBadJsonTool)).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let llm_fail = Arc::new(ScriptedLlm {
        responses: Mutex::new(VecDeque::from([
            LlmResponse {
                model: "m".to_owned(),
                content: "writing bad json".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "write",
                    json!({"path": "broken.json", "content": "{not json"}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "done 1".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "done 2".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "done 3".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ])),
    });

    let reg_arc = Arc::new(StdRwLock::new(reg));
    let engine = HarnessEngine::with_default_dispatcher(llm_fail, pm.clone(), reg_arc.clone());
    let ctx1 = make_ctx(dir.path());
    let outcome1 = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "build".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx1,
        )
        .await
        .unwrap();
    assert!(!outcome1.verified);
    assert!(matches!(
        outcome1.termination,
        RunTermination::MaxStopRetriesExceeded { retries: 2, .. }
    ));

    let events1 = ctx1.event_log.all_events().await.unwrap();
    let tool_res = events1
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ToolResult {
                tool_name, output, ..
            } if tool_name == "write" => Some(output.clone()),
            _ => None,
        })
        .unwrap();
    assert!(tool_res.content.contains("[PostToolUse Verifier]"));
    assert!(tool_res.content.contains("invalid JSON"));

    let llm_heal = Arc::new(ScriptedLlm {
        responses: Mutex::new(VecDeque::from([
            LlmResponse {
                model: "m".to_owned(),
                content: "first attempt".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "creating flag".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c2"),
                    "write",
                    json!({"path": "pass.flag", "content": "ok"}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
            LlmResponse {
                model: "m".to_owned(),
                content: "fixed".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ])),
    });
    let engine2 = HarnessEngine::with_default_dispatcher(llm_heal, pm, reg_arc);
    let ctx2 = make_ctx(dir.path());
    let outcome2 = engine2
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "build".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx2,
        )
        .await
        .unwrap();
    assert!(marker.exists());
    assert!(outcome2.verified);
    assert_eq!(outcome2.termination, RunTermination::Completed);
    let events2 = ctx2.event_log.all_events().await.unwrap();
    assert!(events2.iter().any(|e| matches!(
        &e.payload,
        EventPayload::VerificationResult { verifier, passed: true, .. } if verifier == PLUGIN_ID
    )));
}

#[tokio::test]
async fn m07_apply_patch_header_extraction_and_required_flag_with_require_all_false() {
    struct ApplyPatchMockTool;
    #[async_trait]
    impl Tool for ApplyPatchMockTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("apply_patch", "Applies patch", BTreeMap::new())
        }
        async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let text = args
                .get("patch")
                .or_else(|| args.get("diff"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if text.contains("bad.json") {
                std::fs::write(ctx.work_dir.join("bad.json"), "{broken json")?;
            }
            if text.contains("bad.yaml") {
                std::fs::write(ctx.work_dir.join("bad.yaml"), "a: [unclosed")?;
            }
            Ok(ToolOutput::ok("patched"))
        }
    }

    let dir = TempDir::new().unwrap();
    let plugin = Arc::new(DeterministicVerifierPlugin::new(
        DeterministicVerifierConfig::default(),
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ApplyPatchMockTool)).unwrap();
    let pm = PluginManager::new(2);
    pm.mount(plugin, &mut reg).unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(
        pctx.session_id.clone(),
        AgentId::from_string("a1"),
        dir.path().to_path_buf(),
    );

    let json_out = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("p1"),
                "apply_patch",
                json!({
                    "patch": "--- a/bad.json\n+++ b/bad.json\n@@ -1 +1 @@\n-{}\n+{broken json"
                }),
            ),
            |c| {
                let tc = tctx.clone();
                Box::pin(async move { ApplyPatchMockTool.execute(c.arguments, &tc).await })
            },
        )
        .await
        .unwrap();
    assert!(json_out.content.contains("[PostToolUse Verifier]"));
    assert!(json_out.content.contains("invalid JSON"));

    let yaml_out = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("p2"),
                "apply_patch",
                json!({
                    "diff": "*** Update File: bad.yaml\n@@ -1 +1 @@\n-a: 1\n+a: [unclosed"
                }),
            ),
            |c| {
                let tc = tctx.clone();
                Box::pin(async move { ApplyPatchMockTool.execute(c.arguments, &tc).await })
            },
        )
        .await
        .unwrap();
    assert!(yaml_out.content.contains("[PostToolUse Verifier]"));
    assert!(yaml_out.content.contains("invalid YAML"));

    let req_fail = VerifierCommand {
        required: true,
        ..VerifierCommand::new("req_fail", "sh", vec!["-c".to_owned(), "exit 1".to_owned()])
    };
    let opt_pass = VerifierCommand {
        required: false,
        ..VerifierCommand::new("opt_pass", "sh", vec!["-c".to_owned(), "exit 0".to_owned()])
    };
    let report_fail = run_commands_report(
        &[req_fail, opt_pass.clone()],
        false,
        dir.path(),
        None,
        None,
    )
    .await;
    assert!(!report_fail.passed);

    let req_pass = VerifierCommand {
        required: true,
        ..VerifierCommand::new("req_pass", "sh", vec!["-c".to_owned(), "exit 0".to_owned()])
    };
    let opt_fail = VerifierCommand {
        required: false,
        ..VerifierCommand::new("opt_fail", "sh", vec!["-c".to_owned(), "exit 1".to_owned()])
    };
    let report_ok =
        run_commands_report(&[req_pass, opt_fail], false, dir.path(), None, None).await;
    assert!(report_ok.passed);
}

#[test]
fn m07_claims_verification_pass_distinguishes_claims_from_honest_failures() {
    assert!(claims_verification_pass("All tests passed successfully."));
    assert!(claims_verification_pass("cargo test passed and everything works."));
    assert!(claims_verification_pass("测试已通过，任务完成。"));

    assert!(!claims_verification_pass("cargo test failed with exit code 1."));
    assert!(!claims_verification_pass("The tests did not pass yet."));
    assert!(!claims_verification_pass("测试未通过，需要继续修复。"));
    assert!(!claims_verification_pass("All checks complete."));
    assert!(!claims_verification_pass("verified src.rs:1 (`audit_target`)"));
}

#[tokio::test]
async fn m07_anti_hallucination_rejects_unrun_failed_and_empty_but_allows_verified_pass_or_honest_fail() {
    let dir = TempDir::new().unwrap();
    let plugin = DeterministicVerifierPlugin::default();

    let make_pctx = |ctx: &ExecutionContext| PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    // 1. Unexecuted claim -> Retry
    let ctx_unrun = make_ctx(dir.path());
    let pctx_unrun = make_pctx(&ctx_unrun);
    let dec = plugin
        .on_stop(
            &pctx_unrun,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("All tests passed!".to_owned()),
                last_head_event_id: None,
                work_dir: dir.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(dec, HookDecision::Retry { .. }));

    // 2. Honest failure report without passing tests -> Continue
    let dec_honest = plugin
        .on_stop(
            &pctx_unrun,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("cargo test failed with exit code 101.".to_owned()),
                last_head_event_id: None,
                work_dir: dir.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(dec_honest, HookDecision::Continue);

    // 3. Failed bash_pty cargo test (exit_code=1) -> Retry when claiming pass
    let ctx_fail = make_ctx(dir.path());
    let cid = ToolCallId::from_string("call-test-fail");
    let e1 = ctx_fail
        .session
        .append_event(EventEnvelope::new(
            None,
            ctx_fail.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: cid.clone(),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "cargo test -p qioqio-core"}),
            },
        ))
        .await
        .unwrap();
    let e2 = ctx_fail
        .session
        .append_event(EventEnvelope::new(
            Some(e1),
            ctx_fail.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid,
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::err("1 failed").with_metadata("exit_code", json!(1)),
                duration_ms: 12,
            },
        ))
        .await
        .unwrap();
    let pctx_fail = make_pctx(&ctx_fail);
    let dec_fail = plugin
        .on_stop(
            &pctx_fail,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("All tests pass now.".to_owned()),
                last_head_event_id: Some(e2),
                work_dir: dir.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(dec_fail, HookDecision::Retry { .. }));

    // 4. Exit 0 but empty output -> Retry
    let ctx_empty = make_ctx(dir.path());
    let cid_empty = ToolCallId::from_string("call-empty");
    let ee1 = ctx_empty
        .session
        .append_event(EventEnvelope::new(
            None,
            ctx_empty.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: cid_empty.clone(),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "pytest -q"}),
            },
        ))
        .await
        .unwrap();
    let ee2 = ctx_empty
        .session
        .append_event(EventEnvelope::new(
            Some(ee1),
            ctx_empty.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid_empty,
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("   ").with_metadata("exit_code", json!(0)),
                duration_ms: 5,
            },
        ))
        .await
        .unwrap();
    let pctx_empty = make_pctx(&ctx_empty);
    let dec_empty = plugin
        .on_stop(
            &pctx_empty,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("pytest passed!".to_owned()),
                last_head_event_id: Some(ee2),
                work_dir: dir.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(dec_empty, HookDecision::Retry { .. }));

    // 5. Real exit 0 + non-empty output -> Continue
    let ctx_ok = make_ctx(dir.path());
    let cid_ok = ToolCallId::from_string("call-ok");
    let eo1 = ctx_ok
        .session
        .append_event(EventEnvelope::new(
            None,
            ctx_ok.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: cid_ok.clone(),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "cargo test"}),
            },
        ))
        .await
        .unwrap();
    let eo2 = ctx_ok
        .session
        .append_event(EventEnvelope::new(
            Some(eo1),
            ctx_ok.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid_ok,
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("test result: ok. 12 passed; 0 failed")
                    .with_metadata("exit_code", json!(0)),
                duration_ms: 42,
            },
        ))
        .await
        .unwrap();
    let pctx_ok = make_pctx(&ctx_ok);
    let dec_ok = plugin
        .on_stop(
            &pctx_ok,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("All tests passed!".to_owned()),
                last_head_event_id: Some(eo2),
                work_dir: dir.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(dec_ok, HookDecision::Continue);

    // 6. Opt-out via DeterministicVerifierOptions
    let opt_out = DeterministicVerifierPlugin::default().with_options(
        DeterministicVerifierOptions::default().with_anti_hallucination_audit(false),
    );
    assert_eq!(
        opt_out
            .on_stop(
                &pctx_unrun,
                &StopContext {
                    stop_retry_count: 0,
                    max_stop_retries: 2,
                    last_response: Some("All tests passed!".to_owned()),
                    last_head_event_id: None,
                    work_dir: dir.path().to_path_buf(),
                    diagnostics: Vec::new(),
                }
            )
            .await
            .unwrap(),
        HookDecision::Continue
    );
}
