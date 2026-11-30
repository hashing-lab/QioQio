use super::*;


// ============================================================================
// F7: Plain REPL (`--ui plain`) & Log/Secret Isolation (5 tests)
// ============================================================================

#[test]
fn t1_f07_01_plain_repl_streams_replies_to_stdout() {
    let dir = TestDir::new("chat_t1_f07_01");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"first\nsecond\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply: session initialized."));
    assert!(
        out.stdout
            .contains("Turn 2 reply: context reused across FollowUpTask.")
    );
}

#[test]
fn t1_f07_02_plain_repl_isolates_tracing_to_stderr() {
    let dir = TestDir::new("chat_t1_f07_02");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .env("QIOQIO_LOG", "info")
    .run_with_stdin(b"hello\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_stdout_free_of_tracing(&out.stdout);
    assert!(
        !out.stderr.trim().is_empty(),
        "expected tracing output on stderr when QIOQIO_LOG=info"
    );
}

#[test]
fn t1_f07_03_plain_repl_ignores_empty_and_whitespace_lines() {
    let dir = TestDir::new("chat_t1_f07_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"\n   \n\t\nhello\n   \n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "user_input"), 1);
    assert_eq!(count_payload_type(&events, "model_request"), 1);
}

#[test]
fn t1_f07_04_plain_repl_redacts_env_secrets_in_stdout_and_events() {
    let dir = TestDir::new("chat_t1_f07_04");
    dir.write_file(".env", "API_SECRET=TOP_SECRET_KEY_98765\n");
    let mock_path = MockScriptBuilder::new()
        .push_text("worker", "Token is TOP_SECRET_KEY_98765")
        .write_to(&dir, "secret_echo.json");
    let sess = dir.child("sess");

    let out = chat_plain_cmd(&dir, &sess, "overlay_local_dev.toml", &mock_path)
        .run_with_stdin(b"show token\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains("TOP_SECRET_KEY_98765"),
        "stdout leaked secret:\n{}",
        out.stdout
    );
    assert!(out.stdout.contains("[REDACTED]"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(
        !raw_events.contains("TOP_SECRET_KEY_98765"),
        "events.jsonl leaked secret"
    );
    assert!(raw_events.contains("[REDACTED]"));
}

#[test]
fn t1_f07_05_plain_repl_handles_cjk_and_multiline_code_blocks() {
    let dir = TestDir::new("chat_t1_f07_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_cjk_unicode.json"),
    )
    .run_with_stdin("第一问\n第二问\n/quit\n".as_bytes());

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("中文测试：第一轮回复"));
    assert!(out.stdout.contains("你好世界 🚀"));
    assert!(out.stdout.contains("第二轮回复"));
}

// ============================================================================
// F8: TUI Mode (`--ui tui`) & Session Log Redirect (5 tests)
// ============================================================================

#[test]
fn t1_f08_01_tui_pty_starts_and_exits_cleanly_on_quit() {
    let dir = TestDir::new("chat_t1_f08_01");
    let sess = dir.child("sess");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert!(outcome.text_lossy().contains("\x1b[?1049l"));
}

#[test]
fn t1_f08_02_tui_auto_selects_tui_in_pty_and_writes_session_log() {
    let dir = TestDir::new("chat_t1_f08_02");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "auto", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .env("QIOQIO_LOG", "info")
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("hello".to_owned()),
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
    let raw = outcome.text_lossy();
    assert!(raw.contains("\x1b[?1049h"));
    assert!(raw.contains("\x1b[?1049l"));
    assert_session_log_clean(&sess, true, &[]);
    assert_stdout_free_of_tracing(&outcome.stripped_text());
}

#[test]
fn t1_f08_03_tui_pty_restores_terminal_termios_on_exit() {
    let dir = TestDir::new("chat_t1_f08_03");
    let sess = dir.child("sess");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t1_f08_04_tui_pty_multi_turn_and_slash_stats_smoke() {
    let dir = TestDir::new("chat_t1_f08_04");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("turn1".to_owned()),
            PtyStep::WaitForFileContains {
                path: events_path.clone(),
                substr: "Turn 1 reply".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/stats".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "Replay stats".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    let events = read_events_jsonl(&events_path);
    assert!(count_payload_type(&events, "user_input") >= 1);
    assert!(count_payload_type(&events, "model_response") >= 1);
}

#[test]
fn t1_f08_05_tui_pty_f2_mouse_toggle_and_ctrl_d_exit() {
    let dir = TestDir::new("chat_t1_f08_05");
    let sess = dir.child("sess");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendBytes(b"\x1bOQ".to_vec()),
            PtyStep::WaitForPtyContains {
                substr: "Mouse capture disabled".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::SendBytes(vec![0x04]),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert!(outcome.text_lossy().contains("\x1b[?1000l"));
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t1_f01_06_bare_binary_defaults_to_chat_in_non_git_non_rust_dir() {
    let dir = TestDir::new("chat_t1_f01_06");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["--ui", "plain", "--session-dir"])
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"hello bare\n/quit\n");

    assert!(
        out.success,
        "bare binary should default to chat cleanly in non-git/non-rust dir: {}",
        out.stderr
    );
    assert!(
        out.stdout.contains("Turn 1 reply"),
        "expected model reply on stdout:\n{}",
        out.stdout
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(count_payload_type(&events, "model_response") >= 1);
}

#[test]
fn t1_f01_07_auto_loads_home_and_workspace_qioqio_config_without_overlay_flag() {
    let dir = TestDir::new("chat_t1_f01_07");
    dir.init_git_repo();
    let sess = dir.child(".qioqio/sess");

    let home_cfg_dir = dir.home_dir().join(".qioqio");
    fs::create_dir_all(&home_cfg_dir).expect("create home .qioqio");
    fs::write(
        home_cfg_dir.join("config.toml"),
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[roles.worker]\nmodel = \"home-default-model\"\n",
    )
    .expect("write home config");

    write_overlay_toml(
        &dir,
        ".qioqio/config.toml",
        "[roles.worker]\nmodel = \"workspace-override-model\"\n",
    );

    let out = HarnessCmd::new(&dir)
        .args(["--ui", "plain", "--session-dir"])
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"hello auto config\n/quit\n");

    assert!(
        out.success,
        "bare binary with auto-loaded home & workspace config should succeed: {}",
        out.stderr
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let reqs = find_payloads(&events, "model_request");
    assert!(!reqs.is_empty(), "expected at least one model_request");
    assert_eq!(
        reqs[0].pointer("/payload/model").and_then(Value::as_str),
        Some("workspace-override-model"),
        "workspace .qioqio/config.toml must override ~/.qioqio/config.toml: {reqs:?}"
    );
}
