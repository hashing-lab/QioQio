use std::collections::BTreeMap;
use std::sync::Arc;

use qioqio_core::{
    AgentId, BlackboardQuery, BudgetLimits, DefaultSessionState, ExecutionContext, ExecutorKind,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId, TaskId,
    Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_plugins::m10_safety_guard::{Redactor, SafetyGuardOptions, SafetyGuardPlugin};
use qioqio_sandbox::{HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX};
use serde_json::json;
use tempfile::TempDir;

fn make_exec_ctx(ws: &std::path::Path) -> (Arc<InMemoryEventLog>, ExecutionContext) {
    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-m10-policy");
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
        assert!(
            !out.content.contains("ai_secret.txt"),
            "leaked in {mode}: {}",
            out.content
        );
        assert!(
            out.content.contains("ok_in_sub.txt"),
            "missing ok in {mode}: {}",
            out.content
        );
        assert_eq!(out.metadata.get("match_count"), Some(&json!(1)), "mode={mode}");
    }
}

#[tokio::test]
async fn m10_explicit_short_secret_redacts_four_plus_chars_and_skips_boolean_literals() {
    let redactor = Redactor::new(&[]);
    // Env-style add_literals enforces >= 8 chars to avoid noisy false positives.
    redactor.add_literals(vec!["short".to_owned()]).await;
    assert_eq!(redactor.redact_str("token=short").await, "token=short");

    // Explicit secrets (>= 4 chars) MUST redact, while common boolean/null literals are ignored.
    redactor
        .register_explicit_secrets(vec![
            "t9k4z".to_owned(),
            "s123".to_owned(),
            "true".to_owned(),
            "false".to_owned(),
            "null".to_owned(),
            "none".to_owned(),
            "ab".to_owned(),
        ])
        .await;
    let out = redactor
        .redact_str("cookie=t9k4z pin=s123 ok=true no=false empty=null nil=none tiny=ab")
        .await;
    assert_eq!(
        out,
        "cookie=[REDACTED] pin=[REDACTED] ok=true no=false empty=null nil=none tiny=ab"
    );
    let _ = TaskId::new();
}
