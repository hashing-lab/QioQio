use super::*;


// ============================================================================
// F1 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f01_01_invalid_ui_mode_rejected_nonzero() {
    let dir = TestDir::new("chat_t2_f01_01");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "invalid_mode", "--mock-script"])
        .arg(cli_fixture_path("chat_empty.json"))
        .run();

    assert_failure_diagnostic(&out, "invalid --ui mode should fail");
    assert!(
        out.stderr.contains("auto") && out.stderr.contains("tui") && out.stderr.contains("plain"),
        "expected stderr to list valid --ui values:\n{}",
        out.stderr
    );
}

#[test]
fn t2_f01_02_nonexistent_workdir_fails_closed() {
    let dir = TestDir::new("chat_t2_f01_02");
    let missing_dir = dir.child("missing_dir");
    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(&missing_dir)
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run();

    assert_failure_diagnostic(&out, "missing --workdir should fail closed");
    assert!(!sess.join("events.jsonl").exists());
}

#[test]
fn t2_f01_03_unknown_profile_and_malformed_overlay_fail_closed() {
    let dir = TestDir::new("chat_t2_f01_03");
    let bad_overlay = dir.write_file("bad_overlay.toml", "[sandbox\nkind = ");

    let out_a = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "no-such-profile", "--mock-script"])
        .arg(cli_fixture_path("chat_empty.json"))
        .run();
    assert_failure_diagnostic(&out_a, "unknown --profile should fail closed");

    let out_b = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(&bad_overlay)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run();
    assert_failure_diagnostic(&out_b, "malformed --profile-overlay should fail closed");
}

#[test]
fn t2_f01_04_offline_without_mock_script_fails_closed() {
    let dir = TestDir::new("chat_t2_f01_04");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .args(["--prompt", "hello"])
        .run();

    assert_failure_diagnostic(&out, "offline without --mock-script should fail closed");
    assert!(
        out.stderr.contains("QIOQIO_OFFLINE=1") || out.stderr.contains("--mock-script"),
        "expected offline diagnostic on stderr:\n{}",
        out.stderr
    );
}

#[test]
fn t2_f01_05_empty_whitespace_prompt_flag_handled_cleanly() {
    let dir = TestDir::new("chat_t2_f01_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .args(["--prompt", "   "])
    .run_with_stdin(b"/quit\n");

    assert!(
        !out.stderr.contains("panicked"),
        "unexpected panic:\n{}",
        out.stderr
    );
    assert!(out.success, "expected clean skip exit 0: {}", out.stderr);
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

// ============================================================================
// F2 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f02_01_mock_script_exhaustion_preserves_prior_turn() {
    let dir = TestDir::new("chat_t2_f02_01");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"p1\np2\np3\np4\np5\np6\n/quit\n");

    assert!(out.success, "expected clean exit 0 after exhaustion: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"));
    assert!(
        out.stdout.contains("exhausted") || out.stdout.contains("[error]"),
        "expected exhaustion error notice on stdout:\n{}",
        out.stdout
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "model_response"), 5);
}

#[test]
fn t2_f02_02_transient_429_error_recovered_across_turns() {
    let dir = TestDir::new("chat_t2_f02_02");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_error_recovery.json"),
    )
    .args(["--model-profile", "claude"])
    .run_with_stdin(b"trigger 429\nnext turn\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("Recovered from transient 429 error."),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Turn 2 continued cleanly after recovery."),
        "stdout:\n{}",
        out.stdout
    );
}

#[test]
fn t2_f02_03_permanent_llm_error_surfaces_diagnostic_without_corrupting_log() {
    let dir = TestDir::new("chat_t2_f02_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_error_permanent.json"),
    )
    .run_with_stdin(b"trigger fail\n/quit\n");

    assert!(out.success, "expected session to exit cleanly on /quit: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"));
    assert!(
        out.stdout.contains("[error]") || out.stdout.contains("permanent"),
        "expected permanent error diagnostic on stdout:\n{}",
        out.stdout
    );
    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    assert!(!events.is_empty());
    let head = read_head_file(&log_path).expect("head");
    let _ = walk_lineage(&events, &head);
}

#[test]
fn t2_f02_04_budget_max_steps_1_halts_turn_cleanly() {
    let dir = TestDir::new("chat_t2_f02_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_max_steps_1.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"multi-step task\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let hooks = find_payloads(&events, "hook_decision");
    assert!(
        hooks.iter().any(|h| {
            h.pointer("/payload/decision").and_then(Value::as_str) == Some("budget_exceeded")
        }),
        "expected budget_exceeded hook_decision: {hooks:?}"
    );
}

#[test]
fn t2_f02_05_m10_denied_command_blocked_without_crashing_session() {
    let dir = TestDir::new("chat_t2_f02_05");
    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "deny_1",
                "bash_pty",
                json!({ "command": "forbidden_cmd --flag" }),
            )],
        )
        .push_text("worker", "safe")
        .write_to(&dir, "denied_cmd_mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_cmd(&dir, &sess, "overlay_denied_cmd.toml", &mock_path)
        .run_with_stdin(b"run denied\nsafe follow up\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("safe"), "expected Turn 2 reply 'safe':\n{}", out.stdout);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let hooks = find_payloads(&events, "hook_decision");
    assert!(
        hooks.iter().any(|h| {
            let dec = h.pointer("/payload/decision").and_then(Value::as_str).unwrap_or("");
            let reason = h.pointer("/payload/reason").and_then(Value::as_str).unwrap_or("");
            (dec == "block" || dec == "safety_violation")
                && (reason.contains("denied_commands") || reason.contains("forbidden_cmd"))
        }),
        "expected denied_commands hook_decision block/safety_violation: {hooks:?}"
    );
}

// ============================================================================
// F3 Boundaries (5 tests)
// ============================================================================

#[test]
fn t2_f03_01_resume_nonexistent_path_fails_closed() {
    let dir = TestDir::new("chat_t2_f03_01");
    let missing = dir.child("no_such_session");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--resume")
        .arg(&missing)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run();

    assert_failure_diagnostic(&out, "missing --resume path should fail closed");
    assert!(!missing.exists());
}

#[test]
fn t2_f03_02_resume_corrupt_middle_event_line_fails_closed() {
    let dir = TestDir::new("chat_t2_f03_02");
    let sess = dir.child("sess");
    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"turn1\n/quit\n");
    assert!(out1.success);

    let log_path = sess.join("events.jsonl");
    let orig = fs::read_to_string(&log_path).expect("read events.jsonl");
    let lines: Vec<&str> = orig.lines().collect();
    assert!(lines.len() >= 2);
    let mut corrupted = String::new();
    corrupted.push_str(lines[0]);
    corrupted.push_str("\n{bad json\n");
    for line in &lines[1..] {
        corrupted.push_str(line);
        corrupted.push('\n');
    }
    fs::write(&log_path, &corrupted).expect("write corrupted middle line");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run();

    assert_failure_diagnostic(&out2, "corrupt middle JSONL line should fail closed");
    assert_eq!(
        fs::read_to_string(&log_path).expect("re-read"),
        corrupted,
        "corrupt events.jsonl should not be overwritten"
    );
}

#[test]
fn t2_f03_03_resume_dangling_parent_id_fails_closed() {
    let dir = TestDir::new("chat_t2_f03_03");
    let sess = dir.child("sess");
    fs::create_dir_all(&sess).expect("mkdir sess");
    let dangling = json!({
        "id": "evt-dangling-1",
        "parent_id": "missing-event-999",
        "timestamp": "2026-11-28T00:00:00Z",
        "session_id": "s1",
        "agent_id": "worker",
        "payload": {
            "type": "user_input",
            "content": "hello",
            "metadata": {}
        }
    });
    fs::write(
        sess.join("events.jsonl"),
        format!("{}\n", serde_json::to_string(&dangling).unwrap()),
    )
    .expect("write dangling event");
    fs::write(sess.join("events.jsonl.head"), r#"{"head":"evt-dangling-1"}"#)
        .expect("write head");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_empty.json"))
        .run();

    assert_failure_diagnostic(&out, "dangling parent_id should fail closed");
}

#[test]
fn t2_f03_04_resume_recovers_truncated_trailing_partial_line() {
    let dir = TestDir::new("chat_t2_f03_04");
    let sess = dir.child("sess");
    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"turn1\n/quit\n");
    assert!(out1.success);

    let log_path = sess.join("events.jsonl");
    let mut f = OpenOptions::new()
        .append(true)
        .open(&log_path)
        .expect("open events.jsonl");
    f.write_all(br#"{"id":"broken_tail"#).expect("append partial line");
    drop(f);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"turn2\n/quit\n");

    assert!(out2.success, "expected recovery exit 0: {}", out2.stderr);
    let events = read_events_jsonl(&log_path);
    assert_eq!(count_payload_type(&events, "user_input"), 2);
}

#[test]
fn t2_f03_05_resume_missing_head_sidecar_recovers_last_event() {
    let dir = TestDir::new("chat_t2_f03_05");
    let sess = dir.child("sess");
    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"turn1\n/quit\n");
    assert!(out1.success);

    let log_path = sess.join("events.jsonl");
    fs::remove_file(sess.join("events.jsonl.head")).expect("remove .head sidecar");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"turn2\n/quit\n");

    assert!(out2.success, "expected recovery exit 0: {}", out2.stderr);
    let head = read_head_file(&log_path).expect("recreated .head");
    let events = read_events_jsonl(&log_path);
    let lineage = walk_lineage(&events, &head);
    assert_eq!(
        lineage
            .iter()
            .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("user_input"))
            .count(),
        2
    );
}
