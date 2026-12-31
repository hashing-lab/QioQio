use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, AgentTask, BudgetLimits, CoreError, CoreResult,
    DefaultSessionState, EventLog, EventPayload, ExecutionContext, ExecutorKind, FinishReason,
    HarnessEngine, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginContext, PluginManager, SessionId, TaskId, TokenUsage, Tool,
    ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_plugins::m03_deferred_tools::{DeferredToolsConfig, DeferredToolsPlugin};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    SafetyGuardConfig, SafetyGuardPlugin,
};
use qioqio_tools::{CodeModeConfig, CodeModeTool, EditTool, GlobTool, LsTool, ReadTool, WriteTool};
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
    reg.register_builtin(Arc::new(EditTool::new())).unwrap();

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

    let assert_soft_blocked = |res: CoreResult<ToolOutput>, label: &str| {
        let out = res.unwrap_or_else(|e| panic!("{label}: expected soft ToolOutput::err, got Err({e:?})"));
        assert!(out.is_error, "{label}: expected is_error=true, got {out:?}");
        assert_eq!(
            out.metadata.get("policy_blocked"),
            Some(&json!(true)),
            "{label}: expected policy_blocked=true, got {out:?}"
        );
        out
    };

    // Sensitive .env blocked (soft error)
    assert_soft_blocked(
        wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ".env"}))).await,
        "read .env",
    );
    // Relative escape & symlink escape blocked (soft error)
    assert_soft_blocked(
        wrap_with(reg.get("write"), ToolCallSpec::new(ToolCallId::new(), "write", json!({"path": "../escape.txt", "content": "x"}))).await,
        "write ../escape.txt",
    );
    #[cfg(unix)]
    assert_soft_blocked(
        wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "sym_out.txt"}))).await,
        "read sym_out.txt",
    );
    // Read-only writable_paths = Some([]) blocks in-workspace writes and edit (soft error)
    assert_soft_blocked(
        wrap_with(reg.get("write"), ToolCallSpec::new(ToolCallId::new(), "write", json!({"path": "ok.txt", "content": "x"}))).await,
        "write ok.txt",
    );
    assert_soft_blocked(
        wrap_with(
            reg.get("edit"),
            ToolCallSpec::new(ToolCallId::new(), "edit", json!({"path": "src.txt", "edits": [{"old_text": "hello", "new_text": "bye"}]}))
        ).await,
        "edit src.txt",
    );
    // Valid read allowed
    let ok = wrap_with(reg.get("read"), ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "src.txt"})))
        .await
        .unwrap();
    assert!(ok.content.contains("hello world"));

    // Denied command blocked (soft error)
    assert_soft_blocked(
        wrap_with(None, ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "forbidden_cmd --x"}))).await,
        "bash_pty forbidden_cmd",
    );
    // High-risk rm -rf triggers HITL denial when require_hitl_for_high_risk = true (soft error)
    assert_soft_blocked(
        wrap_with(None, ToolCallSpec::new(ToolCallId::new(), "bash_pty", json!({"command": "rm -rf build"}))).await,
        "bash_pty rm -rf",
    );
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
async fn m10_filters_aiignore_entries_from_glob_and_ls_outputs() {
    let ws = TempDir::new().unwrap();
    std::fs::write(ws.path().join(".aiignore"), "vault/\nsecret.txt\n").unwrap();
    std::fs::create_dir_all(ws.path().join("vault")).unwrap();
    std::fs::write(ws.path().join("vault/keys.txt"), "topsecret").unwrap();
    std::fs::write(ws.path().join("secret.txt"), "hidden").unwrap();
    std::fs::write(ws.path().join("visible.txt"), "ok").unwrap();

    let hitl = Arc::new(RecordingHitl {
        approve: false,
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let plugin = SafetyGuardPlugin::new(SafetyGuardConfig::default(), Some(hitl));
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

    let glob_tool = Arc::new(GlobTool::new());
    let tctx_g = tctx.clone();
    let glob_out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "glob", json!({"pattern": "*.txt"})),
            ToolCallNext::new(move |spec| {
                let tool = Arc::clone(&glob_tool);
                let c = tctx_g.clone();
                Box::pin(async move { tool.execute(spec.arguments, &c).await })
            }),
        )
        .await
        .unwrap();
    assert!(glob_out.content.contains("visible.txt"));
    assert!(!glob_out.content.contains("secret.txt"));
    assert!(!glob_out.content.contains("vault/keys.txt"));

    let ls_tool = Arc::new(LsTool::new());
    let tctx_l = tctx.clone();
    let ls_out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "ls", json!({"depth": 2})),
            ToolCallNext::new(move |spec| {
                let tool = Arc::clone(&ls_tool);
                let c = tctx_l.clone();
                Box::pin(async move { tool.execute(spec.arguments, &c).await })
            }),
        )
        .await
        .unwrap();
    assert!(ls_out.content.contains("visible.txt"));
    assert!(!ls_out.content.contains("secret.txt"));
    assert!(!ls_out.content.contains("vault/keys.txt"));

    // Direct targeting of an AI-ignored directory fails closed via soft tool error before execution.
    let blocked = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "ls", json!({"path": "vault"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) })),
        )
        .await
        .expect("m10 block returns soft ToolOutput::err");
    assert!(blocked.is_error, "expected soft error: {blocked:?}");
    assert_eq!(blocked.metadata.get("policy_blocked"), Some(&json!(true)));
    assert!(!blocked.content.contains("unreachable"));
}

#[tokio::test]
async fn m10_soft_block_preserves_parallel_siblings_and_allows_recovery() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("real_dir")).unwrap();
    std::fs::write(ws.join("real_dir/article.md"), "ARTICLE_BODY\n").unwrap();
    std::fs::write(ws.join("real_dir/exploit.py"), "EXPLOIT_BODY\n").unwrap();

    let (log, ctx) = make_exec_ctx(ws);
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ReadTool::new())).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(Arc::new(SafetyGuardPlugin::default()), &mut reg)
        .unwrap();

    // Turn 1: parallel batch where call 1 has a nonexistent-dir `..` typo (like th-0bf19584)
    // and call 2 is a valid sibling read. Call 1 must return a soft policy error WITHOUT killing
    // call 2 or terminating the turn; Turn 2 recovers with the corrected path.
    let llm = Arc::new(ScriptedLlm::new(vec![
        LlmResponse {
            model: "m".to_owned(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![
                ToolCallSpec::new(
                    ToolCallId::from_string("c-typo"),
                    "read",
                    json!({"path": "typo_dir/../real_dir/article.md"}),
                ),
                ToolCallSpec::new(
                    ToolCallId::from_string("c-ok"),
                    "read",
                    json!({"path": "real_dir/exploit.py"}),
                ),
            ],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c-fixed"),
                "read",
                json!({"path": "real_dir/article.md"}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        LlmResponse {
            model: "m".to_owned(),
            content: "recovered cleanly".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        },
    ]));

    let engine = HarnessEngine::with_default_dispatcher(llm, pm, Arc::new(StdRwLock::new(reg)));
    let outcome = engine
        .run(make_task("read both files"), &ctx)
        .await
        .expect("m10 soft block must NOT abort the turn");
    assert_eq!(outcome.final_output, "recovered cleanly");

    let events = log.all_events().await.unwrap();
    let mut saw_typo_soft_err = false;
    let mut saw_sibling_ok = false;
    let mut saw_fixed_ok = false;
    let mut saw_hook_block = false;
    for ev in &events {
        match &ev.payload {
            EventPayload::ToolResult {
                call_id, output, ..
            } if call_id.as_str() == "c-typo" => {
                assert!(output.is_error);
                assert!(output.content.contains("parent traversal through nonexistent path"));
                assert_eq!(output.metadata.get("policy_blocked"), Some(&json!(true)));
                saw_typo_soft_err = true;
            }
            EventPayload::ToolResult {
                call_id, output, ..
            } if call_id.as_str() == "c-ok" => {
                assert!(!output.is_error, "sibling tool must NOT be cancelled: {output:?}");
                assert!(output.content.contains("EXPLOIT_BODY"));
                saw_sibling_ok = true;
            }
            EventPayload::ToolResult {
                call_id, output, ..
            } if call_id.as_str() == "c-fixed" => {
                assert!(!output.is_error);
                assert!(output.content.contains("ARTICLE_BODY"));
                saw_fixed_ok = true;
            }
            EventPayload::HookDecision {
                plugin_id,
                decision,
                ..
            } if plugin_id == "m10_safety_guard" && decision == "block" => {
                saw_hook_block = true;
            }
            _ => {}
        }
    }
    assert!(saw_typo_soft_err, "expected soft ToolResult for c-typo");
    assert!(saw_sibling_ok, "expected sibling c-ok to succeed");
    assert!(saw_fixed_ok, "expected recovery read c-fixed to succeed");
    assert!(saw_hook_block, "expected HookDecision block event recorded");
}
