use super::*;


// ============================================================================
// F4: Mid-Run `SteeringMessage`, Cancel & Clean Exit (5 tests)
// ============================================================================

#[test]
fn t1_f04_01_mid_run_steering_records_steering_inject_and_skips_wave2() {
    let dir = TestDir::new("chat_t1_f04_01");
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
            PtyStep::SendLineCr("start task".to_owned()),
            PtyStep::WaitForFile {
                path: dir.child(".turn_started"),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("prioritize module B".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "prioritize module B".to_owned(),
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
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0, "PTY exited {}", outcome.status_code);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(
        !dir.exists("after_steer.txt"),
        "wave 2 write after_steer.txt should have been skipped after steering"
    );

    let events = read_events_jsonl(&events_path);
    let steer_idx = events
        .iter()
        .position(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("steering_inject")
                && ev
                    .pointer("/payload/content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains("prioritize module B"))
        })
        .expect("expected steering_inject event for 'prioritize module B'");
    let second_req_idx = events
        .iter()
        .enumerate()
        .filter(|(_, ev)| ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .nth(1)
        .map(|(i, _)| i)
        .expect("expected second model_request");
    assert!(
        steer_idx < second_req_idx,
        "steering_inject ({steer_idx}) should precede second model_request ({second_req_idx})"
    );
}

#[test]
fn t1_f04_02_multiple_steering_messages_queued_fifo() {
    let dir = TestDir::new("chat_t1_f04_02");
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
            PtyStep::SendLineCr("steer_first".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "steer_first".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("steer_second".to_owned()),
            PtyStep::WaitForPtyContains {
                substr: "steer_second".to_owned(),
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
            PtyStep::SendLineCr("/quit".to_owned()),
        ],
        Duration::from_secs(20),
    );

    assert_eq!(outcome.status_code, 0, "PTY exited {}", outcome.status_code);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);

    let events = read_events_jsonl(&events_path);
    let steers: Vec<&str> = find_payloads(&events, "steering_inject")
        .into_iter()
        .filter_map(|ev| ev.pointer("/payload/content").and_then(Value::as_str))
        .collect();
    assert_eq!(steers, vec!["steer_first", "steer_second"]);
}

#[test]
fn t1_f04_03_clean_exit_via_slash_exit() {
    let dir = TestDir::new("chat_t1_f04_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"hello\n/exit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head = read_head_file(&log_path).expect("head");
    assert_eq!(
        events.last().and_then(|e| e.get("id")).and_then(Value::as_str),
        Some(head.as_str())
    );
    let raw = fs::read_to_string(&log_path).expect("read events.jsonl");
    assert!(raw.ends_with('\n'));
}

#[test]
fn t1_f04_04_clean_exit_via_slash_quit() {
    let dir = TestDir::new("chat_t1_f04_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"hello\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stderr.trim().is_empty(), "unexpected stderr: {}", out.stderr);
    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let head = read_head_file(&log_path).expect("head");
    assert_eq!(
        events.last().and_then(|e| e.get("id")).and_then(Value::as_str),
        Some(head.as_str())
    );
}

#[test]
fn t1_f04_05_clean_exit_via_eof_ctrl_d_after_prompt() {
    let dir = TestDir::new("chat_t1_f04_05");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .args(["--prompt", "hello"])
    .run_with_stdin(b"");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "model_response"), 1);
}

// ============================================================================
// F5: Shared Slash Commands (5 tests)
// ============================================================================

#[test]
fn t1_f05_01_slash_help_lists_commands_with_zero_llm_calls() {
    let dir = TestDir::new("chat_t1_f05_01");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_empty.json"),
    )
    .run_with_stdin(b"/help\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    for cmd in [
        "/help", "/stats", "/tree", "/bb", "/compact", "/clear", "/exit", "/quit",
    ] {
        assert!(
            out.stdout.contains(cmd),
            "/help output missing '{cmd}':\n{}",
            out.stdout
        );
    }
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = read_events_jsonl(&log_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t1_f05_02_slash_stats_matches_replay_stats_contract() {
    let dir = TestDir::new("chat_t1_f05_02");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"run turn1\n/stats\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    for marker in [
        "Replay stats (head=",
        "total_events:",
        "tools:",
        "tokens:",
        "cache_hit_rate:",
    ] {
        assert!(
            out.stdout.contains(marker),
            "/stats missing '{marker}':\n{}",
            out.stdout
        );
    }

    let (_, replay_val) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(sess.join("events.jsonl"))
        .args(["--stats", "--json"])
        .run_json();
    let total_events = replay_val
        .pointer("/stats/total_events")
        .and_then(Value::as_u64)
        .expect("total_events");
    let in_tok = replay_val
        .pointer("/stats/usage/input_tokens")
        .and_then(Value::as_u64)
        .expect("input_tokens");
    assert!(out.stdout.contains(&format!("total_events: {total_events}")));
    assert!(out.stdout.contains(&format!("input={in_tok}")));
}

#[test]
fn t1_f05_03_slash_tree_and_rollback_losslessly_forks_branch() {
    let dir = TestDir::new("chat_t1_f05_03");
    let sess = dir.child("sess");
    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("turn 1");
    driver.wait_for_stdout_contains("Session A completed", Duration::from_secs(10));

    let tree_off = driver.stdout_len();
    driver.send_line("/tree");
    let after_header = driver.wait_for_stdout_contains_from(tree_off, "Event tree (", Duration::from_secs(5));
    let _ = driver.wait_for_stdout_contains_from(after_header, "):", Duration::from_secs(5));
    let t1_head = extract_tree_head_id(&driver.stdout_snapshot()[tree_off..]);

    driver.send_line("turn 2");
    driver.wait_for_stdout_contains("Session A turn 2 finished", Duration::from_secs(10));

    driver.send_line(&format!("/tree rollback {t1_head}"));
    driver.wait_for_stdout_contains("Rolled back .head", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);

    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    assert!(
        events
            .iter()
            .any(|ev| serde_json::to_string(ev).unwrap_or_default().contains("branch_a")),
        "expected raw events.jsonl to retain Turn 2 branch_a events losslessly"
    );
    assert_eq!(read_head_file(&log_path).as_deref(), Some(t1_head.as_str()));
    assert_lineage_excludes(&events, &t1_head, "branch_a");
}

#[test]
fn t1_f05_04_slash_bb_list_and_read_show_entries_and_leases() {
    let dir = TestDir::new("chat_t1_f05_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"run turn1\n/bb\n/bb read chat/status\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("chat/status"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("intent/notes"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("ready"), "stdout:\n{}", out.stdout);
}

#[test]
fn t1_f05_05_slash_compact_and_clear_semantics() {
    let dir = TestDir::new("chat_t1_f05_05");
    let mut big = String::new();
    for i in 0..320 {
        big.push_str(&format!(
            "line {i:03}: padding text for M05 L1 spill and compaction test\n"
        ));
    }
    assert!(big.len() > 18_000);
    dir.write_file("large_input.txt", &big);

    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_compact_pinned.toml",
        &cli_fixture_path("chat_compact_spill.json"),
    )
    .run_with_stdin(b"read large\nwrite summary\n/compact\n/clear\n/stats\nfollow up\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("View cleared (events.jsonl preserved)."));
    assert!(out.stdout.contains("Post-compaction turn preserved pinned constraints."));

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let checkpoints = find_payloads(&events, "compaction_checkpoint");
    assert_eq!(checkpoints.len(), 1, "expected 1 compaction_checkpoint");
    let hash = checkpoints[0]
        .pointer("/payload/pinned_constraints_hash")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(!hash.is_empty(), "expected non-empty pinned_constraints_hash");
    assert_prefix_hash_stable(&events);
}

// ============================================================================
// F6: Async HITL & `ask_user` (5 tests)
// ============================================================================

#[test]
fn t1_f06_01_hitl_approve_destructive_bash_executes() {
    let dir = TestDir::new("chat_t1_f06_01");
    dir.write_file("scratch_hitl_dir/file.txt", "temp\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_destructive.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("clean scratch");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("y");
    driver.wait_for_stdout_contains("Destructive bash_pty turn finished", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!dir.exists("scratch_hitl_dir"), "scratch_hitl_dir should be deleted");
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let bash_res = tool_results_for(&events, "bash_pty");
    assert!(!bash_res.is_empty());
    assert_eq!(
        bash_res[0].pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false)
    );
}

#[test]
fn t1_f06_02_hitl_approve_apply_patch_delete_executes() {
    let dir = TestDir::new("chat_t1_f06_02");
    dir.write_file("del_me.txt", "remove this line\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_apply_patch_delete.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("delete file");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("yes");
    driver.wait_for_stdout_contains("Patch deletion complete", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!dir.exists("del_me.txt"), "del_me.txt should be deleted");
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let del_res = tool_results_for(&events, "bash_pty");
    assert!(!del_res.is_empty());
    assert_eq!(
        del_res[0].pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false)
    );
}

#[test]
fn t1_f06_03_hitl_reject_destructive_command_blocks_and_continues() {
    let dir = TestDir::new("chat_t1_f06_03");
    dir.write_file("keep_or_remove/important.txt", "keep\n");
    let sess = dir.child("sess");

    let mut driver = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_hitl_single_rm.json"),
    )
    .spawn_piped(dir.path());

    driver.send_line("try rm");
    driver.wait_for_stdout_contains("rm -rf", Duration::from_secs(10));
    driver.send_line("n");
    driver.wait_for_stdout_contains("Single rm_rf turn completed.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(dir.exists("keep_or_remove/important.txt"));
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let hooks = find_payloads(&events, "hook_decision");
    assert!(
        hooks.iter().any(|h| {
            h.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }),
        "expected hook_decision block event: {hooks:?}"
    );
}

#[test]
fn t1_f06_04_ask_user_returns_piped_answer_to_model() {
    let dir = TestDir::new("chat_t1_f06_04");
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
    driver.send_line("dev");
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
        Some("dev")
    );
}

#[test]
fn t1_f06_05_code_audit_file_write_hitl_approve_and_reject() {
    let dir = TestDir::new("chat_t1_f06_05");
    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w1",
                "write",
                json!({ "path": "audit_a.txt", "content": "audit a\n" }),
            )],
        )
        .push_text("worker", "Audit A written.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w2",
                "write",
                json!({ "path": "audit_b.txt", "content": "audit b\n" }),
            )],
        )
        .push_text("worker", "Audit B skipped.")
        .write_to(&dir, "audit_hitl_mock.json");

    let sess = dir.child("sess");
    let mut driver = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "code-audit", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_audit_writable.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(&mock_path)
        .spawn_piped(dir.path());

    driver.send_line("write a");
    driver.wait_for_stdout_contains("Approve tool execution?", Duration::from_secs(10));
    driver.send_line("y");
    driver.wait_for_stdout_contains("Audit A written.", Duration::from_secs(10));

    let off = driver.stdout_len();
    driver.send_line("write b");
    driver.wait_for_stdout_contains_from(off, "Approve tool execution?", Duration::from_secs(10));
    driver.send_line("n");
    driver.wait_for_stdout_contains_from(off, "Audit B skipped.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(dir.exists("audit_a.txt"));
    assert!(!dir.exists("audit_b.txt"));
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        find_payloads(&events, "hook_decision")
            .iter()
            .any(|h| h.pointer("/payload/decision").and_then(Value::as_str) == Some("block"))
    );
}
