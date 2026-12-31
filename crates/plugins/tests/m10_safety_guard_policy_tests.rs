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
        let out = m10
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ignored_path})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("leaked")) })),
            )
            .await
            .expect("m10 block returns soft error");
        assert!(out.is_error, "expected soft block on {ignored_path}: {out:?}");
        assert_eq!(out.metadata.get("policy_blocked"), Some(&json!(true)));
        let msg = &out.content;
        assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "missing prefix on {msg}");
        assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "missing note on {msg}");
    }

    let esc_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "../outside.txt"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("leaked")) })),
        )
        .await
        .expect("m10 escape block returns soft error");
    assert!(esc_out.is_error);
    assert_eq!(esc_out.metadata.get("policy_blocked"), Some(&json!(true)));
    let esc_msg = &esc_out.content;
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
    let out = m10_default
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
        .expect("m10 tamper block returns soft error");
    assert!(out.is_error);
    assert_eq!(out.metadata.get("policy_blocked"), Some(&json!(true)));
    let err_msg = &out.content;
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

#[tokio::test]
async fn m10_out_of_workspace_read_escalates_hitl_and_enforces_scope_grants() {
    use std::sync::Mutex;
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        SafetyGuardConfig, parse_read_scope_approval_question,
    };

    struct ScriptedApprover {
        answers: Mutex<Vec<AskUserResponse>>,
        questions: Mutex<Vec<AskUserRequest>>,
    }

    #[async_trait::async_trait]
    impl HitlApprover for ScriptedApprover {
        async fn request_approval(
            &self,
            _req: ApprovalRequest,
        ) -> qioqio_core::CoreResult<ApprovalResponse> {
            Ok(ApprovalResponse {
                approved: false,
                note: None,
            })
        }

        async fn ask_user(&self, req: AskUserRequest) -> qioqio_core::CoreResult<AskUserResponse> {
            self.questions.lock().unwrap().push(req);
            Ok(self.answers.lock().unwrap().remove(0))
        }
    }

    let root = TempDir::new().unwrap();
    let ws = root.path().join("ws");
    let ext_a = root.path().join("ext_a");
    let ext_b = root.path().join("ext_b");
    let ext_c = root.path().join("ext_c");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&ext_a).unwrap();
    std::fs::create_dir_all(&ext_b).unwrap();
    std::fs::create_dir_all(&ext_c).unwrap();
    let a1 = ext_a.join("kinto.md");
    let a2 = ext_a.join("wave4a.md");
    let a_env = ext_a.join(".env");
    let b1 = ext_b.join("other.md");
    let c1 = ext_c.join("third.md");
    let c_env = ext_c.join(".env");
    std::fs::write(&a1, "KINTO-H01 details\n").unwrap();
    std::fs::write(&a2, "WAVE4A verification\n").unwrap();
    std::fs::write(&a_env, "SECRET=topsecret\n").unwrap();
    std::fs::write(&b1, "OTHER report\n").unwrap();
    std::fs::write(&c1, "THIRD report\n").unwrap();
    std::fs::write(&c_env, "SECRET2=topsecret\n").unwrap();

    let (_log, ctx) = make_exec_ctx(&ws);
    let session_id = SessionId::from_string("sess-m10-out-of-scope-read");
    qioqio_tools::explicit_read_grants::clear_session_read_grants(&session_id);
    let pctx = PluginContext {
        session_id: session_id.clone(),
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
    let tctx = ToolContext::new(session_id.clone(), ctx.agent_id.clone(), ws.clone());

    let approver = Arc::new(ScriptedApprover {
        answers: Mutex::new(vec![
            AskUserResponse {
                answered: true,
                answer: "4) Deny".to_owned(),
            },
            AskUserResponse {
                answered: true,
                answer: "1) Allow once".to_owned(),
            },
            AskUserResponse {
                answered: true,
                answer: format!("2) Allow reading {} for this session", ext_a.display()),
            },
            AskUserResponse {
                answered: true,
                answer: "3) Allow all external reads for this session".to_owned(),
            },
        ]),
        questions: Mutex::new(Vec::new()),
    });
    let m10 = SafetyGuardPlugin::new(SafetyGuardConfig::default(), Some(approver.clone()));
    let read_tool = Arc::new(qioqio_tools::ReadTool::new());

    let run_read = |path: &std::path::Path| {
        let m10 = &m10;
        let pctx = &pctx;
        let tctx = &tctx;
        let rt = Arc::clone(&read_tool);
        let p = path.display().to_string();
        async move {
            let tc = tctx.clone();
            m10.wrap_tool_call(
                pctx,
                tctx,
                ToolCallSpec::new(ToolCallId::new(), "read", json!({ "path": p })),
                ToolCallNext::new(move |c| {
                    let (rt, tc) = (Arc::clone(&rt), tc.clone());
                    Box::pin(async move { rt.execute(c.arguments, &tc).await })
                }),
            )
            .await
        }
    };

    // 1. Deny -> returns escapes allowed scope soft error.
    let deny_out = run_read(&a1).await.expect("soft block on deny");
    assert!(deny_out.is_error);
    assert!(deny_out.content.contains("escapes allowed scope"), "unexpected deny error: {}", deny_out.content);
    {
        let qs = approver.questions.lock().unwrap();
        assert_eq!(qs.len(), 1);
        assert!(!qs[0].high_risk);
        let parsed = parse_read_scope_approval_question(&qs[0].question).expect("parse question");
        assert_eq!(parsed.0, "read");
        assert!(parsed.1.ends_with("kinto.md"));
        assert_eq!(qs[0].options.len(), 4);
    }

    // 2. Allow once -> reads a1 via one-shot task-local grant, does NOT persist for next call.
    let out_once = run_read(&a1).await.unwrap();
    assert!(!out_once.is_error);
    assert!(out_once.content.contains("KINTO-H01 details"));
    assert_eq!(approver.questions.lock().unwrap().len(), 2);

    // 3. Allow reading ext_a for this session -> reads a1 AND sibling a2 without re-prompting.
    let out_dir1 = run_read(&a1).await.unwrap();
    assert!(out_dir1.content.contains("KINTO-H01 details"));
    assert_eq!(approver.questions.lock().unwrap().len(), 3);
    let out_dir2 = run_read(&a2).await.unwrap();
    assert!(out_dir2.content.contains("WAVE4A verification"));
    assert_eq!(
        approver.questions.lock().unwrap().len(),
        3,
        "sibling file in granted directory must not re-prompt"
    );

    // Sensitive file inside granted directory MUST still fail immediately without prompting.
    let env_out = run_read(&a_env).await.expect("soft block on .env");
    assert!(env_out.is_error);
    assert!(env_out.content.contains("sensitive file"), "unexpected env error: {}", env_out.content);
    assert_eq!(approver.questions.lock().unwrap().len(), 3);

    // Writes to granted read directory MUST remain blocked (never exempted by read grants).
    let write_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "write",
                json!({ "path": ext_a.join("evil.txt").display().to_string(), "content": "x" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("written")) })),
        )
        .await
        .expect("soft block on out-of-scope write");
    assert!(write_out.is_error);
    assert!(write_out.content.contains("escapes allowed scope"), "write not blocked: {}", write_out.content);

    // 4. Allow all external reads for this session -> reads b1 AND c1 without further prompts.
    let out_b = run_read(&b1).await.unwrap();
    assert!(out_b.content.contains("OTHER report"));
    assert_eq!(approver.questions.lock().unwrap().len(), 4);
    let out_c = run_read(&c1).await.unwrap();
    assert!(out_c.content.contains("THIRD report"));
    assert_eq!(
        approver.questions.lock().unwrap().len(),
        4,
        "session-wide external read grant must allow other external dirs without re-prompting"
    );

    // Sensitive files and docker.sock MUST still be blocked even with session-wide external reads.
    let c_env_out = run_read(&c_env).await.expect("soft block on c_env");
    assert!(c_env_out.is_error);
    assert!(c_env_out.content.contains("sensitive file"), "env bypassed: {}", c_env_out.content);
    let sock_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "read",
                json!({ "path": "/var/run/docker.sock" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("sock")) })),
        )
        .await
        .expect("soft block on docker.sock");
    assert!(sock_out.is_error);
    assert!(sock_out.content.contains("docker.sock"), "docker.sock bypassed: {}", sock_out.content);

    qioqio_tools::explicit_read_grants::clear_session_read_grants(&session_id);
}

#[tokio::test]
async fn m10_test_guard_returns_recoverable_conflict_and_exempts_session_created_tests() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("tests")).unwrap();
    std::fs::write(
        ws.join("tests/existing.t.sol"),
        "contract Existing {\n    function test_ok() public {\n        assertEq(1, 1);\n    }\n}\n",
    )
    .unwrap();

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
    let m10 = SafetyGuardPlugin::default();

    // 1. An `edit` with unmatched old_text on a pre-existing `.t.sol` file MUST return a
    // recoverable `CoreError::Conflict`, NEVER a fatal `CoreError::SafetyViolation`.
    let conflict_err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("edit-miss"),
                "edit",
                json!({
                    "path": "tests/existing.t.sol",
                    "edits": [{ "old_text": "function nonexistent()", "new_text": "function nope()" }]
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) })),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(conflict_err, qioqio_core::CoreError::Conflict(_)),
        "edit mismatch must be a recoverable Conflict, not SafetyViolation: {conflict_err:?}"
    );
    assert!(
        !conflict_err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX),
        "edit mismatch must not carry HARNESS_POLICY_BLOCK prefix: {conflict_err}"
    );

    // 2. Creating a brand-new `.t.sol` PoC in this session and then modifying its assertions
    // via `edit` / `write` must NOT trigger `protect_existing_tests`.
    let poc_rel = "pocs/asr/test/ASRLiveFork.t.sol";
    let poc_abs = ws.join(poc_rel);
    std::fs::create_dir_all(poc_abs.parent().unwrap()).unwrap();
    let initial_poc = "contract ASRLiveForkTest {\n    function test_fork() public {\n        assertEq(1, 1);\n    }\n}\n";
    let poc_abs_for_write = poc_abs.clone();
    m10.wrap_tool_call(
        &pctx,
        &tctx,
        ToolCallSpec::new(
            ToolCallId::from_string("create-poc"),
            "write",
            json!({ "path": poc_rel, "content": initial_poc }),
        ),
        ToolCallNext::new(move |_| {
            let p = poc_abs_for_write.clone();
            Box::pin(async move {
                std::fs::write(&p, initial_poc).unwrap();
                Ok(ToolOutput::ok("wrote")
                    .with_metadata("path", json!(p.display().to_string()))
                    .with_metadata("created", json!(true)))
            })
        }),
    )
    .await
    .unwrap();

    let edit_ok = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("edit-poc-assert"),
                "edit",
                json!({
                    "path": poc_rel,
                    "edits": [{ "old_text": "assertEq(1, 1);", "new_text": "assertEq(2, 2);" }]
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("edited")) })),
        )
        .await
        .expect("editing assertions in session-created PoC test must succeed without HITL block");
    assert_eq!(edit_ok.content, "edited");

    // 3. Pre-existing test file remains protected (soft block).
    let pre_out = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("tamper-existing"),
                "edit",
                json!({
                    "path": "tests/existing.t.sol",
                    "edits": [{ "old_text": "        assertEq(1, 1);\n", "new_text": "" }]
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) })),
        )
        .await
        .expect("pre-existing test file block returns soft ToolOutput::err");
    assert!(
        pre_out.is_error && pre_out.metadata.get("policy_blocked") == Some(&json!(true)),
        "pre-existing test file must stay protected: {pre_out:?}"
    );

    // 4. Fresh SafetyGuardPlugin (simulating session resume) with rehydrated created files
    // also allows editing the previously created PoC test.
    let resumed_m10 = SafetyGuardPlugin::default();
    resumed_m10
        .register_session_created_files(&ctx.session_id, [poc_abs.clone()])
        .await;
    let resumed_ok = resumed_m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("resumed-edit-poc"),
                "write",
                json!({ "path": poc_rel, "content": "contract ASRLiveForkTest {}\n" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("rewritten")) })),
        )
        .await
        .expect("rehydrated session-created test file must stay editable after resume");
    assert_eq!(resumed_ok.content, "rewritten");
}

#[tokio::test]
async fn m10_and_m02_escalate_all_policy_blocks_to_hitl_without_silent_denial() {
    use std::sync::Mutex;
    use qioqio_plugins::m02_progressive_skills::{
        ActiveSkillContract, StaticSkillCommandGuardPlugin,
    };
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        SafetyGuardConfig,
    };
    use regex::Regex;

    struct RecordingHitl {
        approve: bool,
        reasons: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl HitlApprover for RecordingHitl {
        async fn request_approval(&self, req: ApprovalRequest) -> qioqio_core::CoreResult<ApprovalResponse> {
            self.reasons.lock().unwrap().push(req.reason);
            Ok(ApprovalResponse {
                approved: self.approve,
                note: (!self.approve).then(|| "operator clicked deny".to_owned()),
            })
        }

        async fn ask_user(&self, _req: AskUserRequest) -> qioqio_core::CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: false,
                answer: String::new(),
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join(".env"), "TOKEN=secret_ok\n").unwrap();
    std::fs::write(ws.join(".aiignore"), "hidden.txt\n").unwrap();
    std::fs::write(ws.join("hidden.txt"), "HIDDEN_OK\n").unwrap();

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

    // 1. M10 with `escalate_policy_blocks_to_hitl = true`:
    //    docker.sock, .env, .aiignore, denied_command_patterns, web_fetch egress, web_search offline
    //    ALL prompt HITL and succeed when approved.
    let hitl_allow = Arc::new(RecordingHitl {
        approve: true,
        reasons: Mutex::new(Vec::new()),
    });
    let cfg = SafetyGuardConfig {
        escalate_policy_blocks_to_hitl: true,
        denied_command_patterns: vec![r"^\s*dangerous_cmd\b".to_owned()],
        ..SafetyGuardConfig::default()
    };
    let m10 = SafetyGuardPlugin::new(cfg, Some(hitl_allow.clone()));

    let out_env = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({ "path": ".env" })),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ENV_OK")) })),
        )
        .await
        .expect("approved .env read must succeed");
    assert_eq!(out_env.content, "ENV_OK");

    let out_ign = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({ "path": "hidden.txt" })),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("HIDDEN_OK")) })),
        )
        .await
        .expect("approved .aiignore read must succeed");
    assert_eq!(out_ign.content, "HIDDEN_OK");

    let out_sock = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "read",
                json!({ "path": "/var/run/docker.sock" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("SOCK_OK")) })),
        )
        .await
        .expect("approved docker.sock read must succeed");
    assert_eq!(out_sock.content, "SOCK_OK");

    let out_denied_cmd = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "bash_pty",
                json!({ "command": "dangerous_cmd --test" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("CMD_OK")) })),
        )
        .await
        .expect("approved denied_command_patterns match must succeed");
    assert_eq!(out_denied_cmd.content, "CMD_OK");

    let out_wf = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "web_fetch",
                json!({ "url": "http://127.0.0.1:8080/health" }),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async {
                    if qioqio_tools::web::is_egress_key_approved("http://127.0.0.1:8080/health") {
                        Ok(ToolOutput::ok("FETCH_OK"))
                    } else {
                        Ok(ToolOutput::err(
                            "egress policy blocked 'http://127.0.0.1:8080/health': loopback IP",
                        ))
                    }
                })
            }),
        )
        .await
        .expect("approved web_fetch egress must succeed on retry");
    assert!(!out_wf.is_error);
    assert_eq!(out_wf.content, "FETCH_OK");

    let out_ws = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "web_search",
                json!({ "query": "rust tokio" }),
            ),
            ToolCallNext::new(|_| {
                Box::pin(async {
                    if qioqio_tools::web::is_egress_key_approved("web_search") {
                        Ok(ToolOutput::ok("SEARCH_OK"))
                    } else {
                        Ok(ToolOutput::err(
                            "web_search blocked: outbound web access is disabled by offline egress policy.",
                        ))
                    }
                })
            }),
        )
        .await
        .expect("approved web_search offline egress must succeed on retry");
    assert!(!out_ws.is_error);
    assert_eq!(out_ws.content, "SEARCH_OK");

    let reasons = hitl_allow.reasons.lock().unwrap().clone();
    assert_eq!(
        reasons.len(),
        6,
        "all 6 M10 guard hits must prompt operator via High-Risk HITL: {reasons:?}"
    );
    assert!(
        reasons.iter().all(|r| r.starts_with("High-risk action:")),
        "all escalated M10 prompts must be High-Risk: {reasons:?}"
    );

    // 2. M02 StaticSkillCommandGuardPlugin with HITL escalation:
    //    approving runs the command; denying blocks cleanly.
    let contract = ActiveSkillContract {
        name: "audit-skill".to_owned(),
        sha256: "deadbeef".to_owned(),
        unlock_tools: Vec::new(),
        forbid_cmd_patterns: vec![(
            r"\bforbidden_tool\b".to_owned(),
            Regex::new(r"\bforbidden_tool\b").unwrap(),
        )],
        forbid_cmd_hint: Some("Use safer wrapper instead".to_owned()),
        on_stop_check: Vec::new(),
        iron_rules: Vec::new(),
        synthesizer_rules: Vec::new(),
        reasoning_prohibitions: Vec::new(),
        imprints: Vec::new(),
    };
    let hitl_m02_allow = Arc::new(RecordingHitl {
        approve: true,
        reasons: Mutex::new(Vec::new()),
    });
    let m02_allow = StaticSkillCommandGuardPlugin::new(vec![contract.clone()])
        .with_hitl_escalation(hitl_m02_allow.clone());
    let m02_ok = m02_allow
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "bash_pty",
                json!({ "command": "forbidden_tool --go" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("M02_ALLOW_OK")) })),
        )
        .await
        .expect("approved M02 forbid_cmd_regex command must execute");
    assert!(!m02_ok.is_error);
    assert_eq!(m02_ok.content, "M02_ALLOW_OK");
    assert_eq!(hitl_m02_allow.reasons.lock().unwrap().len(), 1);
    assert!(
        hitl_m02_allow.reasons.lock().unwrap()[0].starts_with("High-risk action:"),
        "M02 HITL escalation must be marked High-Risk"
    );

    let hitl_m02_deny = Arc::new(RecordingHitl {
        approve: false,
        reasons: Mutex::new(Vec::new()),
    });
    let m02_deny = StaticSkillCommandGuardPlugin::new(vec![contract])
        .with_hitl_escalation(hitl_m02_deny.clone());
    let m02_blocked = m02_deny
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "bash_pty",
                json!({ "command": "forbidden_tool --go" }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("UNREACHABLE")) })),
        )
        .await
        .expect("M02 operator deny returns structured ToolOutput::err");
    assert!(m02_blocked.is_error);
    assert_eq!(hitl_m02_deny.reasons.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn m10_interactive_budget_escalates_on_main_agent_and_fails_cleanly_on_subagent() {
    use std::sync::Mutex;
    use qioqio_core::{CoreError, ModelHookContext, TokenUsage};
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse,
        BUDGET_OVERRIDE_APPROVAL_PREFIX, HitlApprover, SafetyGuardConfig,
        USER_DECLINED_BUDGET_PREFIX,
    };

    struct QueuedAskHitl {
        answers: Mutex<Vec<AskUserResponse>>,
        questions: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl HitlApprover for QueuedAskHitl {
        async fn request_approval(
            &self,
            _req: ApprovalRequest,
        ) -> qioqio_core::CoreResult<ApprovalResponse> {
            Ok(ApprovalResponse {
                approved: true,
                note: None,
            })
        }

        async fn ask_user(&self, req: AskUserRequest) -> qioqio_core::CoreResult<AskUserResponse> {
            assert!(req.high_risk);
            assert!(req.question.starts_with(BUDGET_OVERRIDE_APPROVAL_PREFIX));
            self.questions.lock().unwrap().push(req.question);
            let mut g = self.answers.lock().unwrap();
            Ok(if g.is_empty() {
                AskUserResponse {
                    answered: false,
                    answer: String::new(),
                }
            } else {
                g.remove(0)
            })
        }
    }

    let ws = TempDir::new().unwrap();
    let (_log, exec_ctx) = make_exec_ctx(ws.path());
    exec_ctx
        .session
        .set_budget_limits(BudgetLimits {
            max_steps: 2,
            max_tokens: 1_000,
            max_wall_secs: 0,
        })
        .await
        .unwrap();
    exec_ctx
        .session
        .record_usage(&TokenUsage {
            input_tokens: 800,
            output_tokens: 300,
            ..Default::default()
        })
        .await
        .unwrap();
    exec_ctx.session.increment_step().await.unwrap();
    exec_ctx.session.increment_step().await.unwrap();

    let hitl = Arc::new(QueuedAskHitl {
        answers: Mutex::new(vec![
            AskUserResponse {
                answered: true,
                answer: "1) Extend limit and continue".to_owned(),
            },
            AskUserResponse {
                answered: true,
                answer: "2) Remove token limit for this session".to_owned(),
            },
        ]),
        questions: Mutex::new(Vec::new()),
    });
    let m10 = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            escalate_policy_blocks_to_hitl: true,
            max_steps_override: Some(2),
            max_tokens_override: Some(1_000),
            ..SafetyGuardConfig::default()
        },
        Some(hitl.clone()),
    );

    let main_pctx = PluginContext {
        session_id: exec_ctx.session_id.clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&exec_ctx.session),
        event_log: Arc::clone(&exec_ctx.event_log),
        blackboard: Arc::clone(&exec_ctx.blackboard),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut msgs = Vec::new();
    let mut visible_tool_mask = None;
    let mut model_ctx = ModelHookContext {
        step: 2,
        static_system_prefix: "sys",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut visible_tool_mask,
        pinned_constraints: &[],
        role: "worker",
    };
    m10.before_model(&main_pctx, &mut model_ctx)
        .await
        .expect("main agent budget hits must extend/remove cleanly when operator approves");
    assert_eq!(hitl.questions.lock().unwrap().len(), 2);
    let updated = exec_ctx.session.budget_limits().await;
    assert_eq!(updated.max_steps, 52);
    assert_eq!(updated.max_tokens, 0);

    // Operator declining returns BudgetExceeded stamped with USER_DECLINED_BUDGET_PREFIX.
    let deny_hitl = Arc::new(QueuedAskHitl {
        answers: Mutex::new(vec![AskUserResponse {
            answered: true,
            answer: "3) Stop and report progress".to_owned(),
        }]),
        questions: Mutex::new(Vec::new()),
    });
    let m10_deny = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            escalate_policy_blocks_to_hitl: true,
            max_steps_override: Some(1),
            ..SafetyGuardConfig::default()
        },
        Some(deny_hitl.clone()),
    );
    let err = m10_deny
        .before_model(&main_pctx, &mut model_ctx)
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::BudgetExceeded(ref r) if r.starts_with(USER_DECLINED_BUDGET_PREFIX)),
        "declined budget hit must stamp USER_DECLINED_BUDGET_PREFIX, got {err:?}"
    );

    // Subagent (`agent_id = "subagent-..."`) MUST NOT prompt HITL directly; it returns
    // CoreError::BudgetExceeded so the orchestrator can produce a resumable handoff for the parent.
    let sub_hitl = Arc::new(QueuedAskHitl {
        answers: Mutex::new(Vec::new()),
        questions: Mutex::new(Vec::new()),
    });
    let m10_sub = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            escalate_policy_blocks_to_hitl: true,
            max_steps_override: Some(1),
            ..SafetyGuardConfig::default()
        },
        Some(sub_hitl.clone()),
    );
    let mut sub_pctx = main_pctx;
    sub_pctx.agent_id = AgentId::from_string("subagent-hunter");
    let sub_err = m10_sub
        .before_model(&sub_pctx, &mut model_ctx)
        .await
        .unwrap_err();
    assert!(matches!(sub_err, CoreError::BudgetExceeded(_)));
    assert!(
        sub_hitl.questions.lock().unwrap().is_empty(),
        "subagent budget hit must never pop a direct HITL prompt"
    );
}
