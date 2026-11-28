//! Library target for `qioqio-cli`, exposing command parsing, mock scripting, policy bridges, and wiring.

pub mod commands;
pub mod interactive;
pub mod mock_script;
pub mod policy;
pub mod progress;
pub mod wiring;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use clap::{CommandFactory, Parser};
    use qioqio_core::{
        AgentId, EventLog, ExecutorKind, FinishReason, HarnessPlugin, InMemoryBlackboardStore,
        InMemoryEventLog, LlmRequest, LlmResponse, PluginContext, SessionId, SessionState,
        TokenUsage,
    };
    use qioqio_evals::MockScript;
    use qioqio_profiles::ProfileConfig;
    use serde_json::json;

    use crate::commands::{ChatUiMode, Cli, Commands, EvalArgs, EvalOutputFormat, RunArgs};
    use crate::mock_script::ScriptedMockLlm;
    use crate::policy::{ActivePluginContexts, RuntimePolicyPlugin};
    use crate::wiring::{exec_eval, exec_run};

    static UNIT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct UnitTempDir(PathBuf);

    impl UnitTempDir {
        fn new(prefix: &str) -> Self {
            let seq = UNIT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "qioqio_cli_unit_{prefix}_{}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create unit temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.0.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).expect("create parent dirs");
            }
            std::fs::write(&p, content).expect("write file");
            p
        }
    }

    impl Drop for UnitTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn base_run_args(workdir: &Path, session_dir: &Path, mock_script: &Path) -> RunArgs {
        RunArgs {
            profile: "software-dev".to_owned(),
            model_profile: None,
            profile_overlays: Vec::new(),
            profiles_dir: None,
            prompt: "test".to_owned(),
            steering: Vec::new(),
            follow_ups: Vec::new(),
            workdir: workdir.to_path_buf(),
            mock_script: Some(mock_script.to_path_buf()),
            disable_scaffolds: false,
            session_dir: Some(session_dir.to_path_buf()),
            model: None,
            provider: None,
            sandbox: None,
            topology: None,
            max_steps: None,
            max_tokens: None,
            max_wall_secs: None,
            set_overrides: Vec::new(),
            unset_overrides: Vec::new(),
            json: true,
            progress: false,
            no_progress: false,
        }
    }

    #[test]
    fn cli_exposes_all_expected_subcommands() {
        let cmd = Cli::command();
        let sub_names: Vec<&str> = cmd.get_subcommands().map(clap::Command::get_name).collect();
        for expected in [
            "run",
            "chat",
            "recommend",
            "replay",
            "tree",
            "agents",
            "bb",
            "bb-mcp",
            "eval",
        ] {
            assert!(
                sub_names.contains(&expected),
                "missing subcommand '{expected}' in {sub_names:?}"
            );
        }
    }

    #[test]
    fn chat_args_defaults_and_flags_parse_correctly() {
        Cli::command().debug_assert();

        let bare_cli = Cli::try_parse_from(["qioqio-harness"])
            .expect("parse bare binary with zero args");
        assert!(bare_cli.command.is_none());
        assert_eq!(bare_cli.chat.profile, "software-dev");
        assert_eq!(bare_cli.chat.workdir, PathBuf::from("."));
        assert_eq!(bare_cli.chat.ui, ChatUiMode::Auto);
        assert!(bare_cli.chat.model.is_none());
        assert!(bare_cli.chat.provider.is_none());
        assert!(bare_cli.chat.sandbox.is_none());

        let bare_flags_cli = Cli::try_parse_from([
            "qioqio-harness",
            "--ui",
            "plain",
            "--model",
            "glm-4.7",
            "--provider",
            "anthropic",
            "--sandbox",
            "local",
        ])
        .expect("parse bare binary with flattened chat flags");
        assert!(bare_flags_cli.command.is_none());
        assert_eq!(bare_flags_cli.chat.ui, ChatUiMode::Plain);
        assert_eq!(bare_flags_cli.chat.model.as_deref(), Some("glm-4.7"));
        assert_eq!(bare_flags_cli.chat.provider.as_deref(), Some("anthropic"));
        assert_eq!(bare_flags_cli.chat.sandbox.as_deref(), Some("local"));

        let default_cli = Cli::try_parse_from(["qioqio-harness", "chat"])
            .expect("parse bare chat command");
        match default_cli.command {
            Some(Commands::Chat(args)) => {
                assert_eq!(args.profile, "software-dev");
                assert_eq!(args.workdir, PathBuf::from("."));
                assert_eq!(args.ui, ChatUiMode::Auto);
                assert!(args.model_profile.is_none());
                assert!(args.profile_overlays.is_empty());
                assert!(args.profiles_dir.is_none());
                assert!(args.session_dir.is_none());
                assert!(args.resume.is_none());
                assert!(args.prompt.is_none());
                assert!(args.mock_script.is_none());
                assert!(!args.disable_scaffolds);
                assert!(args.model.is_none());
                assert!(args.provider.is_none());
                assert!(args.sandbox.is_none());
            }
            other => panic!("expected Some(Commands::Chat), got {other:?}"),
        }

        let full_cli = Cli::try_parse_from([
            "qioqio-harness",
            "chat",
            "--profile",
            "code-audit",
            "--model-profile",
            "claude",
            "--profile-overlay",
            "a.toml",
            "--profile-overlay",
            "b.toml",
            "--profiles-dir",
            "/tmp/profiles",
            "--workdir",
            "/tmp/ws",
            "--session-dir",
            "/tmp/sess",
            "--resume",
            "/tmp/sess/events.jsonl",
            "--ui",
            "plain",
            "--prompt",
            "hello",
            "--mock-script",
            "mock.json",
            "--disable-scaffolds",
            "--model",
            "claude-sonnet-4-5",
            "--provider",
            "anthropic",
            "--sandbox",
            "local",
        ])
        .expect("parse chat command with all flags");
        match full_cli.command {
            Some(Commands::Chat(args)) => {
                assert_eq!(args.profile, "code-audit");
                assert_eq!(args.model_profile.as_deref(), Some("claude"));
                assert_eq!(
                    args.profile_overlays,
                    vec![PathBuf::from("a.toml"), PathBuf::from("b.toml")]
                );
                assert_eq!(args.profiles_dir, Some(PathBuf::from("/tmp/profiles")));
                assert_eq!(args.workdir, PathBuf::from("/tmp/ws"));
                assert_eq!(args.session_dir, Some(PathBuf::from("/tmp/sess")));
                assert_eq!(args.resume, Some(PathBuf::from("/tmp/sess/events.jsonl")));
                assert_eq!(args.ui, ChatUiMode::Plain);
                assert_eq!(args.prompt.as_deref(), Some("hello"));
                assert_eq!(args.mock_script, Some(PathBuf::from("mock.json")));
                assert!(args.disable_scaffolds);
                assert_eq!(args.model.as_deref(), Some("claude-sonnet-4-5"));
                assert_eq!(args.provider.as_deref(), Some("anthropic"));
                assert_eq!(args.sandbox.as_deref(), Some("local"));
            }
            other => panic!("expected Some(Commands::Chat), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn mock_script_supports_sequential_and_role_fallback() {
        let json = r#"{
            "schema_version": 1,
            "turns": [
                {
                    "role": "planner",
                    "action": "response",
                    "response": { "content": "plan step" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "work step" }
                }
            ]
        }"#;
        let parsed = MockScript::from_json_str(json, "inline.json").expect("valid mock script");
        let script = Arc::new(ScriptedMockLlm::from_script("test-mock", parsed));
        assert!(script.has_unconsumed_role("planner"));
        assert!(script.has_unconsumed_role("worker"));
        assert!(!script.has_unconsumed_role("reviewer"));

        let planner = script.provider_for_role("planner");
        let req = LlmRequest {
            model: "mock-model".to_owned(),
            static_system_prefix: String::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };
        let resp = planner.complete(req).await.expect("planner completion");
        assert_eq!(resp.content, "plan step");
        assert!(!script.has_unconsumed_role("planner"));
    }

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
                            "content": "call patch",
                            "finish_reason": "tool_calls",
                            "tool_calls": [{
                                "call_id": "c_patch",
                                "name": "apply_patch",
                                "arguments": {
                                    "patch": "--- a/target.txt\n+++ b/target.txt\n@@ -1 +1 @@\n-before\n+after\n"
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eval_initializes_git_repo_for_default_software_dev_worktree() {
        let dir = UnitTempDir::new("eval_git_init");
        let overlay = dir.write(
            "overlay.toml",
            r#"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
        );
        let mock_script = dir.write(
            "script.json",
            &json!({
                "schema_version": 1,
                "turns": [
                    {
                        "role": "worker",
                        "action": "response",
                        "response": {
                            "content": "write out",
                            "finish_reason": "tool_calls",
                            "tool_calls": [{
                                "call_id": "w1",
                                "name": "write",
                                "arguments": {"path": "out.txt", "content": "WORKTREE_EVAL_OK"}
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
        let suite_path = dir.write(
            "suite.json",
            &json!({
                "schema_version": 1,
                "suite_name": "swdev_worktree_eval",
                "tasks": [{
                    "id": "task_git_wt",
                    "profile": "software-dev",
                    "profile_overlay": overlay.file_name().unwrap().to_str().unwrap(),
                    "prompt": "write out.txt",
                    "mock_script": mock_script.file_name().unwrap().to_str().unwrap(),
                    "repeats": 1,
                    "expected": {
                        "required_files": ["out.txt"],
                        "must_pass_verification": true
                    }
                }]
            })
            .to_string(),
        );

        let (val, _md) = exec_eval(EvalArgs {
            suite: suite_path,
            profiles_dir: None,
            disable_scaffolds: false,
            compare_deletion: false,
            out: None,
            format: Some(EvalOutputFormat::Json),
            json: true,
            progress: false,
            no_progress: false,
        })
        .await
        .expect("eval on software-dev git_worktree");

        assert_eq!(val["pass_at_1"].as_f64(), Some(1.0), "report: {val}");
        assert_eq!(val["pass_k"].as_f64(), Some(1.0), "report: {val}");
    }

    #[test]
    fn eval_args_infers_markdown_from_md_extension_unless_explicit() {
        let base = EvalArgs {
            suite: PathBuf::from("suite.json"),
            profiles_dir: None,
            disable_scaffolds: false,
            compare_deletion: true,
            out: Some(PathBuf::from("eval_ablation.md")),
            format: None,
            json: false,
            progress: false,
            no_progress: false,
        };
        assert_eq!(base.effective_output_format(), EvalOutputFormat::Markdown);

        let upper = EvalArgs {
            out: Some(PathBuf::from("REPORT.MD")),
            ..base
        };
        assert_eq!(upper.effective_output_format(), EvalOutputFormat::Markdown);

        let explicit_json = EvalArgs {
            suite: PathBuf::from("suite.json"),
            profiles_dir: None,
            disable_scaffolds: false,
            compare_deletion: true,
            out: Some(PathBuf::from("eval_ablation.md")),
            format: Some(EvalOutputFormat::Json),
            json: false,
            progress: false,
            no_progress: false,
        };
        assert_eq!(explicit_json.effective_output_format(), EvalOutputFormat::Json);

        let default_json = EvalArgs {
            suite: PathBuf::from("suite.json"),
            profiles_dir: None,
            disable_scaffolds: false,
            compare_deletion: true,
            out: Some(PathBuf::from("report.json")),
            format: None,
            json: false,
            progress: false,
            no_progress: false,
        };
        assert_eq!(default_json.effective_output_format(), EvalOutputFormat::Json);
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
}
