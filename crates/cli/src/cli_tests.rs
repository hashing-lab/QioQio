use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{CommandFactory, Parser};
use qioqio_core::LlmRequest;
use qioqio_evals::MockScript;
use serde_json::json;

use crate::commands::{ChatUiMode, Cli, Commands, EvalArgs, EvalOutputFormat, RunArgs};
use crate::mock_script::ScriptedMockLlm;
use crate::wiring::exec_eval;

static UNIT_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct UnitTempDir(PathBuf);

impl UnitTempDir {
    pub(super) fn new(prefix: &str) -> Self {
        let seq = UNIT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_cli_unit_{prefix}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create unit temp dir");
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn write(&self, rel: &str, content: &str) -> PathBuf {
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

pub(super) fn base_run_args(workdir: &Path, session_dir: &Path, mock_script: &Path) -> RunArgs {
    RunArgs {
        no_sandbox: false,
        profile: "software-dev".to_owned(),
        model_profile: None,
        profile_overlays: Vec::new(),
        profiles_dir: None,
        prompt: "test".to_owned(),
        positional_prompt: None,
        steering: Vec::new(),
        follow_ups: Vec::new(),
        workdir: workdir.to_path_buf(),
        mock_script: Some(mock_script.to_path_buf()),
        disable_scaffolds: false,
        session_dir: Some(session_dir.to_path_buf()),
        resume: None,
        resume_at: None,
        model: None,
        provider: None,
        context_window: None,
        compaction_trigger_pct: None,
        compaction_token_threshold: None,
        sandbox: None,
        topology: None,
        max_steps: None,
        max_tokens: None,
        max_wall_secs: None,
        set_overrides: Vec::new(),
        unset_overrides: Vec::new(),
        json: true,
        stream_json: false,
        progress: false,
        no_progress: false,
        untrusted_repo: false,
        add_dirs: Vec::new(),
        mcp_configs: Vec::new(),
        work_mode: crate::commands::WorkModeArg::Act,
        web_research: false,
        no_web_research: false,
    }
}

#[test]
fn cli_exposes_all_expected_subcommands() {
    let cmd = Cli::command();
    let sub_names: Vec<&str> = cmd.get_subcommands().map(clap::Command::get_name).collect();
    for expected in [
        "run",
        "chat",
        "review",
        "resume",
        "fork",
        "sessions",
        "doctor",
        "completion",
        "recommend",
        "replay",
        "tree",
        "agents",
        "bb",
        "bb-mcp",
        "eval",
        "schedule",
    ] {
        assert!(
            sub_names.contains(&expected),
            "missing subcommand '{expected}' in {sub_names:?}"
        );
    }

    // Positional prompt on bare CLI and `exec` alias on `run` + stdin resolution.
    let pos_chat = Cli::try_parse_from(["qioqio-harness", "explain this repo"])
        .expect("parse bare positional prompt");
    assert!(pos_chat.command.is_none());
    assert_eq!(pos_chat.chat.positional_prompt.as_deref(), Some("explain this repo"));

    let exec_cli = Cli::try_parse_from(["qioqio-harness", "exec", "fix bug"])
        .expect("parse exec alias");
    let Some(Commands::Run(run_args)) = exec_cli.command else {
        panic!("expected Commands::Run for exec alias");
    };
    assert_eq!(run_args.resolve_effective_prompt(None).unwrap(), "fix bug");
    assert_eq!(
        run_args.resolve_effective_prompt(Some("diff payload")).unwrap(),
        "fix bug\n\n<stdin>\ndiff payload\n</stdin>"
    );

    // Claude Code ergonomic CLI flags (-c, -p, --output-format, -n, --effort, -w, --fork-session, --append-system-prompt)
    let claude_flags = Cli::try_parse_from([
        "qioqio-harness",
        "-c",
        "--fork-session",
        "-p",
        "--output-format",
        "json",
        "-n",
        "auth-audit",
        "--effort",
        "high",
        "-w",
        "--append-system-prompt",
        "Be concise",
        "summarize auth",
    ])
    .expect("parse claude-style CLI flags");
    assert!(claude_flags.command.is_none());
    assert!(claude_flags.chat.continue_last);
    assert!(claude_flags.chat.fork_session);
    assert!(claude_flags.chat.print);
    assert_eq!(
        claude_flags.chat.output_format,
        crate::commands::PrintOutputFormat::Json
    );
    assert_eq!(claude_flags.chat.name.as_deref(), Some("auth-audit"));
    assert_eq!(claude_flags.chat.effort.as_deref(), Some("high"));
    assert!(claude_flags.chat.worktree);
    assert_eq!(
        claude_flags.chat.append_system_prompt.as_deref(),
        Some("Be concise")
    );
    assert_eq!(
        claude_flags.chat.positional_prompt.as_deref(),
        Some("summarize auth")
    );
}

#[test]
fn chat_args_defaults_and_flags_parse_correctly() {
    Cli::command().debug_assert();

    let bare_cli = Cli::try_parse_from(["qioqio-harness"])
        .expect("parse bare binary with zero args");
    assert!(bare_cli.command.is_none());
    assert_eq!(bare_cli.chat.profile, "minimal");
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
            assert_eq!(args.profile, "minimal");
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
async fn run_resume_restores_history_and_grants_fresh_step_headroom() {
    let parsed = Cli::try_parse_from([
        "qioqio-harness",
        "run",
        "--profile",
        "minimal",
        "--session-dir",
        "/tmp/sess",
        "--resume",
        "/tmp/sess/events.jsonl",
        "--prompt",
        "continue",
    ])
    .expect("parse run --resume");
    match parsed.command {
        Some(Commands::Run(args)) => {
            assert_eq!(args.resume, Some(PathBuf::from("/tmp/sess/events.jsonl")));
        }
        other => panic!("expected Some(Commands::Run), got {other:?}"),
    }

    let tmp = UnitTempDir::new("run-resume-headroom");
    let ws = tmp.path().join("ws");
    let sess = tmp.path().join("sess");
    std::fs::create_dir_all(&ws).expect("create ws");
    std::fs::create_dir_all(&sess).expect("create sess");

    let mock1 = tmp.path().join("mock1.json");
    std::fs::write(
        &mock1,
        r#"{
            "schema_version": 1,
            "turns": [
                {
                    "role": "planner",
                    "action": "response",
                    "response": { "content": "round-1-verified-marker" }
                }
            ]
        }"#,
    )
    .expect("write mock1");
    let mut r1 = base_run_args(&ws, &sess, &mock1);
    r1.profile = "minimal".to_owned();
    r1.prompt = "Round 1 initial prompt".to_owned();
    r1.max_steps = Some(1);
    let out1 = crate::wiring::exec_run(r1).await.expect("round 1 succeeds");
    assert_eq!(out1.final_output, "round-1-verified-marker");
    assert!(matches!(
        out1.termination,
        qioqio_core::RunTermination::Completed
    ));
    let events_log = sess.join("events.jsonl");
    assert!(events_log.is_file());

    let mock2 = tmp.path().join("mock2.json");
    std::fs::write(
        &mock2,
        r#"{
            "schema_version": 1,
            "turns": [
                {
                    "role": "planner",
                    "action": "response",
                    "response": { "content": "round-2-resumed-ok" }
                }
            ]
        }"#,
    )
    .expect("write mock2");
    let mut r2 = base_run_args(&ws, &sess, &mock2);
    r2.profile = "minimal".to_owned();
    r2.prompt = "Round 2 continuation prompt".to_owned();
    r2.resume = Some(events_log.clone());
    // Round 1 already consumed 1 step; passing max_steps=1 again must still grant 1 fresh step.
    r2.max_steps = Some(1);
    let out2 = crate::wiring::exec_run(r2).await.expect("round 2 resume succeeds");
    assert_eq!(out2.final_output, "round-2-resumed-ok");
    assert!(matches!(
        out2.termination,
        qioqio_core::RunTermination::Completed
    ));

    // Verify llm_trace captured Round 1's assistant response inside Round 2's request history.
    let trace_raw = std::fs::read_to_string(sess.join("llm_trace.jsonl")).expect("read llm_trace");
    assert!(
        trace_raw.contains("round-1-verified-marker"),
        "expected Round 2 resumed LLM trace to carry Round 1 history"
    );
}
