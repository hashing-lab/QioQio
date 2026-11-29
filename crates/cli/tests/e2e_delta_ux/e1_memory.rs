use std::fs;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::{
    InteractiveSessionController, RunUiState, is_untrusted_env_value,
};
use qioqio_cli::interactive::memory_history::{
    MEMORY_MAX_CHARS, MemoryAppendResult, MemoryCommand, append_project_memory,
    load_project_memory_for_prompt, parse_memory_command,
};
use qioqio_cli::interactive::mode_switch::InteractionMode;
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_state::ChatAppState;

use crate::common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_prefix_hash_stable, read_events_jsonl,
    tool_call,
};
use crate::helpers::{
    assert_zero_model_requests, chat_plain_cmd, collect_until_idle, controller_cfg,
    drain_tui_events, first_model_request_message_count, load_local_dev_profile,
    new_isolated_tui_state, render_tui, run_async, type_str_and_enter,
};

#[test]
fn t1_e1_plain_append_creates_memory_no_llm() {
    let dir = TestDir::new("e1_plain_append");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "SHOULD_NOT_BE_CALLED")
        .write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(b"# Always run cargo check before commit\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("Saved to .qioqio/MEMORY.md"),
        "expected memory saved toast on stdout:\n{}",
        out.stdout
    );
    let mem = dir.read_file(".qioqio/MEMORY.md");
    assert_eq!(mem, "Always run cargo check before commit");

    assert_zero_model_requests(&sess);
}

#[test]
fn t1_e1_tui_append_renders_toast_no_llm() {
    let dir = TestDir::new("e1_tui_append");
    let mut state: ChatAppState = new_isolated_tui_state(&dir, Locale::EnUs);

    let act = type_str_and_enter(&mut state, "# Prefer pure functions");
    assert_eq!(act, TuiAction::Redraw);
    assert_eq!(state.run_state, RunUiState::Idle);
    let toast = state.transient_notice.as_deref().expect("transient toast");
    assert!(
        toast.contains("Saved to .qioqio/MEMORY.md"),
        "unexpected toast: {toast}"
    );
    assert_eq!(dir.read_file(".qioqio/MEMORY.md"), "Prefer pure functions");

    let screen = render_tui(&mut state, 120, 32);
    assert!(
        screen.contains("MEMORY.md") && screen.contains("Saved to .qioqio/MEMORY.md"),
        "expected toast in TUI render:\n{screen}"
    );
}

#[test]
fn t1_e1_cjk_append_utf8_preserved() {
    let dir = TestDir::new("e1_cjk_append");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "UNUSED")
        .write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("zh-CN")
        .run_with_stdin("# 使用中文输出关键结论\n/quit\n".as_bytes());

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("已追加写入 .qioqio/MEMORY.md"),
        "expected Chinese toast on stdout:\n{}",
        out.stdout
    );
    assert_eq!(dir.read_file(".qioqio/MEMORY.md"), "使用中文输出关键结论");

    assert_zero_model_requests(&sess);
}

#[test]
fn t1_e1_trusted_mode_injects_dynamic_context() {
    let base_dir = TestDir::new("e1_trusted_base");
    let base_sess = base_dir.child("sess_base");
    let base_mock = MockScriptBuilder::new()
        .push_text("worker", "base ok")
        .write_to(&base_dir, "mock.json");
    let base_out = chat_plain_cmd(&base_dir, &base_sess, "software-dev", &base_mock)
        .run_with_stdin(b"hello\n/quit\n");
    assert!(base_out.success, "base failed: {}", base_out.stderr);
    let base_events = read_events_jsonl(&base_sess.join("events.jsonl"));
    let base_msg_count = first_model_request_message_count(&base_events);

    let dir = TestDir::new("e1_trusted_inject");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "turn 1 ok")
        .push_text("worker", "turn 2 ok")
        .write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .run_with_stdin(b"# PROJECT_MEM_TOKEN_OK\nfirst prompt\n# TURN2_MEM_TOKEN\nsecond prompt\n/quit\n");
    assert!(out.success, "trusted chat failed: {}", out.stderr);
    assert_eq!(
        load_project_memory_for_prompt(dir.path(), false).as_deref(),
        Some("PROJECT_MEM_TOKEN_OK\nTURN2_MEM_TOKEN")
    );

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let msg_counts: Vec<usize> = events
        .iter()
        .filter_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("message_count")?.as_u64().map(|n| n as usize)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(msg_counts.len(), 2);
    assert!(
        msg_counts[0] >= base_msg_count,
        "trusted MEMORY.md must preserve or add system context message: trusted={} base={}",
        msg_counts[0],
        base_msg_count
    );
    assert!(msg_counts[1] > msg_counts[0]);
    assert_prefix_hash_stable(&events);
}

#[test]
fn t1_e1_sequential_appends_accumulate() {
    let dir = TestDir::new("e1_seq_append");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .run_with_stdin(b"# first convention\n# second convention\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(
        dir.read_file(".qioqio/MEMORY.md"),
        "first convention\nsecond convention"
    );
    assert_zero_model_requests(&sess);
}

#[test]
fn t2_e1_exact_1500_char_limit_accepted() {
    let dir = TestDir::new("e1_exact_1500");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let prefill = "a".repeat(1480);
    dir.write_file(".qioqio/MEMORY.md", &prefill);
    let addition = "b".repeat(19); // 1480 + 1 ('\n') + 19 = 1500
    let stdin = format!("# {addition}\n/quit\n");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(stdin.as_bytes());
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("1500/1500"),
        "expected 1500/1500 toast:\n{}",
        out.stdout
    );
    let mem = dir.read_file(".qioqio/MEMORY.md");
    assert_eq!(mem.chars().count(), MEMORY_MAX_CHARS);
    assert!(mem.ends_with(&addition));
}

#[test]
fn t2_e1_1501_char_overflow_rejected_preserves_original() {
    let dir = TestDir::new("e1_overflow_1501");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let prefill = "x".repeat(1490);
    let mem_path = dir.write_file(".qioqio/MEMORY.md", &prefill);
    let orig_bytes = fs::read(&mem_path).expect("read original MEMORY.md");

    // 1490 + 1 ('\n') + 11 = 1502 > 1500 via CLI
    let out_en = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(b"# 12345678901\n/quit\n");
    assert!(out_en.success, "expected exit 0: {}", out_en.stderr);
    assert!(
        out_en.stdout.contains("Compress or clean up"),
        "expected English compression hint:\n{}",
        out_en.stdout
    );
    assert_eq!(fs::read(&mem_path).expect("re-read"), orig_bytes);

    // Exact 1501-char rejection in zh-CN via public API
    let res_zh = append_project_memory(dir.path(), "1234567890", Locale::ZhCn, false)
        .expect("overflow result");
    assert!(
        matches!(
            res_zh,
            MemoryAppendResult::RejectedOverflow {
                current_chars: 1490,
                attempted_chars: 1501,
                ref message
            } if message.contains("压缩或清理") && message.contains("1501/1500")
        ),
        "unexpected overflow result: {res_zh:?}"
    );
    assert_eq!(fs::read(&mem_path).expect("re-read bytes"), orig_bytes);
}

#[test]
fn t2_e1_empty_or_whitespace_hash_rejected_gracefully() {
    assert_eq!(parse_memory_command("#"), Some(MemoryCommand::Empty));
    assert_eq!(parse_memory_command("  #   "), Some(MemoryCommand::Empty));
    assert_eq!(parse_memory_command("#123"), None);
    assert_eq!(parse_memory_command("#Heading"), None);

    let dir = TestDir::new("e1_empty_hash");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(b"#\n#    \n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains(tr(Locale::EnUs, TextKey::MemoryEmptyUsage)),
        "expected empty usage hint:\n{}",
        out.stdout
    );
    assert!(!dir.exists(".qioqio/MEMORY.md"));
    assert_zero_model_requests(&sess);
}

#[test]
fn t2_e1_untrusted_code_audit_writes_but_no_context_injection() {
    let base_dir = TestDir::new("e1_audit_base");
    let base_sess = base_dir.child("sess_base");
    let base_mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&base_dir, "mock.json");
    let base_out = chat_plain_cmd(&base_dir, &base_sess, "code-audit", &base_mock)
        .run_with_stdin(b"audit src\n/quit\n");
    assert!(base_out.success, "base audit failed: {}", base_out.stderr);
    let base_events = read_events_jsonl(&base_sess.join("events.jsonl"));
    let base_count = first_model_request_message_count(&base_events);

    for scenario in ["code-audit", "pentest-ctf"] {
        let dir = TestDir::new(&format!("e1_untrusted_{scenario}"));
        let sess = dir.child("sess");
        let mock = MockScriptBuilder::new()
            .push_text("worker", "done")
            .write_to(&dir, "mock.json");
        let out = chat_plain_cmd(&dir, &sess, scenario, &mock)
            .with_lang("en-US")
            .run_with_stdin(b"# UNTRUSTED_SECRET_NOTE\nhello\n/quit\n");
        assert!(out.success, "{scenario} failed: {}", out.stderr);
        assert!(
            out.stdout.contains("untrusted mode: excluded from prompt"),
            "expected untrusted toast for {scenario}:\n{}",
            out.stdout
        );
        assert_eq!(dir.read_file(".qioqio/MEMORY.md"), "UNTRUSTED_SECRET_NOTE");
        let events = read_events_jsonl(&sess.join("events.jsonl"));
        assert_eq!(
            first_model_request_message_count(&events),
            base_count,
            "{scenario} must NOT inject MEMORY.md into LLM prompt"
        );
    }
}

#[test]
fn t2_e1_untrusted_env_and_profile_toml_isolation() {
    // Confirm --untrusted-repo CLI flag is wired into `chat --help`
    let dir_help = TestDir::new("e1_help_check");
    let help = HarnessCmd::new(&dir_help).args(["chat", "--help"]).run();
    assert!(help.success);
    assert!(help.stdout.contains("--untrusted-repo"));
    assert!(is_untrusted_env_value(Some("1")));

    // Baseline software-dev message count without MEMORY.md
    let base_dir = TestDir::new("e1_env_base");
    let base_sess = base_dir.child("sess_base");
    let base_mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&base_dir, "mock.json");
    let base_out = chat_plain_cmd(&base_dir, &base_sess, "software-dev", &base_mock)
        .run_with_stdin(b"hello\n/quit\n");
    assert!(base_out.success);
    let base_count = first_model_request_message_count(&read_events_jsonl(&base_sess.join("events.jsonl")));

    // 1) QIOQIO_UNTRUSTED_REPO=1
    let env_dir = TestDir::new("e1_untrusted_env");
    let env_sess = env_dir.child("sess");
    let env_mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&env_dir, "mock.json");
    let env_out = chat_plain_cmd(&env_dir, &env_sess, "software-dev", &env_mock)
        .with_lang("en-US")
        .env("QIOQIO_UNTRUSTED_REPO", "1")
        .run_with_stdin(b"# ENV_UNTRUSTED_NOTE\nhello\n/quit\n");
    assert!(env_out.success, "env untrusted failed: {}", env_out.stderr);
    assert!(env_out.stdout.contains("untrusted mode: excluded from prompt"));
    assert_eq!(env_dir.read_file(".qioqio/MEMORY.md"), "ENV_UNTRUSTED_NOTE");
    assert_eq!(
        first_model_request_message_count(&read_events_jsonl(&env_sess.join("events.jsonl"))),
        base_count
    );

    // 2) .qioqio/profile.toml with [ux] untrusted_repo = true
    let toml_dir = TestDir::new("e1_untrusted_toml");
    toml_dir.write_file(".qioqio/profile.toml", "[ux]\nuntrusted_repo = true\n");
    let toml_sess = toml_dir.child("sess");
    let toml_mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&toml_dir, "mock.json");
    let toml_out = chat_plain_cmd(&toml_dir, &toml_sess, "software-dev", &toml_mock)
        .with_lang("en-US")
        .run_with_stdin(b"# TOML_UNTRUSTED_NOTE\nhello\n/quit\n");
    assert!(toml_out.success, "toml untrusted failed: {}", toml_out.stderr);
    assert!(toml_out.stdout.contains("untrusted mode: excluded from prompt"));
    assert_eq!(toml_dir.read_file(".qioqio/MEMORY.md"), "TOML_UNTRUSTED_NOTE");
    assert_eq!(
        first_model_request_message_count(&read_events_jsonl(&toml_sess.join("events.jsonl"))),
        base_count
    );
}

#[test]
fn t3_p1_memory_hash_in_plan_mode() {
    run_async(async {
        let dir = TestDir::new("p1_mem_plan");
        let sess = dir.child("sess");
        let mock = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "",
                vec![tool_call(
                    "plan_blk_1",
                    "write",
                    serde_json::json!({ "path": "forbidden_in_plan.txt", "content": "nope" }),
                )],
            )
            .push_text("worker", "Plan:\n1. Inspect code only")
            .write_to(&dir, "mock.json");

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, mut rx, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            sess.clone(),
            profile,
            Some(mock),
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let mut state = new_isolated_tui_state(&dir, Locale::EnUs);
        drain_tui_events(&mut state, &mut rx);

        // Shift+Tab cycles Normal -> PlanMode
        let switch_act = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert_eq!(switch_act, TuiAction::SwitchMode(InteractionMode::PlanMode));
        assert!(state.plan_mode_active);

        let SlashOutcome::Output(_) =
            execute_slash_command(SlashCommand::Mode(Some("plan".to_owned())), &ctrl)
                .await
                .expect("switch controller to plan")
        else {
            panic!("expected Output");
        };
        drain_tui_events(&mut state, &mut rx);
        assert!(ctrl.is_plan_mode());

        // Submit `# plan-time memory` while in Plan Mode
        let mem_act = type_str_and_enter(&mut state, "# plan-time memory");
        assert_eq!(mem_act, TuiAction::Redraw);
        assert_eq!(dir.read_file(".qioqio/MEMORY.md"), "plan-time memory");
        assert!(state.plan_mode_active);
        assert!(ctrl.is_plan_mode());

        // Verify zero LLM calls from `#` before submitting real prompt
        assert_zero_model_requests(&sess);

        // Now run a turn in Plan Mode: write tool must stay blocked!
        ctrl.submit_input("propose plan").await.expect("submit");
        let _ = collect_until_idle(&mut rx, 10).await;
        drain_tui_events(&mut state, &mut rx);
        assert!(!dir.exists("forbidden_in_plan.txt"));
        assert!(ctrl.is_plan_mode());

        let post_events = read_events_jsonl(&sess.join("events.jsonl"));
        assert!(post_events.iter().any(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && ev.pointer("/payload/plugin_id").and_then(Value::as_str) == Some("cli_plan_mode")
                && ev.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }));

        ctrl.shutdown().await.expect("shutdown");
    });
}
