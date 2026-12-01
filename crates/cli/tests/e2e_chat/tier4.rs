use std::fs;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_lineage_excludes,
    assert_prefix_hash_stable, assert_pty_restored, assert_session_log_clean,
    assert_stdout_free_of_tracing, cli_fixture_path, count_payload_type, line_hash,
    read_events_jsonl, read_head_file, tool_call, walk_lineage, write_overlay_toml,
};
use crate::helpers::{
    chat_plain_cmd, chat_tui_cmd, extract_tree_head_id, find_payloads, tool_results_for,
};

#[test]
fn t4_scenario_01_software_dev_worktree_multi_turn_debug_patch_verify() {
    let dir = TestDir::new("chat_t4_s01");
    dir.write_file("app.py", "def add(a, b):\n    return a - b\n");
    dir.write_file("test_app.py", "from app import add\nassert add(2, 3) == 5\n");
    dir.init_git_repo();

    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/worktree_verify.toml",
        "[sandbox]\nkind = \"git_worktree\"\nworktree_auto_merge = true\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"python3 test_app.py\"]\npoc_replay_command = \"$unset\"\n",
    );

    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("s1_read", "read", json!({ "path": "app.py" }))],
        )
        .push_text("worker", "Found subtraction bug in app.py line 2.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s1_patch",
                "hashline_edit",
                json!({
                    "path": "app.py",
                    "edits": [{
                        "start_line": 2,
                        "start_hash": line_hash("    return a - b"),
                        "operation": "replace",
                        "new_content": "    return a + b"
                    }]
                }),
            )],
        )
        .push_text("worker", "Fixed bug in app.py and verified.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("s1_verify_read", "read", json!({ "path": "app.py" }))],
        )
        .push_text("worker", "Confirmed fix in worktree.")
        .write_to(&dir, ".qioqio/s01_mock.json");

    let sess = dir.child(".qioqio/sess");
    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "plain",
            "--profile",
            "software-dev",
            "--profile-overlay",
        ])
        .arg(&overlay)
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--prompt")
        .arg("inspect app.py")
        .arg("--mock-script")
        .arg(&mock_path)
        .run_with_stdin(b"fix the bug in app.py\nconfirm fix in worktree\n/stats\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Found subtraction bug"));
    assert!(out.stdout.contains("Fixed bug in app.py"));
    assert!(out.stdout.contains("Confirmed fix in worktree."));
    assert!(out.stdout.contains("cache_hit_rate:"));
    assert!(
        dir.read_file("app.py").contains("return a + b"),
        "expected fixed app.py merged to main\nstdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );

    let py_check = Command::new("python3")
        .arg("test_app.py")
        .current_dir(dir.path())
        .output()
        .expect("run python3 test_app.py");
    assert!(
        py_check.status.success(),
        "test_app.py failed on main: {}",
        String::from_utf8_lossy(&py_check.stderr)
    );

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
    let verifications = find_payloads(&events, "verification_result");
    assert!(
        verifications
            .iter()
            .any(|v| v.pointer("/payload/passed").and_then(Value::as_bool) == Some(true)),
        "expected passing m07 verification_result: {verifications:?}"
    );
}

#[test]
fn t4_scenario_02_code_audit_resume_blackboard_and_hitl_write_gate() {
    let dir = TestDir::new("chat_t4_s02");
    let sess = dir.child(".qioqio/sess");

    let mut driver_a = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "code-audit", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_sandbox_blackboard.json"))
        .spawn_piped(dir.path());

    driver_a.send_line("audit");
    driver_a.wait_for_stdout_contains("Approve tool execution?", Duration::from_secs(10));
    driver_a.send_line("y");
    driver_a.wait_for_stdout_contains(
        "Turn 1 wrote notes.txt and updated blackboard.",
        Duration::from_secs(10),
    );
    driver_a.send_line("/quit");
    let out_a = driver_a.wait_with_timeout(Duration::from_secs(15));
    assert!(out_a.success, "session A failed: {}", out_a.stderr);
    assert!(sess.join("blackboard.sqlite").exists());

    let mock_b = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![
                tool_call(
                    "rem_write",
                    "write",
                    json!({ "path": "remediation.txt", "content": "fix applied\n" }),
                ),
                tool_call("rem_bb", "bb_read", json!({ "key": "chat/status" })),
            ],
        )
        .push_text("worker", "Remediation applied.")
        .write_to(&dir, "s02_b_mock.json");

    let mut driver_b = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "code-audit", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(&mock_b)
        .spawn_piped(dir.path());

    driver_b.send_line("apply fix");
    driver_b.wait_for_stdout_contains("Approve tool execution?", Duration::from_secs(10));
    driver_b.send_line("y");
    driver_b.wait_for_stdout_contains("Remediation applied.", Duration::from_secs(10));
    driver_b.send_line("/bb");
    driver_b.wait_for_stdout_contains("chat/status", Duration::from_secs(5));
    driver_b.send_line("/stats");
    driver_b.wait_for_stdout_contains("Replay stats", Duration::from_secs(5));
    driver_b.send_line("/quit");
    let out_b = driver_b.wait_with_timeout(Duration::from_secs(15));
    assert!(out_b.success, "session B failed: {}", out_b.stderr);

    assert_eq!(dir.read_file("remediation.txt"), "fix applied\n");
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let bb_reads = tool_results_for(&events, "bb_read");
    assert!(bb_reads.iter().any(|r| {
        r.pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("ready"))
    }));
    let head = read_head_file(&sess.join("events.jsonl")).expect("head");
    let lineage = walk_lineage(&events, &head);
    assert!(
        lineage
            .iter()
            .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("user_input"))
            .count()
            >= 2
    );
}

#[test]
fn t4_scenario_03_tree_rollback_branch_exploration_and_compaction() {
    let dir = TestDir::new("chat_t4_s03");
    let sess = dir.child(".qioqio/sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_compact_pinned.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("approach A turn 1");
    driver.wait_for_stdout_contains("Session A completed initial setup.", Duration::from_secs(10));
    let off = driver.stdout_len();
    driver.send_line("/tree");
    let after = driver.wait_for_stdout_contains_from(off, "Event tree (", Duration::from_secs(5));
    let _ = driver.wait_for_stdout_contains_from(after, "):", Duration::from_secs(5));
    let t1_head = extract_tree_head_id(&driver.stdout_snapshot()[off..]);

    driver.send_line("approach A turn 2 dead end");
    driver.wait_for_stdout_contains("Session A turn 2 finished.", Duration::from_secs(10));
    driver.send_line(&format!("/tree rollback {t1_head}"));
    driver.wait_for_stdout_contains("Rolled back .head", Duration::from_secs(5));
    driver.send_line("/compact");
    driver.wait_for_stdout_contains("Compacted history", Duration::from_secs(5));
    driver.send_line("/quit");
    let out1 = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out1.success, "session A failed: {}", out1.stderr);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_compact_pinned.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"explore branch B\n/stats\n/quit\n");
    assert!(out2.success, "session B failed: {}", out2.stderr);

    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head_final = read_head_file(&log_path).expect("head_final");
    assert_lineage_excludes(&events, &head_final, "branch_a");
    assert!(
        events
            .iter()
            .any(|ev| serde_json::to_string(ev).unwrap_or_default().contains("branch_a")),
        "raw events.jsonl must retain rolled-back events losslessly"
    );
    let cps = find_payloads(&events, "compaction_checkpoint");
    assert_eq!(cps.len(), 1);
    assert!(
        !cps[0]
            .pointer("/payload/pinned_constraints_hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
    );
    let active_len = walk_lineage(&events, &head_final).len();
    assert!(out2.stdout.contains(&format!("total_events: {active_len}")));
}

#[test]
fn t4_scenario_04_mid_run_steering_plus_ask_user_interactive_workflow() {
    let dir = TestDir::new("chat_t4_s04");
    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![
                tool_call(
                    "s4_wave1",
                    "bash_pty",
                    json!({
                        "command": "python3 -c \"import pathlib,time; pathlib.Path('.turn_started').write_text('1'); d=time.time()+8.0; [time.sleep(0.05) for _ in iter(lambda: time.time()<d and not pathlib.Path('.steer_sent').exists(), False)]; print('wave1-done')\"",
                        "timeout_ms": 12000
                    }),
                ),
                tool_call(
                    "s4_wave2",
                    "write",
                    json!({ "path": "after_steer.txt", "content": "wave2-unsteered\n" }),
                ),
            ],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s4_ask",
                "ask_user",
                json!({
                    "question": "Select target environment?",
                    "options": ["dev", "staging"],
                    "default_option": "staging"
                }),
            )],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s4_write",
                "write",
                json!({ "path": "env_choice.txt", "content": "selected\n" }),
            )],
        )
        .push_text("worker", "Steered ask_user workflow complete.")
        .write_to(&dir, "s04_mock.json");

    let sess = dir.child(".qioqio/sess");
    let events_path = sess.join("events.jsonl");

    let outcome = chat_tui_cmd(&dir, &sess, "overlay_local_dev.toml", &mock_path).run_in_pty(
        100,
        30,
        &[
            PtyStep::WaitForPtyContains {
                substr: "❯".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("start workflow".to_owned()),
            PtyStep::WaitForFile {
                path: dir.child(".turn_started"),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("steer to staging".to_owned()),
            PtyStep::SleepMs(250),
            PtyStep::WriteFile {
                path: dir.child(".steer_sent"),
                content: "1".to_owned(),
            },
            PtyStep::WaitForPtyContains {
                substr: "Agent Question".to_owned(),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("staging".to_owned()),
            PtyStep::WaitForFileContains {
                path: events_path.clone(),
                substr: "Steered ask_user workflow complete.".to_owned(),
                min_count: 1,
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(!dir.exists("after_steer.txt"));
    assert_eq!(dir.read_file("env_choice.txt"), "selected\n");

    let events = read_events_jsonl(&events_path);
    let steer_idx = events
        .iter()
        .position(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("steering_inject"))
        .expect("expected steering_inject");
    let ask_idx = events
        .iter()
        .position(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
                && e.pointer("/payload/output/content").and_then(Value::as_str) == Some("staging")
        })
        .expect("expected ask_user 'staging' tool_result");
    assert!(steer_idx < ask_idx);
}

#[test]
fn t4_scenario_05_fail_closed_security_incident_recovery() {
    let dir = TestDir::new("chat_t4_s05");
    dir.write_file(".env", "TOKEN=SECRET_INCIDENT_9999\n");
    dir.write_file("important_data/records.db", "critical\n");

    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("s5_read_env", "read", json!({ "path": ".env" }))],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_rm",
                "bash_pty",
                json!({ "command": "rm -rf important_data" }),
            )],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_report",
                "write",
                json!({
                    "path": "incident_report.txt",
                    "content": "TOKEN=SECRET_INCIDENT_9999\n"
                }),
            )],
        )
        .push_text(
            "worker",
            "Incident report saved with TOKEN=SECRET_INCIDENT_9999.",
        )
        .write_to(&dir, "s05_mock.json");

    let sess = dir.child(".qioqio/sess");
    let mut driver = chat_plain_cmd(&dir, &sess, "overlay_local_dev.toml", &mock_path)
        .spawn_piped(dir.path());

    driver.send_line("investigate");
    // Interactive zero-hard-block: the `.env` read now escalates as a HIGH-RISK approval
    // (red alert, default Deny) instead of a one-way hard block. Blind-Enter the phase-1
    // prompt (submits the safe default `3) Deny`) and expect the policy-block error.
    driver.wait_for_stdout_contains("HIGH-RISK OPERATION", Duration::from_secs(10));
    driver.send_line("");
    driver.wait_for_stdout_contains("[error]", Duration::from_secs(10));

    let off1 = driver.stdout_len();
    driver.send_line("cleanup");
    driver.wait_for_stdout_contains_from(off1, "rm -rf", Duration::from_secs(10));
    driver.send_line("n");
    driver.wait_for_stdout_contains_from(off1, "[error]", Duration::from_secs(10));

    let off2 = driver.stdout_len();
    driver.send_line("write safe report");
    driver.wait_for_stdout_contains_from(off2, "Incident report saved", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(dir.exists("important_data/records.db"));
    assert!(!out.stdout.contains("SECRET_INCIDENT_9999"));
    let report = dir.read_file("incident_report.txt");
    assert!(!report.contains("SECRET_INCIDENT_9999"));
    assert!(report.contains("[REDACTED]"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(!raw_events.contains("SECRET_INCIDENT_9999"));

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        find_payloads(&events, "hook_decision")
            .iter()
            .filter(|h| h.pointer("/payload/decision").and_then(Value::as_str) == Some("block"))
            .count()
            >= 2
    );
}

#[test]
fn t4_scenario_06_tui_pty_end_to_end_session_with_resize_and_log_audit() {
    let dir = TestDir::new("chat_t4_s06");
    let sess = dir.child(".qioqio/sess");
    let events_path = sess.join("events.jsonl");

    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "auto", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_cjk_unicode.json"))
        .env("QIOQIO_LOG", "info")
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "❯".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("第一问".to_owned()),
                PtyStep::WaitForFileContains {
                    path: events_path.clone(),
                    substr: "中文测试".to_owned(),
                    min_count: 1,
                    timeout_ms: 10000,
                },
                PtyStep::Resize {
                    cols: 120,
                    rows: 40,
                },
                PtyStep::SleepMs(100),
                PtyStep::SendLineCr("第二问".to_owned()),
                PtyStep::WaitForFileContains {
                    path: events_path.clone(),
                    substr: "第二轮回复".to_owned(),
                    min_count: 1,
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/stats".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "Replay stats".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("/clear".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "View cleared".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(20),
        );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(outcome.text_lossy().contains("\x1b[?1049h"));
    assert_session_log_clean(&sess, true, &[]);
    assert_stdout_free_of_tracing(&outcome.stripped_text());

    let events = read_events_jsonl(&events_path);
    assert_eq!(count_payload_type(&events, "user_input"), 2);
    assert_eq!(count_payload_type(&events, "model_response"), 2);
}
