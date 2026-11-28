use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_failure_diagnostic, assert_pty_restored,
    assert_session_log_clean, cli_fixture_path, count_payload_type, read_events_jsonl,
    read_head_file, tool_call, walk_lineage,
};
use crate::helpers::{chat_plain_cmd, chat_tui_cmd, find_payloads, tool_results_for};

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
                substr: "Transcript".to_owned(),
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
                substr: "Transcript".to_owned(),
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
    driver.wait_for_stdout_contains("[error]", Duration::from_secs(10));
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
