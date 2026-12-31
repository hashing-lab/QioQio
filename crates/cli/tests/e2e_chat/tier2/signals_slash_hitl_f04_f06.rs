use super::*;


// ============================================================================
// F4 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f04_01_single_sigint_while_running_cancels_turn_without_exit() {
    let dir = TestDir::new("chat_t2_f04_01");
    let sess = dir.child("sess");
    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_steering_sync.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("start slow tool");
    driver.wait_for_file(".turn_started", Duration::from_secs(10));
    driver.send_sigint();
    driver.wait_for_stdout_contains("Turn cancelled.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0 after cancel + /quit: {}", out.stderr);
    assert!(!dir.exists("after_steer.txt"));
}

#[test]
fn t2_f04_02_double_ctrl_c_when_idle_exits_cleanly() {
    let dir = TestDir::new("chat_t2_f04_02");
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
                substr: "❯".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendBytes(vec![0x03]),
            PtyStep::WaitForPtyContains {
                substr: "Press Ctrl+C again".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::SendBytes(vec![0x03]),
        ],
        Duration::from_secs(15),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t2_f04_03_slash_command_while_running_not_injected_as_steering() {
    let dir = TestDir::new("chat_t2_f04_03");
    let sess = dir.child("sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_steering_sync.json"),
    )
    .run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "❯".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("start".to_owned()),
            PtyStep::WaitForFile {
                path: dir.child(".turn_started"),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/stats".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "Replay stats".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::WriteFile {
                path: dir.child(".steer_sent"),
                content: "1".to_owned(),
            },
            PtyStep::WaitForFileContains {
                path: events_path.clone(),
                substr: "Steered response complete.".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    let events = read_events_jsonl(&events_path);
    assert_eq!(
        count_payload_type(&events, "steering_inject"),
        0,
        "/stats while running must not emit steering_inject"
    );
}

#[test]
fn t2_f04_04_empty_stdin_immediate_eof_exits_zero() {
    let dir = TestDir::new("chat_t2_f04_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"");

    assert!(out.success, "expected exit 0 on empty stdin EOF: {}", out.stderr);
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t2_f04_05_exit_commands_with_surrounding_whitespace() {
    let dir = TestDir::new("chat_t2_f04_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"   /exit   \n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

// ============================================================================
// F5 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f05_01_unknown_slash_command_reports_error_and_stays_alive() {
    let dir = TestDir::new("chat_t2_f05_01");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"/doesnotexist\n/help\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("/doesnotexist"));
    assert!(out.stdout.contains("Available slash commands"));
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t2_f05_02_tree_rollback_unknown_event_id_preserves_head() {
    let dir = TestDir::new("chat_t2_f05_02");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"turn1\n/tree rollback nonexistent-evt-id\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("[error]"));
    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head = read_head_file(&log_path).expect("head");
    assert_eq!(
        events.last().and_then(|e| e.get("id")).and_then(Value::as_str),
        Some(head.as_str())
    );
}

#[test]
fn t2_f05_03_tree_rollback_missing_argument_reports_usage_error() {
    let dir = TestDir::new("chat_t2_f05_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"turn1\n/tree rollback\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("usage:") || out.stdout.contains("[error]"),
        "expected usage error:\n{}",
        out.stdout
    );
    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head = read_head_file(&log_path).expect("head");
    assert_eq!(
        events.last().and_then(|e| e.get("id")).and_then(Value::as_str),
        Some(head.as_str())
    );
}

#[test]
fn t2_f05_04_bb_read_missing_key_and_empty_arg() {
    let dir = TestDir::new("chat_t2_f05_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"/bb read missing/key\n/bb read\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("not found"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("usage:"), "stdout:\n{}", out.stdout);
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t2_f05_05_compact_on_empty_history_preserves_pinned_constraints() {
    let dir = TestDir::new("chat_t2_f05_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_compact_pinned.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"/compact\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"));
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        for cp in find_payloads(&events, "compaction_checkpoint") {
            let hash = cp
                .pointer("/payload/pinned_constraints_hash")
                .and_then(Value::as_str)
                .unwrap_or("");
            assert!(!hash.is_empty());
        }
    }
}

// ============================================================================
// F6 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f06_01_hitl_eof_disconnect_fails_closed() {
    let dir = TestDir::new("chat_t2_f06_01");
    dir.write_file("keep_or_remove/stay.txt", "stay\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_single_rm.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("run rm");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.close_stdin();

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(!out.stderr.contains("panicked"), "panic:\n{}", out.stderr);
    assert!(
        dir.exists("keep_or_remove/stay.txt"),
        "EOF HITL disconnect must fail closed and preserve keep_or_remove/stay.txt"
    );
}

#[test]
fn t2_f06_02_hitl_arbitrary_text_response_denies_approval() {
    let dir = TestDir::new("chat_t2_f06_02");
    dir.write_file("keep_or_remove/stay.txt", "stay\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_single_rm.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("run rm");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("maybe");
    driver.wait_for_stdout_contains("Single rm_rf turn completed.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(dir.exists("keep_or_remove/stay.txt"));
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        find_payloads(&events, "hook_decision")
            .iter()
            .any(|h| h.pointer("/payload/decision").and_then(Value::as_str) == Some("block"))
    );
}

#[test]
fn t2_f06_03_ask_user_eof_without_default_fails_closed() {
    let dir = TestDir::new("chat_t2_f06_03");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_ask_user_no_default.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("ask tag");
    driver.wait_for_stdout_contains("Enter custom deployment tag:", Duration::from_secs(10));
    driver.close_stdin();

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(!out.stderr.contains("panicked"), "panic:\n{}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let blocked = find_payloads(&events, "hook_decision")
        .iter()
        .any(|h| h.pointer("/payload/decision").and_then(Value::as_str) == Some("block"));
    let ask_err = tool_results_for(&events, "ask_user").iter().any(|r| {
        r.pointer("/payload/output/is_error")
            .and_then(Value::as_bool)
            == Some(true)
    });
    assert!(
        blocked || ask_err,
        "expected ask_user EOF without default to fail closed in events"
    );
}

#[test]
fn t2_f06_04_ask_user_empty_line_uses_default_option() {
    let dir = TestDir::new("chat_t2_f06_04");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_ask_user.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("deploy");
    driver.wait_for_stdout_contains("Select target environment?", Duration::from_secs(10));
    driver.send_line("");
    driver.wait_for_stdout_contains("Ask-user answer received", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let ask_res = tool_results_for(&events, "ask_user");
    assert!(!ask_res.is_empty());
    assert_eq!(
        ask_res[0].pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        ask_res[0].pointer("/payload/output/content").and_then(Value::as_str),
        Some("staging")
    );
}

#[test]
fn t2_f06_05_require_hitl_false_skips_prompt_but_keeps_env_fence() {
    let dir = TestDir::new("chat_t2_f06_05");
    dir.write_file("keep_or_remove/scratch.txt", "temp\n");
    dir.write_file(".env", "SECRET_TOKEN=ENV_FENCE_TEST_1234\n");

    let sess_a = dir.child("sess_a");
    let out_a = chat_plain_cmd(
        &dir,
        &sess_a,
        "overlay_no_hitl.toml",
        &cli_fixture_path("chat_hitl_single_rm.json"),
    )
    .run_with_stdin(b"run rm\n/quit\n");
    assert!(out_a.success, "subcase A failed: {}", out_a.stderr);
    assert!(
        !dir.exists("keep_or_remove"),
        "expected keep_or_remove deleted without HITL prompt"
    );

    let env_mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("read_env", "read", json!({ "path": ".env" }))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "env_read_mock.json");
    let sess_b = dir.child("sess_b");
    let out_b = chat_plain_cmd(&dir, &sess_b, "overlay_no_hitl.toml", &env_mock)
        .run_with_stdin(b"read env\n/quit\n");
    assert!(out_b.success, "subcase B failed: {}", out_b.stderr);
    let events_b = read_events_jsonl(&sess_b.join("events.jsonl"));
    assert!(
        find_payloads(&events_b, "hook_decision")
            .iter()
            .any(|h| h.pointer("/payload/decision").and_then(Value::as_str) == Some("block")),
        "expected .env read to stay blocked even when require_hitl_for_high_risk = false"
    );
}
