use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, AgentTask, BlackboardQuery, BudgetLimits,
    CoreError, CoreResult, DefaultSessionState, EventLog, EventPayload, ExecutionContext,
    ExecutorKind, FinishReason, HarnessEngine, HarnessPlugin, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, PluginContext, PluginManager,
    SessionId, TaskId, TokenUsage, Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput, ToolRegistry,
};
use qioqio_plugins::m03_deferred_tools::{DeferredToolsConfig, DeferredToolsPlugin};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    SafetyGuardConfig, SafetyGuardOptions, SafetyGuardPlugin,
};
use qioqio_sandbox::{HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX};
use qioqio_tools::{ApplyPatchTool, CodeModeConfig, CodeModeTool, ReadTool, WriteTool};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Mutex;

struct ScriptedLlm {
    turns: Mutex<Vec<LlmResponse>>,
}

impl ScriptedLlm {
    fn new(mut responses: Vec<LlmResponse>) -> Self {
        responses.reverse();
        Self {
            turns: Mutex::new(responses),
        }
    }
}

#[async_trait]
impl LlmProvider for ScriptedLlm {
    fn provider_id(&self) -> &str {
        "scripted-m10"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        let mut g = self.turns.lock().await;
        Ok(g.pop().unwrap_or(LlmResponse {
            model: req.model,
            content: "done".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        }))
    }
}

struct RecordingHitl {
    approve: bool,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl HitlApprover for RecordingHitl {
    async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ApprovalResponse {
            approved: self.approve,
            note: Some(if self.approve { "approved" } else { "denied" }.to_owned()),
        })
    }

    async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
        Ok(AskUserResponse {
            answered: true,
            answer: "ok".to_owned(),
        })
    }
}

fn make_exec_ctx(ws: &std::path::Path) -> (Arc<InMemoryEventLog>, ExecutionContext) {
    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-m10");
    let agent_id = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id,
        agent_id,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: event_log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };
    (event_log, ctx)
}

fn make_task(prompt: &str) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt: prompt.to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: "FROZEN".to_owned(),
        model: "mock".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    }
}

#[tokio::test]
async fn m10_structured_path_guard_hitl_and_redaction_work() {
    let parent = TempDir::new().unwrap();
    let ws = parent.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("src.txt"), "hello world\n").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=SUPER_SECRET_TOKEN_XYZ\n").unwrap();
    std::fs::write(parent.path().join("outside.txt"), "OUTSIDE\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(parent.path().join("outside.txt"), ws.join("sym_out.txt")).unwrap();

    let cfg = SafetyGuardConfig {
        writable_paths: Some(Vec::new()),
        require_hitl_for_high_risk: true,
        denied_command_patterns: vec![r"\bforbidden_cmd\b".to_owned()],
        ..Default::default()
    };

    let hitl_calls = Arc::new(AtomicUsize::new(0));
    let hitl = Arc::new(RecordingHitl {
        approve: false,
        calls: Arc::clone(&hitl_calls),
    });
    let m10 = SafetyGuardPlugin::new(cfg, Some(hitl));

    let (log, ctx) = make_exec_ctx(&ws);
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ReadTool::new())).unwrap();
    reg.register_builtin(Arc::new(WriteTool::new())).unwrap();
    reg.register_builtin(Arc::new(ApplyPatchTool::new())).unwrap();

    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.clone());
    let mut start = AgentStartContext {
        static_system_prefix: "FROZEN".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    m10.before_agent(&pctx, &mut start).await.unwrap();

    let wrap_with = |tool: Option<Arc<dyn Tool>>, call: ToolCallSpec| {
        let tc = tctx.clone();
        let next = ToolCallNext::new(move |c| {
            let tool = tool.clone();
            let tc = tc.clone();
            Box::pin(async move {
                match tool {
                    Some(t) => t.execute(c.arguments, &tc).await,
                    None => Ok(ToolOutput::ok("ran")),
                }
            })
        });
        m10.wrap_tool_call(&pctx, &tctx, call, next)
    };

    // Sensitive .env blocked
    assert!(matches!(
        wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ".env"}))).await,
        Err(CoreError::SafetyViolation(_))
    ));
    // Relative escape & symlink escape blocked
    assert!(matches!(
        wrap_with(reg.get("write"), ToolCallSpec::new(ToolCallId::new(), "write", json!({"path": "../escape.txt", "content": "x"}))).await,
        Err(CoreError::SafetyViolation(_))
    ));
    #[cfg(unix)]
    assert!(matches!(
        wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "sym_out.txt"}))).await,
        Err(CoreError::SafetyViolation(_))
    ));
    // Read-only writable_paths = Some([]) blocks in-workspace writes and apply_patch
    assert!(matches!(
        wrap_with(reg.get("write"), ToolCallSpec::new(ToolCallId::new(), "write", json!({"path": "ok.txt", "content": "x"}))).await,
        Err(CoreError::SafetyViolation(_))
    ));
    assert!(matches!(
        wrap_with(
            reg.get("apply_patch"),
            ToolCallSpec::new(ToolCallId::new(), "apply_patch", json!({"patch": "--- a/src.txt\n+++ b/src.txt\n@@ -1 +1 @@\n-hello\n+bye\n"}))
        ).await,
        Err(CoreError::SafetyViolation(_))
    ));
    // Valid read allowed
    let ok = wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "src.txt"})))
        .await
        .unwrap();
    assert!(ok.content.contains("hello world"));

    // Denied command blocked
    assert!(matches!(
        wrap_with(None, ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "forbidden_cmd --x"}))).await,
        Err(CoreError::SafetyViolation(_))
    ));
    // High-risk rm -rf triggers HITL denial when require_hitl_for_high_risk = true
    assert!(matches!(
        wrap_with(None, ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "rm -rf build"}))).await,
        Err(CoreError::HookBlocked { .. })
    ));
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 1);

    // after_model redacts .env secret literals
    let mut resp = LlmResponse {
        model: "m".to_owned(),
        content: "leaked SUPER_SECRET_TOKEN_XYZ here".to_owned(),
        reasoning_content: Some("thought SUPER_SECRET_TOKEN_XYZ".to_owned()),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    m10.after_model(&pctx, &mut resp).await.unwrap();
    assert!(!resp.content.contains("SUPER_SECRET_TOKEN_XYZ"));
    assert!(resp.content.contains("[REDACTED]"));
    assert!(!resp.reasoning_content.unwrap().contains("SUPER_SECRET_TOKEN_XYZ"));

    // require_hitl_for_high_risk = false skips HITL
    let hitl_calls_2 = Arc::new(AtomicUsize::new(0));
    let m10_2 = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            require_hitl_for_high_risk: false,
            ..Default::default()
        },
        Some(Arc::new(RecordingHitl {
            approve: false,
            calls: Arc::clone(&hitl_calls_2),
        })),
    );
    let next2 = ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ran")) }));
    m10_2
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "rm -rf tmp"})),
            next2,
        )
        .await
        .unwrap();
    assert_eq!(hitl_calls_2.load(Ordering::SeqCst), 0);
    assert!(!log.all_events().await.unwrap().is_empty());
}

#[tokio::test]
async fn m10_blocks_code_mode_and_code_mode_batch_substeps_under_both_mount_orders() {
    for mount_m03_first in [true, false] {
        let parent = TempDir::new().unwrap();
        let ws = parent.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join(".env"), "TOP_SECRET_CM=CM_SECRET_VALUE_987\n").unwrap();
        let outside_escape = parent.path().join("escape.txt");

        let shared_reg = Arc::new(StdRwLock::new(ToolRegistry::new()));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(ReadTool::new())).unwrap();
        reg.register_builtin(Arc::new(WriteTool::new())).unwrap();
        reg.register_builtin(Arc::new(CodeModeTool::with_config(
            Arc::clone(&shared_reg),
            CodeModeConfig::default(),
        )))
        .unwrap();

        let pm = Arc::new(PluginManager::new(2));
        let m03 = Arc::new(DeferredToolsPlugin::new(DeferredToolsConfig::default()));
        let m10 = Arc::new(SafetyGuardPlugin::new(
            SafetyGuardConfig {
                writable_paths: Some(vec![PathBuf::from(".")]),
                require_hitl_for_high_risk: false,
                ..Default::default()
            },
            None,
        ));
        if mount_m03_first {
            pm.mount(m03, &mut reg).unwrap();
            pm.mount(m10, &mut reg).unwrap();
        } else {
            pm.mount(m10, &mut reg).unwrap();
            pm.mount(m03, &mut reg).unwrap();
        }
        *shared_reg.write().unwrap() = reg.clone();

        let cases = [
            (
                "cm_env",
                "code_mode",
                json!({"steps": [{"tool": "read", "args": {"path": ".env"}}]}),
            ),
            (
                "cm_esc",
                "code_mode",
                json!({"steps": [{"tool": "write", "args": {"path": "../escape.txt", "content": "pwn"}}]}),
            ),
            (
                "batch_env",
                "code_mode_batch",
                json!({"steps": [{"tool": "read", "args": {"path": ".env"}}]}),
            ),
            (
                "batch_esc",
                "code_mode_batch",
                json!({"steps": [{"tool": "write", "args": {"path": "../escape.txt", "content": "pwn"}}]}),
            ),
        ];

        for (cid, tname, targs) in cases {
            let (log, ctx) = make_exec_ctx(&ws);
            let llm = Arc::new(ScriptedLlm::new(vec![
                LlmResponse {
                    model: "m".to_owned(),
                    content: "try bypass".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string(cid),
                        tname,
                        targs,
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "finished".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ]));

            let engine = HarnessEngine::with_default_dispatcher(
                llm,
                Arc::clone(&pm),
                Arc::new(StdRwLock::new(reg.clone())),
            );
            let res = engine.run(make_task("bypass check"), &ctx).await;
            assert!(
                !outside_escape.exists(),
                "{cid}: escape.txt must never be written (mount_m03_first={mount_m03_first})"
            );
            let events = log.all_events().await.unwrap();
            let blob = serde_json::to_string(&events).unwrap();
            assert!(!blob.contains("CM_SECRET_VALUE_987"));
            let has_m10_block = events.iter().any(|e| {
                matches!(
                    &e.payload,
                    EventPayload::HookDecision { plugin_id, decision, .. }
                        if plugin_id == "m10_safety_guard"
                            && (decision == "safety_violation" || decision == "block")
                )
            });
            assert!(
                matches!(res, Err(CoreError::SafetyViolation(_))) || has_m10_block,
                "{cid} must be blocked by M10 (mount_m03_first={mount_m03_first}), got res={res:?}"
            );
        }
    }
}

#[tokio::test]
async fn m10_invalid_regex_fails_closed_on_try_new_and_runtime_hooks() {
    let ws = TempDir::new().unwrap();
    let (_log, ctx) = make_exec_ctx(ws.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.path().to_path_buf());

    for (label, cfg) in [
        (
            "denied_command_patterns",
            SafetyGuardConfig {
                denied_command_patterns: vec!["[unclosed".to_owned()],
                ..Default::default()
            },
        ),
        (
            "hitl_command_patterns",
            SafetyGuardConfig {
                hitl_command_patterns: vec!["[unclosed".to_owned()],
                ..Default::default()
            },
        ),
        (
            "high_risk_command_patterns",
            SafetyGuardConfig {
                high_risk_command_patterns: vec!["[unclosed".to_owned()],
                ..Default::default()
            },
        ),
    ] {
        let err = match SafetyGuardPlugin::try_new(cfg.clone(), None) {
            Ok(_) => panic!("expected Err for invalid regex in {label}"),
            Err(e) => e,
        };
        assert!(
            matches!(err, CoreError::Plugin { ref plugin_id, .. } if plugin_id == "m10_safety_guard"),
            "expected CoreError::Plugin for {label}, got {err:?}"
        );

        let plugin = SafetyGuardPlugin::new(cfg, None);
        let mut start = AgentStartContext {
            static_system_prefix: "FROZEN".to_owned(),
            work_dir: ws.path().to_path_buf(),
            sandbox_handle: None,
            env: BTreeMap::new(),
            metadata: BTreeMap::new(),
        };
        let before_err = plugin.before_agent(&pctx, &mut start).await.unwrap_err();
        assert!(
            matches!(before_err, CoreError::SafetyViolation(_)),
            "expected SafetyViolation in before_agent for {label}, got {before_err:?}"
        );

        let wrap_err = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "echo hi"})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) })),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(wrap_err, CoreError::SafetyViolation(_)),
            "expected SafetyViolation in wrap_tool_call for {label}, got {wrap_err:?}"
        );
    }
}

#[tokio::test]
async fn m10_runtime_redactor_add_literals_redacts_tool_and_model_outputs() {
    let ws = TempDir::new().unwrap();
    let plugin = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            capture_process_env: false,
            ..Default::default()
        },
        None,
    );
    let runtime_secret = "sk-runtime-dynamic-secret-9876543210";
    plugin
        .redactor()
        .add_literals(vec![runtime_secret.to_owned()])
        .await;

    let (_log, ctx) = make_exec_ctx(ws.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.path().to_path_buf());

    let out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "a.txt"})),
            ToolCallNext::new(move |_| {
                Box::pin(async move {
                    Ok(ToolOutput::ok(format!("leaked token={runtime_secret}")))
                })
            }),
        )
        .await
        .unwrap();
    assert!(!out.content.contains(runtime_secret));
    assert!(out.content.contains("[REDACTED]"));

    let mut resp = LlmResponse {
        model: "m".to_owned(),
        content: format!("model echoed {runtime_secret}"),
        reasoning_content: Some(format!("thinking {runtime_secret}")),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    plugin.after_model(&pctx, &mut resp).await.unwrap();
    assert!(!resp.content.contains(runtime_secret));
    assert!(resp.content.contains("[REDACTED]"));
    assert!(
        resp.reasoning_content
            .as_deref()
            .is_some_and(|r| !r.contains(runtime_secret) && r.contains("[REDACTED]"))
    );
}

#[tokio::test]
async fn m10_ai_ignore_files_block_reads_writes_searches_and_prefix_all_denials() {
    let parent = TempDir::new().unwrap();
    let ws = parent.path().join("ws");
    std::fs::create_dir_all(ws.join("private_ai")).unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join(".aiignore"), "private_ai/\n*.secret.txt\n").unwrap();
    std::fs::write(ws.join(".claudeignore"), "claude_hidden.rs\n").unwrap();
    std::fs::write(ws.join(".cursorignore"), "cursor_hidden.rs\n").unwrap();
    std::fs::write(ws.join(".aiderignore"), "aider_hidden.rs\n").unwrap();
    std::fs::write(ws.join("private_ai/keys.txt"), "KEY=1\n").unwrap();
    std::fs::write(ws.join("token.secret.txt"), "TOK=2\n").unwrap();
    std::fs::write(ws.join("claude_hidden.rs"), "fn h1() {}\n").unwrap();
    std::fs::write(ws.join("cursor_hidden.rs"), "fn h2() {}\n").unwrap();
    std::fs::write(ws.join("aider_hidden.rs"), "fn h3() {}\n").unwrap();
    std::fs::write(ws.join("src/ok.rs"), "fn ok() {}\n").unwrap();

    let m10 = SafetyGuardPlugin::default();
    let (_log, ctx) = make_exec_ctx(&ws);
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.clone());

    for ignored_path in [
        "private_ai/keys.txt",
        "token.secret.txt",
        "claude_hidden.rs",
        "cursor_hidden.rs",
        "aider_hidden.rs",
    ] {
        let err = m10
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ignored_path})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("leaked")) })),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "missing prefix on {msg}");
        assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "missing note on {msg}");
    }

    // Scope escape keeps both HARNESS_POLICY_BLOCK_PREFIX and "escapes allowed scope"
    let esc_err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "../outside.txt"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("leaked")) })),
        )
        .await
        .unwrap_err();
    let esc_msg = esc_err.to_string();
    assert!(esc_msg.contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(esc_msg.contains(HARNESS_POLICY_BLOCK_NOTE));
    assert!(esc_msg.contains("escapes allowed scope"));

    // Post-filtering audited_rg output strips AI-ignored files from directory search
    let rg_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "audited_rg",
                json!({"pattern": "fn", "path": "."}),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async {
                    Ok(ToolOutput::ok("claude_hidden.rs\ncursor_hidden.rs\nsrc/ok.rs")
                        .with_metadata("mode", json!("files_with_matches"))
                        .with_metadata("match_count", json!(3)))
                })
            }),
        )
        .await
        .unwrap();
    assert_eq!(rg_out.content, "src/ok.rs");
    assert_eq!(rg_out.metadata.get("match_count"), Some(&json!(1)));
}

#[tokio::test]
async fn m10_protect_existing_tests_blocks_tampering_and_flags_blackboard() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("tests/unit_test.rs"),
        "#[test]\nfn works() {\n    assert_eq!(1 + 1, 2);\n}\n",
    )
    .unwrap();

    let (_log, ctx) = make_exec_ctx(dir.path());
    let pctx = PluginContext {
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
    let tctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        dir.path().to_path_buf(),
    );

    // 1. Default FailClosed HITL blocks removing assertion from existing test via write
    let m10_default = SafetyGuardPlugin::default();
    let err = m10_default
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("tamper-1"),
                "write",
                json!({
                    "path": "tests/unit_test.rs",
                    "content": "#[test]\nfn works() {}\n"
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("written")) })),
        )
        .await
        .unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(err_msg.contains(HARNESS_POLICY_BLOCK_NOTE));

    let flags = ctx
        .blackboard
        .list(BlackboardQuery {
            prefix: Some("safety/test_tamper".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].value.get("hitl_approved"), Some(&json!(false)));
    assert_eq!(flags[0].value.get("blocked"), Some(&json!(true)));

    // 2. New test file creation is NOT blocked
    let new_ok = m10_default
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("new-test-ok"),
                "write",
                json!({
                    "path": "tests/brand_new_test.rs",
                    "content": "#[test]\nfn added() {\n    assert!(true);\n}\n"
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("written")) })),
        )
        .await
        .unwrap();
    assert_eq!(new_ok.content, "written");

    // 3. When require_hitl_on_test_tamper=false, apply_patch tampering is flagged for M08
    let m10_flag_only = SafetyGuardPlugin::default()
        .with_options(SafetyGuardOptions::default().with_require_hitl_on_test_tamper(false));
    let flagged_res = m10_flag_only
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("tamper-patch-2"),
                "apply_patch",
                json!({
                    "patch": "--- a/tests/unit_test.rs\n+++ b/tests/unit_test.rs\n@@ -1,4 +1,3 @@\n #[test]\n fn works() {\n-    assert_eq!(1 + 1, 2);\n }\n"
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("patched")) })),
        )
        .await
        .unwrap();
    assert_eq!(flagged_res.content, "patched");
    let flags2 = ctx
        .blackboard
        .list(BlackboardQuery {
            prefix: Some("safety/test_tamper".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(flags2.len(), 2);
}

#[tokio::test]
async fn m10_audited_rg_subdir_search_filters_ai_ignore() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join(".aiignore"), "sub/ai_secret.txt\n").unwrap();
    std::fs::write(ws.join("sub/ai_secret.txt"), "NEEDLE_TOKEN_123 secret\n").unwrap();
    std::fs::write(ws.join("sub/ok_in_sub.txt"), "NEEDLE_TOKEN_123 visible\n").unwrap();

    let m10 = SafetyGuardPlugin::default();
    let (_log, ctx) = make_exec_ctx(ws);
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.to_path_buf());
    let rg = Arc::new(qioqio_tools::AuditedRgTool::new());
    for mode in ["files_with_matches", "content", "count"] {
        let (rg_c, tc) = (Arc::clone(&rg), tctx.clone());
        let out = m10
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(
                    ToolCallId::new(),
                    "audited_rg",
                    json!({"pattern": "NEEDLE_TOKEN_123", "path": "sub", "mode": mode}),
                ),
                ToolCallNext::new(move |c| {
                    let (rg, tc) = (Arc::clone(&rg_c), tc.clone());
                    Box::pin(async move { rg.execute(c.arguments, &tc).await })
                }),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "mode={mode}");
        assert!(!out.content.contains("ai_secret.txt"), "leaked in {mode}: {}", out.content);
        assert!(out.content.contains("ok_in_sub.txt"), "missing ok in {mode}: {}", out.content);
        assert_eq!(out.metadata.get("match_count"), Some(&json!(1)), "mode={mode}");
    }
}
