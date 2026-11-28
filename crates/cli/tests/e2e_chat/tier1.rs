use std::fs;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_lineage_excludes,
    assert_prefix_hash_stable, assert_pty_restored, assert_session_log_clean,
    assert_stdout_free_of_tracing, cli_fixture_path, count_payload_type, read_events_jsonl,
    read_head_file, tool_call, walk_lineage, write_overlay_toml,
};
use crate::helpers::{
    chat_plain_cmd, chat_tui_cmd, extract_tree_head_id, find_default_session_dir, find_payloads,
    tool_results_for,
};

// ============================================================================
// F1: `chat` CLI Entry & `--ui` Resolution (5 tests)
// ============================================================================

#[test]
fn t1_f01_01_chat_help_lists_all_required_flags() {
    let dir = TestDir::new("chat_t1_f01_01");
    let top_help = HarnessCmd::new(&dir).arg("--help").run();
    assert!(top_help.success, "--help failed: {}", top_help.stderr);
    assert!(
        top_help.stdout.contains("chat"),
        "top-level --help missing 'chat':\n{}",
        top_help.stdout
    );

    let chat_help = HarnessCmd::new(&dir).args(["chat", "--help"]).run();
    assert!(chat_help.success, "chat --help failed: {}", chat_help.stderr);
    for flag in [
        "--profile",
        "--model-profile",
        "--profile-overlay",
        "--workdir",
        "--session-dir",
        "--resume",
        "--ui",
        "--prompt",
        "--mock-script",
        "--disable-scaffolds",
    ] {
        assert!(
            chat_help.stdout.contains(flag),
            "chat --help missing flag '{flag}':\n{}",
            chat_help.stdout
        );
    }
}

#[test]
fn t1_f01_02_ui_auto_resolves_to_plain_when_piped() {
    let dir = TestDir::new("chat_t1_f01_02");
    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .args(["--ui", "auto"])
        .run_with_stdin(b"hello\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("Turn 1 reply"),
        "expected Turn 1 reply on stdout:\n{}",
        out.stdout
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "user_input"), 1);
    assert_eq!(count_payload_type(&events, "model_response"), 1);
}

#[test]
fn t1_f01_03_explicit_ui_plain_with_initial_prompt() {
    let dir = TestDir::new("chat_t1_f01_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .args(["--prompt", "initial turn"])
    .run_with_stdin(b"/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply"), "stdout:\n{}", out.stdout);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let user_inputs = find_payloads(&events, "user_input");
    assert_eq!(user_inputs.len(), 1);
    assert_eq!(
        user_inputs[0].pointer("/payload/content").and_then(Value::as_str),
        Some("initial turn")
    );
    assert_eq!(count_payload_type(&events, "model_response"), 1);
}

#[test]
fn t1_f01_04_profile_model_overlay_and_disable_scaffolds() {
    let dir = TestDir::new("chat_t1_f01_04");
    let custom_sess = dir.child("custom_session");
    let out = chat_plain_cmd(
        &dir,
        &custom_sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .args(["--model-profile", "claude", "--disable-scaffolds"])
    .run_with_stdin(b"check flags\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let log_path = custom_sess.join("events.jsonl");
    assert!(log_path.exists(), "missing {}", log_path.display());
    assert!(custom_sess.join("events.jsonl.head").exists());

    let events = read_events_jsonl(&log_path);
    let scaffold_hooks: Vec<_> = find_payloads(&events, "hook_decision")
        .into_iter()
        .filter(|ev| {
            ev.pointer("/payload/plugin_id").and_then(Value::as_str)
                == Some("m12_temporary_scaffolds")
        })
        .collect();
    assert!(
        scaffold_hooks.is_empty(),
        "expected no m12_temporary_scaffolds hook_decision with --disable-scaffolds: {scaffold_hooks:?}"
    );
}

#[test]
fn t1_f01_05_default_session_dir_created_under_workdir() {
    let dir = TestDir::new("chat_t1_f01_05");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"hi\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let sess = find_default_session_dir(dir.path());
    let log_path = sess.join("events.jsonl");
    assert!(log_path.exists(), "missing {}", log_path.display());
    let head = read_head_file(&log_path).expect("head sidecar present");
    let events = read_events_jsonl(&log_path);
    let lineage = walk_lineage(&events, &head);
    assert!(!lineage.is_empty());
}

// ============================================================================
// F2: Multi-Turn `FollowUpTask` & Persistent Sandbox/Cache (5 tests)
// ============================================================================

#[test]
fn t1_f02_01_multi_turn_piped_qa_persists_lineage() {
    let dir = TestDir::new("chat_t1_f02_01");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"turn one\nturn two\nturn three\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply"));
    assert!(out.stdout.contains("Turn 2 reply"));
    assert!(out.stdout.contains("Turn 3 reply"));

    let log_path = sess.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    assert_eq!(count_payload_type(&events, "user_input"), 3);
    assert_eq!(count_payload_type(&events, "model_response"), 3);
    let head = read_head_file(&log_path).expect("head");
    let lineage = walk_lineage(&events, &head);
    assert_eq!(lineage.len(), events.len());
}

#[test]
fn t1_f02_02_persistent_sandbox_files_visible_across_turns() {
    let dir = TestDir::new("chat_t1_f02_02");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"write note\nread note\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(dir.read_file("notes.txt"), "turn1-sandbox-note\n");
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let reads = tool_results_for(&events, "read");
    assert!(!reads.is_empty(), "expected read tool_result");
    assert_eq!(
        reads[0].pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false)
    );
    assert!(
        reads[0]
            .pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("turn1-sandbox-note"))
    );
}

#[test]
fn t1_f02_03_persistent_blackboard_shared_across_turns() {
    let dir = TestDir::new("chat_t1_f02_03");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_sandbox_blackboard.json"),
    )
    .run_with_stdin(b"set status\nverify status\n/bb read chat/status\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let bb_reads = tool_results_for(&events, "bb_read");
    assert!(!bb_reads.is_empty(), "expected bb_read tool_result");
    assert!(
        bb_reads[0]
            .pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("ready"))
    );
    assert!(
        out.stdout.contains("ready"),
        "expected /bb read chat/status to show 'ready':\n{}",
        out.stdout
    );
    assert!(sess.join("blackboard.jsonl").exists());
}

#[test]
fn t1_f02_04_kv_cache_static_prefix_hash_invariant_across_turns() {
    let dir = TestDir::new("chat_t1_f02_04");
    let sess = dir.child("sess");
    let out = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_multiturn_basic.json"),
    )
    .run_with_stdin(b"t1\nt2\nt3\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(count_payload_type(&events, "model_request") >= 3);
    assert_prefix_hash_stable(&events);
}

#[test]
fn t1_f02_05_followup_git_worktree_persists_and_automerges_on_exit() {
    let dir = TestDir::new("chat_t1_f02_05");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/worktree_overlay.toml",
        "[sandbox]\nkind = \"git_worktree\"\nworktree_auto_merge = true\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let sess = dir.child(".qioqio/sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_sandbox_blackboard.json"))
        .run_with_stdin(b"turn1\nturn2\nturn3\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        dir.exists("notes.txt"),
        "expected notes.txt merged to main\nstdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(dir.read_file("notes.txt"), "turn1-sandbox-note\n");
    assert_eq!(dir.read_file("followup.txt"), "turn3-followup\n");

    let wt_list = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(dir.path())
        .output()
        .expect("git worktree list");
    let wt_stdout = String::from_utf8_lossy(&wt_list.stdout);
    let worktree_count = wt_stdout
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count();
    assert_eq!(
        worktree_count, 1,
        "expected worktree cleaned up after /quit:\n{wt_stdout}"
    );
}

// ============================================================================
// F3: `--resume` Lineage Restoration (5 tests)
// ============================================================================

#[test]
fn t1_f03_01_resume_from_session_dir_continues_lineage() {
    let dir = TestDir::new("chat_t1_f03_01");
    let sess = dir.child("sess");

    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .run_with_stdin(b"setup\nbranch\n/quit\n");
    assert!(out1.success, "run1 failed: {}", out1.stderr);
    let log_path = sess.join("events.jsonl");
    let head_1 = read_head_file(&log_path).expect("head_1");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"check resumed\n/quit\n");

    assert!(out2.success, "run2 failed: {}", out2.stderr);
    assert!(
        out2.stdout.contains("Resumed session B"),
        "stdout:\n{}",
        out2.stdout
    );
    let head_2 = read_head_file(&log_path).expect("head_2");
    assert_ne!(head_1, head_2);
    let events = read_events_jsonl(&log_path);
    let lineage = walk_lineage(&events, &head_2);
    assert!(
        lineage
            .iter()
            .any(|ev| ev.get("id").and_then(Value::as_str) == Some(head_1.as_str())),
        "expected head_1 '{head_1}' in resumed lineage"
    );
}

#[test]
fn t1_f03_02_resume_from_explicit_events_jsonl_path() {
    let dir = TestDir::new("chat_t1_f03_02");
    let sess = dir.child("sess");

    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .run_with_stdin(b"setup\n/quit\n");
    assert!(out1.success, "run1 failed: {}", out1.stderr);
    let log_path = sess.join("events.jsonl");
    let head_1 = read_head_file(&log_path).expect("head_1");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&log_path)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"check resumed\n/quit\n");

    assert!(out2.success, "run2 failed: {}", out2.stderr);
    let head_2 = read_head_file(&log_path).expect("head_2");
    assert_ne!(head_1, head_2);
    let events = read_events_jsonl(&log_path);
    let lineage = walk_lineage(&events, &head_2);
    assert!(
        lineage
            .iter()
            .any(|ev| ev.get("id").and_then(Value::as_str) == Some(head_1.as_str()))
    );
}

#[test]
fn t1_f03_03_resume_restores_history_and_prefix_hash_stability() {
    let dir = TestDir::new("chat_t1_f03_03");
    let sess = dir.child("sess");

    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .run_with_stdin(b"setup\n/quit\n");
    assert!(out1.success, "run1 failed: {}", out1.stderr);
    let events_after_run1 = read_events_jsonl(&sess.join("events.jsonl"));
    let reqs_run1 = find_payloads(&events_after_run1, "model_request");
    let initial_msg_count = reqs_run1[0]
        .pointer("/payload/message_count")
        .and_then(Value::as_u64)
        .expect("run1 initial message_count");
    let run1_req_len = reqs_run1.len();

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"verify context\n/quit\n");
    assert!(out2.success, "run2 failed: {}", out2.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let reqs_all = find_payloads(&events, "model_request");
    assert!(reqs_all.len() > run1_req_len);
    let run2_first_count = reqs_all[run1_req_len]
        .pointer("/payload/message_count")
        .and_then(Value::as_u64)
        .expect("run2 message_count");
    assert!(
        run2_first_count > initial_msg_count,
        "expected resumed message_count {run2_first_count} > initial {initial_msg_count}"
    );
    assert_prefix_hash_stable(&events);
}

#[test]
fn t1_f03_04_resume_accumulates_stats_across_sessions() {
    let dir = TestDir::new("chat_t1_f03_04");
    let sess = dir.child("sess");

    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .run_with_stdin(b"setup\n/quit\n");
    assert!(out1.success, "run1 failed: {}", out1.stderr);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"continue\n/stats\n/quit\n");
    assert!(out2.success, "run2 failed: {}", out2.stderr);

    let log_path = sess.join("events.jsonl");
    let (_, replay_val) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .args(["--stats", "--json"])
        .run_json();
    let replay_input_tok = replay_val
        .pointer("/stats/usage/input_tokens")
        .and_then(Value::as_u64)
        .expect("replay input_tokens");
    assert!(
        replay_input_tok >= 520,
        "expected cumulative input_tokens >= 520, got {replay_input_tok}"
    );
    assert!(
        out2.stdout.contains(&format!("input={replay_input_tok}")),
        "expected /stats stdout to include input={replay_input_tok}:\n{}",
        out2.stdout
    );
}

#[test]
fn t1_f03_05_resume_preserves_blackboard_state() {
    let dir = TestDir::new("chat_t1_f03_05");
    let sess = dir.child("sess");

    let out1 = chat_plain_cmd(
        &dir,
        &sess,
        "overlay_local_dev.toml",
        &cli_fixture_path("chat_resume_part1.json"),
    )
    .run_with_stdin(b"setup\n/quit\n");
    assert!(out1.success, "run1 failed: {}", out1.stderr);

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--resume")
        .arg(&sess)
        .arg("--mock-script")
        .arg(cli_fixture_path("chat_resume_part2.json"))
        .run_with_stdin(b"/bb read arch/decision\nread restored\n/quit\n");
    assert!(out2.success, "run2 failed: {}", out2.stderr);
    assert!(
        out2.stdout.contains("use-jsonl"),
        "expected /bb read arch/decision to print 'use-jsonl':\n{}",
        out2.stdout
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let bb_reads = tool_results_for(&events, "bb_read");
    assert!(!bb_reads.is_empty());
    assert!(
        bb_reads[0]
            .pointer("/payload/output/content")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains("use-jsonl"))
    );
}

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
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("start task".to_owned()),
            PtyStep::WaitForFile {
                path: dir.child(".turn_started"),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("prioritize module B".to_owned()),
            PtyStep::SleepMs(250),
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
                substr: "Transcript".to_owned(),
                timeout_ms: 8000,
            },
            PtyStep::SendLineCr("start".to_owned()),
            PtyStep::WaitForFile {
                path: dir.child(".turn_started"),
                timeout_ms: 10000,
            },
            PtyStep::SendLineCr("steer_first".to_owned()),
            PtyStep::SleepMs(100),
            PtyStep::SendLineCr("steer_second".to_owned()),
            PtyStep::SleepMs(250),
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
    driver.wait_for_stdout_contains("apply_patch", Duration::from_secs(10));
    driver.send_line("yes");
    driver.wait_for_stdout_contains("Patch deletion complete", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!dir.exists("del_me.txt"), "del_me.txt should be deleted");
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let patch_res = tool_results_for(&events, "apply_patch");
    assert!(!patch_res.is_empty());
    assert_eq!(
        patch_res[0].pointer("/payload/output/is_error").and_then(Value::as_bool),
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
    driver.wait_for_stdout_contains("[error]", Duration::from_secs(10));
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
    driver.wait_for_stdout_contains_from(off, "[error]", Duration::from_secs(10));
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
