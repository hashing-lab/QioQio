use std::fs;
use std::time::Duration;

use serde_json::Value;

use crate::common::{
    HarnessCmd, PtyStep, TestDir, assert_lineage_excludes, assert_prefix_hash_stable,
    assert_pty_restored, assert_session_log_clean, assert_stdout_free_of_tracing,
    cli_fixture_path, count_payload_type, read_events_jsonl, read_head_file, walk_lineage,
};
use crate::helpers::{
    chat_plain_cmd, chat_tui_cmd, extract_tree_head_id, find_payloads, tool_results_for,
};

#[test]
fn t3_pair_01_f1_f2_profile_overlay_and_persistent_multi_turn() {
    let dir = TestDir::new("chat_t3_pair_01");
    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "plain",
            "--profile",
            "code-audit",
            "--model-profile",
            "deepseek-gemini",
            "--profile-overlay",
        ])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"turn1\nturn2\nturn3\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply"));
    assert!(out.stdout.contains("Turn 2 reply"));
    assert!(out.stdout.contains("Turn 3 reply"));
    assert!(
        sess.join("blackboard.sqlite").exists(),
        "expected sqlite_wal blackboard.sqlite under code-audit"
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t3_pair_02_f2_f3_multi_turn_blackboard_and_resume_sqlite_wal() {
    let dir = TestDir::new("chat_t3_pair_02");
    let sess = dir.child("sess");

    let mut driver = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "code-audit", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part1.json"))
        .spawn_piped(dir.path());

    driver.send_line("write state");
    driver.wait_for_stdout_contains("write", Duration::from_secs(10));
    driver.wait_for_stdout_contains("Approve tool execution?", Duration::from_secs(10));
    driver.send_line("y");
    driver.wait_for_stdout_contains("Session A completed initial setup.", Duration::from_secs(10));
    driver.send_line("/quit");
    let out1 = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out1.success, "session A failed: {}", out1.stderr);
    assert!(dir.exists("session_a.txt"));
    assert!(sess.join("blackboard.sqlite").exists());

    let log_path = sess.join("events.jsonl");
    let head_a = read_head_file(&log_path).expect("head_a");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "code-audit", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"read state\nfollowup\n/quit\n");

    assert!(out2.success, "session B failed: {}", out2.stderr);
    assert!(out2.stdout.contains("Session B follow-up turn complete."));
    let events = read_events_jsonl(&log_path);
    let bb_reads = tool_results_for(&events, "bb_read");
    assert!(bb_reads.iter().any(|r| {
        r.pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("use-jsonl"))
    }));
    let head_b = read_head_file(&log_path).expect("head_b");
    let lineage = walk_lineage(&events, &head_b);
    assert!(
        lineage
            .iter()
            .any(|ev| ev.get("id").and_then(Value::as_str) == Some(head_a.as_str()))
    );
}

#[test]
fn t3_pair_03_f3_f5_tree_rollback_then_resume_forks_clean_lineage() {
    let dir = TestDir::new("chat_t3_pair_03");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("turn 1");
    driver.wait_for_stdout_contains("Session A completed initial setup.", Duration::from_secs(10));
    let off = driver.stdout_len();
    driver.send_line("/tree");
    let after = driver.wait_for_stdout_contains_from(off, "Event tree (", Duration::from_secs(5));
    let _ = driver.wait_for_stdout_contains_from(after, "):", Duration::from_secs(5));
    let t1_tip = extract_tree_head_id(&driver.stdout_snapshot()[off..]);

    driver.send_line("turn 2");
    driver.wait_for_stdout_contains("Session A turn 2 finished.", Duration::from_secs(10));
    driver.send_line(&format!("/tree rollback {t1_tip}"));
    driver.wait_for_stdout_contains("Rolled back .head", Duration::from_secs(5));
    driver.send_line("/quit");
    let out1 = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out1.success, "session A failed: {}", out1.stderr);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"post rollback\n/stats\n/quit\n");
    assert!(out2.success, "session B failed: {}", out2.stderr);

    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head_final = read_head_file(&log_path).expect("head_final");
    assert_lineage_excludes(&events, &head_final, "branch_a");
    let active_len = walk_lineage(&events, &head_final).len();
    assert!(
        out2.stdout.contains(&format!("total_events: {active_len}")),
        "expected /stats total_events={active_len}:\n{}",
        out2.stdout
    );
}

#[test]
fn t3_pair_04_f2_f4_mid_run_steering_and_followup_keeps_prefix_hash() {
    let dir = TestDir::new("chat_t3_pair_04");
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
            PtyStep::SendLineCr("steer work".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "steer work".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SleepMs(150),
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
            PtyStep::WaitForPtyContainsAfter {
                anchor: "Steered response complete.".to_owned(),
                substr: "Ask anything".to_owned(),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("continue followup".to_owned()),
            PtyStep::WaitForFileContains {
                path: events_path.clone(),
                substr: "Follow-up turn after steering complete.".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(dir.exists("steered_followup.txt"));
    assert!(!dir.exists("after_steer.txt"));
    let events = read_events_jsonl(&events_path);
    assert!(count_payload_type(&events, "steering_inject") >= 1);
    assert_prefix_hash_stable(&events);
}

#[test]
fn t3_pair_05_f4_f5_steering_then_stats_and_tree_inspection() {
    let dir = TestDir::new("chat_t3_pair_05");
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
            PtyStep::SendLineCr("mid steer".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "mid steer".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SleepMs(150),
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
            PtyStep::SendLineCr("/stats".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "steering_inject=1".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::SendLineCr("/tree".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "Event tree (".to_owned(),
                timeout_ms: 5000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    let stripped = outcome.stripped_text();
    assert!(stripped.contains("steering_inject=1"));
    assert!(stripped.contains("Event tree ("));
}

#[test]
fn t3_pair_06_f5_f6_hitl_rejection_then_stats_and_rollback() {
    let dir = TestDir::new("chat_t3_pair_06");
    dir.write_file("keep_or_remove/stay.txt", "stay\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_single_rm.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("/stats");
    driver.wait_for_stdout_contains("Replay stats", Duration::from_secs(5));

    driver.send_line("try rm");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("n");
    driver.wait_for_stdout_contains("Single rm_rf turn completed.", Duration::from_secs(10));

    let off = driver.stdout_len();
    driver.send_line("/stats");
    driver.wait_for_stdout_contains_from(off, "Replay stats", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(dir.exists("keep_or_remove/stay.txt"));
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(count_payload_type(&events, "hook_decision") >= 1);
    assert!(out.stdout[off..].contains("hook_decision="));
}

#[test]
fn t3_pair_07_f2_f6_hitl_approve_turn1_persists_to_followup() {
    let dir = TestDir::new("chat_t3_pair_07");
    dir.write_file("scratch_hitl_dir/old.txt", "old\n");
    dir.write_file("patch_del.txt", "delete me\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_destructive.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("turn1");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("y");
    driver.wait_for_stdout_contains("Destructive bash_pty turn finished.", Duration::from_secs(10));

    let off2 = driver.stdout_len();
    driver.send_line("turn2");
    driver.wait_for_stdout_contains_from(off2, "rm -rf", Duration::from_secs(10));
    driver.send_line("y");
    driver.wait_for_stdout_contains_from(off2, "Patch delete turn finished.", Duration::from_secs(10));

    let off3 = driver.stdout_len();
    driver.send_line("turn3");
    driver.wait_for_stdout_contains_from(off3, "Post-HITL follow-up completed.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!dir.exists("scratch_hitl_dir"));
    assert!(!dir.exists("patch_del.txt"));
    assert_eq!(dir.read_file("post_hitl.txt"), "persisted after hitl\n");
}

#[test]
fn t3_pair_08_f5_f7_compact_clear_and_secret_redaction_in_plain() {
    let dir = TestDir::new("chat_t3_pair_08");
    dir.write_file(".env", "SECRET_KEY=PLAIN_COMPACT_SECRET_99\n");
    let mut big = String::new();
    for i in 0..320 {
        big.push_str(&format!(
            "line {i:03}: PLAIN_COMPACT_SECRET_99 padding text for spill test\n"
        ));
    }
    dir.write_file("large_input.txt", &big);

    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_compact_pinned.toml",
        &cli_fixture_path("chat_compact_spill.json"),
    )
    .run_with_stdin(b"read large\nwrite summary\n/compact\n/clear\n/stats\nfollow\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains("PLAIN_COMPACT_SECRET_99"),
        "stdout leaked secret"
    );
    let log_path = sess.join("events.jsonl");
    let raw_events = fs::read_to_string(&log_path).expect("read events.jsonl");
    assert!(
        !raw_events.contains("PLAIN_COMPACT_SECRET_99"),
        "events.jsonl leaked secret"
    );
    let events = read_events_jsonl(&log_path);
    let cps = find_payloads(&events, "compaction_checkpoint");
    assert_eq!(cps.len(), 1);
    assert!(
        !cps[0]
            .pointer("/payload/pinned_constraints_hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
    );
}

#[test]
fn t3_pair_09_f1_f7_auto_ui_pipe_disable_scaffolds_and_stderr_logs() {
    let dir = TestDir::new("chat_t3_pair_09");
    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "auto",
            "--disable-scaffolds",
            "--profile",
            "software-dev",
            "--profile-overlay",
        ])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .env("QIOQIO_LOG", "info")
        .run_with_stdin(b"hello\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_stdout_free_of_tracing(&out.stdout);
    assert!(!out.stderr.trim().is_empty());
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(find_payloads(&events, "hook_decision").into_iter().all(|h| {
        h.pointer("/payload/plugin_id").and_then(Value::as_str)
            != Some("m12_temporary_scaffolds")
    }));
}

#[test]
fn t3_pair_10_f3_f6_resume_after_ask_user_preserves_answer_context() {
    let dir = TestDir::new("chat_t3_pair_10");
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
    driver.send_line("staging");
    driver.wait_for_stdout_contains("Ask-user answer received", Duration::from_secs(10));
    driver.send_line("/quit");
    let out1 = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out1.success, "session A failed: {}", out1.stderr);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"verify\n/quit\n");
    assert!(out2.success, "session B failed: {}", out2.stderr);

    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head = read_head_file(&log_path).expect("head");
    let lineage = walk_lineage(&events, &head);
    let ask_pos = lineage
        .iter()
        .position(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && ev.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
                && ev.pointer("/payload/output/content").and_then(Value::as_str) == Some("staging")
        })
        .expect("expected ask_user 'staging' tool_result in lineage");
    let resumed_user_pos = lineage
        .iter()
        .position(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("user_input")
                && ev.pointer("/payload/content").and_then(Value::as_str) == Some("verify")
        })
        .expect("expected Session B user_input 'verify' in lineage");
    assert!(ask_pos < resumed_user_pos);
}

#[test]
fn t3_pair_11_f4_f8_tui_pty_mid_run_sigint_cancel_and_session_log() {
    let dir = TestDir::new("chat_t3_pair_11");
    let sess = dir.child("sess");

    let outcome = chat_tui_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_steering_sync.json"),
    )
    .env("QIOQIO_LOG", "info")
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
            PtyStep::SendBytes(vec![0x03]),
            PtyStep::WaitForPtyContains {
                substr: "Turn cancelled.".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0);
    assert!(!dir.exists("after_steer.txt"));
    assert_session_log_clean(&sess, true, &[]);
    assert_stdout_free_of_tracing(&outcome.stripped_text());
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t3_pair_12_f6_f8_tui_pty_hitl_modal_approve_and_reject() {
    // Subcase A: approve
    {
        let dir = TestDir::new("chat_t3_pair_12_a");
        dir.write_file("keep_or_remove/a.txt", "a\n");
        let sess = dir.child("sess");
        let events_path = sess.join("events.jsonl");

        let outcome = chat_tui_cmd(
            &dir,
            &sess,
            "overlay_local_dev.toml",
            &cli_fixture_path("chat_hitl_single_rm.json"),
        )
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "❯".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("rm".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "Approval Required".to_owned(),
                    timeout_ms: 8000,
                },
                // HighRisk tier requires two-stage confirmation: Stage 1 'y' -> Stage 2 'Y'.
                PtyStep::SendBytes(b"y".to_vec()),
                PtyStep::WaitForPtyContains {
                    substr: "Confirm Allow once".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendBytes(b"Y".to_vec()),
                PtyStep::WaitForFileContains {
                    path: events_path,
                    substr: "Single rm_rf turn completed.".to_owned(),
                    min_count: 1,
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(20),
        );

        assert_eq!(outcome.status_code, 0);
        assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
        assert!(!dir.exists("keep_or_remove"));
    }

    // Subcase B: reject
    {
        let dir = TestDir::new("chat_t3_pair_12_b");
        dir.write_file("keep_or_remove/b.txt", "b\n");
        let sess = dir.child("sess");
        let events_path = sess.join("events.jsonl");

        let outcome = chat_tui_cmd(
            &dir,
            &sess,
            "overlay_local_dev.toml",
            &cli_fixture_path("chat_hitl_single_rm.json"),
        )
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "❯".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("rm".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "Approval Required".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendBytes(b"n".to_vec()),
                PtyStep::WaitForFileContains {
                    path: events_path,
                    substr: "\"block\"".to_owned(),
                    min_count: 1,
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(20),
        );

        assert_eq!(outcome.status_code, 0);
        assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
        assert!(dir.exists("keep_or_remove/b.txt"));
    }
}
