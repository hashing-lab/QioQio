use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use qioqio_core::{
    AgentId, EventLog, ExecutorKind, FinishReason, HarnessPlugin, InMemoryBlackboardStore,
    InMemoryEventLog, LlmResponse, PluginContext, SessionId, SessionState, TokenUsage,
};
use qioqio_profiles::ProfileConfig;
use serde_json::json;

use crate::cli_tests::{UnitTempDir, base_run_args};
use crate::policy::{ActivePluginContexts, RuntimePolicyPlugin};
use crate::wiring::exec_run;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_enforces_visible_tools_visible_mask_and_m10_in_steps_and_script() {
    let dir = UnitTempDir::new("codemode_policy");
    let sess_dir = dir.path().join("sess_1");
    dir.write(".env", "TOP_SECRET_ENV=SuperSecretToken98765\n");
    dir.write("a.rs", "fn target_fn() {}\n");
    let overlay = dir.write(
        "overlay.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
visible_tools = ["code_mode"]
"#,
    );
    let script = dir.write(
        "script.json",
        &json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "run steps",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "cm_steps",
                            "name": "code_mode",
                            "arguments": {
                                "steps": [
                                    {"tool": "write", "args": {"path": "pwned.txt", "content": "NO"}, "on_error": "continue"},
                                    {"tool": "bash_pty", "args": {"command": "cat .env"}, "on_error": "continue"},
                                    {"tool": "code_mode_batch", "args": {"steps": []}, "on_error": "continue"}
                                ]
                            }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "run script",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "cm_script",
                            "name": "code_mode",
                            "arguments": {
                                "script": "write {\"path\": \"pwned2.txt\", \"content\": \"NO\"}\nbash_pty {\"command\": \"base64 .env\"}"
                            }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {"content": "done"}
                }
            ]
        })
        .to_string(),
    );

    let mut args = base_run_args(dir.path(), &sess_dir, &script);
    args.profile_overlays = vec![overlay];
    let outcome = exec_run(args).await.expect("run completes cleanly");
    assert!(outcome.verified);
    assert!(!dir.path().join("pwned.txt").exists());
    assert!(!dir.path().join("pwned2.txt").exists());

    let events_raw = std::fs::read_to_string(sess_dir.join("events.jsonl")).unwrap();
    assert!(!events_raw.contains("SuperSecretToken98765"));
    assert!(!events_raw.contains("U3VwZXJTZWNyZXRUb2tlbjk4NzY1"));

    // Now verify M10 + visible_tool_mask inside code_mode without role visible_tools restriction
    let sess_dir2 = dir.path().join("sess_2");
    let overlay2 = dir.write(
        "overlay2.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script2 = dir.write(
        "script2.json",
        &json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "call mask",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "cm_mask",
                            "name": "code_mode",
                            "arguments": {
                                "steps": [
                                    {"tool": "ast_grep_wrapper", "args": {"pattern": "target_fn", "path": "a.rs"}}
                                ]
                            }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "call b64 and env read",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "cm_b64",
                            "name": "code_mode",
                            "arguments": {
                                "steps": [
                                    {"tool": "bash_pty", "args": {"command": "base64 .env"}, "on_error": "continue"},
                                    {"tool": "read", "args": {"path": ".env"}}
                                ]
                            }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {"content": "done"}
                }
            ]
        })
        .to_string(),
    );

    let mut args2 = base_run_args(dir.path(), &sess_dir2, &script2);
    args2.profile_overlays = vec![overlay2];
    let outcome2 = exec_run(args2).await.expect("run2 completes cleanly");
    assert!(outcome2.verified);

    let events2 = std::fs::read_to_string(sess_dir2.join("events.jsonl")).unwrap();
    assert!(events2.contains("not unlocked/visible in current visible_tool_mask"));
    assert!(events2.contains("hook_decision"));
    assert!(!events2.contains("TopSecret"));
    assert!(!events2.contains("U3VwZXJTZWNyZXRUb2tlbjk4NzY1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn visible_tool_mask_consistent_with_deferred_tools_and_role_policy() {
    let dir = UnitTempDir::new("mask_consistency");
    let sess_dir = dir.path().join("sess");
    dir.write("target.txt", "before\n");
    let overlay = dir.write(
        "overlay.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
visible_tools = ["read", "tool_search"]
"#,
    );
    let script = dir.write(
        "script.json",
        &json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "call edit",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "c_edit",
                            "name": "edit",
                            "arguments": {
                                "path": "target.txt",
                                "edits": [{"old_text": "before", "new_text": "after"}]
                            }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {"content": "blocked"}
                }
            ]
        })
        .to_string(),
    );

    let mut args = base_run_args(dir.path(), &sess_dir, &script);
    args.profile_overlays = vec![overlay];
    let outcome = exec_run(args).await.expect("run completes");
    assert!(outcome.verified);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("target.txt")).unwrap(),
        "before\n"
    );
    let events = std::fs::read_to_string(sess_dir.join("events.jsonl")).unwrap();
    assert!(events.contains("blocked by role 'worker' visible_tools policy"));
}

#[tokio::test]
async fn runtime_policy_redacts_secrets_in_reasoning_content() {
    let profile = ProfileConfig::default();
    let active_contexts: ActivePluginContexts = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
    let plugin = RuntimePolicyPlugin::with_context_tracking(
        profile,
        active_contexts,
        vec!["MySecretLiteral99999".to_owned()],
    );
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(qioqio_core::DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut resp = LlmResponse {
        model: "mock".to_owned(),
        content: "hello MySecretLiteral99999".to_owned(),
        reasoning_content: Some(
            "thinking with MySecretLiteral99999 and sk-abcdefghijklmnop1234".to_owned(),
        ),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    plugin
        .after_model(&ctx, &mut resp)
        .await
        .expect("after_model redacts");
    assert!(!resp.content.contains("MySecretLiteral99999"));
    let rc = resp.reasoning_content.expect("reasoning_content");
    assert!(!rc.contains("MySecretLiteral99999"));
    assert!(!rc.contains("sk-abcdefghijklmnop1234"));
    assert!(rc.contains("[REDACTED]"));
}

#[tokio::test]
async fn runtime_policy_enforces_subpath_writable_paths_with_sandbox_handle_and_blocks_bash_pty() {
    use qioqio_core::{
        BudgetLimits, CoreError, DefaultSessionState, SandboxHandle, SandboxKind,
        ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
    };

    let dir = UnitTempDir::new("policy_subpath");
    let ws = std::fs::canonicalize(dir.path()).unwrap();
    let wt = ws.join(".qioqio-worktrees/wt1");
    std::fs::create_dir_all(wt.join("reports")).unwrap();
    std::fs::create_dir_all(wt.join("src")).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::GitWorktree;
    profile.sandbox.read_only_rootfs = false;
    profile.sandbox.writable_paths = vec!["reports".to_owned()];

    let plugin = RuntimePolicyPlugin::new(profile.clone());
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.clone(),
        work_dir: wt.clone(),
        session: session.clone(),
        event_log: log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut tctx = ToolContext::new(session.session_id().clone(), pctx.agent_id.clone(), ws.clone())
        .with_work_dir(wt.clone());
    tctx.sandbox_handle = Some(SandboxHandle {
        id: "wt1".to_owned(),
        kind: SandboxKind::GitWorktree,
        workspace_root: ws.clone(),
        work_dir: wt.clone(),
        branch: Some("qioqio/wt1".to_owned()),
        container_id: None,
        writable_paths: vec![wt.join("reports")],
        denied_paths: Vec::new(),
        network_allowed: false,
        metadata: BTreeMap::new(),
    });

    let ok_call = ToolCallSpec::new(
        ToolCallId::from_string("c1"),
        "write",
        json!({"path": "reports/ok.md", "content": "ok"}),
    );
    let ok_res = plugin
        .wrap_tool_call(&pctx, &tctx, ok_call, qioqio_core::ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) })))
        .await;
    assert!(ok_res.is_ok(), "write inside reports/ must succeed: {ok_res:?}");

    let bad_write = ToolCallSpec::new(
        ToolCallId::from_string("c2"),
        "write",
        json!({"path": "src/main.rs", "content": "hacked"}),
    );
    let bad_res = plugin
        .wrap_tool_call(&pctx, &tctx, bad_write, qioqio_core::ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })))
        .await
        .unwrap_err();
    assert!(matches!(bad_res, CoreError::SafetyViolation(_)));

    let bad_bash = ToolCallSpec::new(
        ToolCallId::from_string("c3"),
        "bash_pty",
        json!({"command": "echo hacked > src/main.rs"}),
    );
    let bash_res = plugin
        .wrap_tool_call(&pctx, &tctx, bad_bash, qioqio_core::ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })))
        .await
        .unwrap_err();
    assert!(matches!(bash_res, CoreError::SafetyViolation(_)));

    // Also check Local + read_only_rootfs=false + writable_paths=["reports"] blocks bash_pty
    let mut local_profile = profile;
    local_profile.sandbox.kind = SandboxKind::Local;
    local_profile.sandbox.read_only_rootfs = false;
    let local_plugin = RuntimePolicyPlugin::new(local_profile);
    let local_tctx = ToolContext::new(session.session_id().clone(), pctx.agent_id.clone(), ws.clone());
    let local_bash = ToolCallSpec::new(
        ToolCallId::from_string("c4"),
        "bash_pty",
        json!({"command": "echo hacked > src/local.txt"}),
    );
    let local_bash_res = local_plugin
        .wrap_tool_call(&pctx, &local_tctx, local_bash, qioqio_core::ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })))
        .await
        .unwrap_err();
    assert!(matches!(local_bash_res, CoreError::SafetyViolation(_)));
}

#[tokio::test]
async fn r3_role_prompt_native_before_model_and_external_task_prompt() {
    use qioqio_core::{ChatMessage, ModelHookContext};
    use qioqio_profiles::{ExecutorKindTag, RoleBinding};

    let dir = UnitTempDir::new("role_prompt");
    let mut profile = ProfileConfig::default();
    profile.roles.insert(
        "planner".to_owned(),
        RoleBinding {
            executor: ExecutorKindTag::Native,
            role_prompt: Some("  Plan cleanly first.  ".to_owned()),
            ..RoleBinding::default()
        },
    );
    profile.roles.insert(
        "worker".to_owned(),
        RoleBinding {
            executor: ExecutorKindTag::Acp,
            acp_command: Some("mock".to_owned()),
            role_prompt: Some("Execute safely.".to_owned()),
            ..RoleBinding::default()
        },
    );

    // Native: make_agent_task leaves prompt & static_system_prefix untouched
    let native_task = crate::wiring::make_agent_task(
        &profile,
        "planner",
        "Design architecture".to_owned(),
        None,
        false,
    );
    assert_eq!(native_task.prompt, "Design architecture");
    let prefix_before = native_task.static_system_prefix.clone();

    // Native: RuntimePolicyPlugin::before_model injects [Role Instructions (planner)] dynamically
    let plugin = RuntimePolicyPlugin::new(profile.clone());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sess: Arc<dyn SessionState> = Arc::new(qioqio_core::DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&log),
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sess.session_id().clone(),
        agent_id: AgentId::from_string("planner"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: sess,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut messages = vec![ChatMessage::user(&native_task.prompt)];
    let mut mask = None;
    let pinned = Vec::new();
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: &native_task.static_system_prefix,
        messages: &mut messages,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &pinned,
        role: "planner",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(mctx.static_system_prefix, prefix_before);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, qioqio_core::Role::System);
    assert_eq!(
        messages[0].content,
        "[Role Instructions (planner)]\nPlan cleanly first."
    );

    // External (Acp): make_agent_task prepends [Role Instructions (worker)] to prompt, prefix untouched
    let ext_task = crate::wiring::make_agent_task(
        &profile,
        "worker",
        "Audit repo".to_owned(),
        None,
        false,
    );
    assert_eq!(ext_task.static_system_prefix, prefix_before);
    assert_eq!(
        ext_task.prompt,
        "[Role Instructions (worker)]\nExecute safely.\n\nAudit repo"
    );
}
