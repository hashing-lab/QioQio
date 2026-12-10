use std::fs;


use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::is_untrusted_env_value;
use qioqio_cli::interactive::memory_history::{
    MEMORY_MAX_CHARS, MemoryAppendResult, MemoryCommand, append_project_memory,
    load_project_memory_for_prompt, parse_memory_command,
};

use crate::common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_prefix_hash_stable, read_events_jsonl,
};
use crate::helpers::{
    assert_zero_model_requests, chat_plain_cmd,
    first_model_request_message_count, };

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
    for scenario in ["code-audit", "pentest-ctf"] {
        let base_dir = TestDir::new(&format!("e1_base_{scenario}"));
        let base_sess = base_dir.child("sess_base");
        let base_mock = MockScriptBuilder::new()
            .push_text("worker", "ok")
            .write_to(&base_dir, "mock.json");
        let base_out = chat_plain_cmd(&base_dir, &base_sess, scenario, &base_mock)
            .run_with_stdin(b"hello\n/quit\n");
        assert!(base_out.success, "base {scenario} failed: {}", base_out.stderr);
        let base_events = read_events_jsonl(&base_sess.join("events.jsonl"));
        let base_count = first_model_request_message_count(&base_events);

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

