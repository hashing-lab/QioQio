use super::*;


// ============================================================================
// F7 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f07_01_plain_very_long_input_line_8kb_handled() {
    let dir = TestDir::new("chat_t2_f07_01");
    let sess = dir.child("sess");
    let long_prompt = "x".repeat(8192);
    let stdin_payload = format!("{long_prompt}\n/quit\n");

    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(stdin_payload.as_bytes());

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let user_inputs = find_payloads(&events, "user_input");
    assert_eq!(user_inputs.len(), 1);
    assert_eq!(
        user_inputs[0]
            .pointer("/payload/content")
            .and_then(Value::as_str)
            .map(str::len),
        Some(8192)
    );
}

#[test]
fn t2_f07_02_plain_l1_tool_output_spill_keeps_stdout_concise() {
    let dir = TestDir::new("chat_t2_f07_02");
    let mut big = String::new();
    for i in 0..400 {
        big.push_str(&format!(
            "SPILL_PAYLOAD_LINE_{i:04}_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\n"
        ));
    }
    assert!(big.len() > 24_000);
    dir.write_file("large_input.txt", &big);

    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_compact_spill.json"),
    )
    .run_with_stdin(b"read large\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains("SPILL_PAYLOAD_LINE_0399"),
        "stdout should not dump raw 24KB payload"
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let reads = tool_results_for(&events, "read");
    assert!(!reads.is_empty());
    let offloaded = reads[0]
        .pointer("/payload/output/offloaded_path")
        .and_then(Value::as_str)
        .expect("expected offloaded_path for L1 spill");
    assert!(
        offloaded.contains(".qioqio/spills/") || offloaded.contains(".qioqio/spill/"),
        "expected .qioqio/spills/ (or .qioqio/spill/) in offloaded_path '{offloaded}'"
    );
    assert!(
        reads[0]
            .pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("[L1 offloaded"))
    );
}

#[test]
fn t2_f07_03_plain_short_env_value_under_8_chars_not_over_redacted() {
    let dir = TestDir::new("chat_t2_f07_03");
    dir.write_file(".env", "MODE=enabled\n");
    let mock_path = MockScriptBuilder::new()
        .push_text("worker", "status=enabled")
        .write_to(&dir, "short_env_mock.json");
    let sess = dir.child("sess");

    let out = chat_plain_cmd(&dir, &sess, "overlay_local_dev.toml", &mock_path)
        .run_with_stdin(b"check\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("status=enabled"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(raw_events.contains("status=enabled"));
}

#[test]
fn t2_f07_04_plain_malformed_utf8_stdin_handled_without_panic() {
    let dir = TestDir::new("chat_t2_f07_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"\xff\xfe\xfd\nhello\n/quit\n");

    assert!(!out.stderr.contains("panicked"), "panic:\n{}", out.stderr);
    assert!(out.success, "expected graceful recovery exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply"));
}

#[test]
fn t2_f07_05_plain_slash_command_with_extra_whitespace() {
    let dir = TestDir::new("chat_t2_f07_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"   /help   \n  /stats  \n/quit   \n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Available slash commands"));
    assert!(out.stdout.contains("Replay stats"));
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

// ============================================================================
// F8 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f08_01_tui_non_tty_piped_stdio_fails_closed_cleanly() {
    let dir = TestDir::new("chat_t2_f08_01");
    let sess = dir.child("sess");
    let out = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"/quit\n");

    assert_failure_diagnostic(&out, "non-TTY --ui tui must fail closed");
    assert!(
        out.stderr.contains("TTY") || out.stderr.contains("--ui plain"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(!out.stdout.contains("\x1b[?1049h"));
}

#[test]
fn t2_f08_02_tui_pty_tiny_terminal_size_20x8_no_panic() {
    let dir = TestDir::new("chat_t2_f08_02");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_in_pty(
        20,
        8,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("hi".to_owned()),
            PtyStep::WaitForFileContains {
                path: events_path,
                substr: "Turn 1 reply".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert!(!outcome.text_lossy().contains("panicked"));
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t2_f08_03_tui_pty_resize_sigwinch_while_running_no_panic() {
    let dir = TestDir::new("chat_t2_f08_03");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_cjk_unicode.json"),
    )
    .run_in_pty(
        80,
        24,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("中文".to_owned()),
            PtyStep::WaitForFileContains {
                path: events_path,
                substr: "中文测试".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::Resize {
                cols: 120,
                rows: 40,
            },
            PtyStep::SleepMs(100),
            PtyStep::Resize { cols: 50, rows: 15 },
            PtyStep::SleepMs(100),
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert!(!outcome.text_lossy().contains("panicked"));
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t2_f08_04_tui_session_log_redacts_secrets_and_isolates_stderr() {
    let dir = TestDir::new("chat_t2_f08_04");
    dir.write_file(".env", "TUI_SECRET=SUPER_SECRET_TUI_1234\n");
    let mock_path = MockScriptBuilder::new()
        .push_text("worker", "key=SUPER_SECRET_TUI_1234")
        .write_to(&dir, "tui_secret_mock.json");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(&dir, &sess, "overlay_local_dev.toml", &mock_path)
        .env("QIOQIO_LOG", "debug")
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("echo".to_owned()),
                PtyStep::WaitForFileContains {
                    path: events_path,
                    substr: "[REDACTED]".to_owned(),
                    min_count: 1,
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(
        !outcome.text_lossy().contains("SUPER_SECRET_TUI_1234"),
        "PTY output leaked secret"
    );
    assert_session_log_clean(&sess, true, &["SUPER_SECRET_TUI_1234"]);
}

#[test]
fn t2_f08_05_tui_pty_nonexistent_workdir_restores_terminal_on_error() {
    let dir = TestDir::new("chat_t2_f08_05");
    let sess = dir.child("sess");
    let missing_dir = dir.child("missing_workdir");

    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(&missing_dir)
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run_in_pty(100, 30, &[], Duration::from_secs(15));

    assert_ne!(outcome.status_code, 0, "expected non-zero exit");
    let stripped = outcome.stripped_text();
    assert!(
        !stripped.trim().is_empty(),
        "expected error diagnostic in PTY output"
    );
    assert!(
        outcome.cooked_restored,
        "expected PTY cooked/echo mode preserved"
    );
    assert!(
        !outcome.text_lossy().contains("\x1b[?1049h"),
        "TUI alternate screen should never be entered when workdir is missing"
    );
}
