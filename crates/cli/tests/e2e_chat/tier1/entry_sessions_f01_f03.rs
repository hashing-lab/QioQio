use super::*;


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
