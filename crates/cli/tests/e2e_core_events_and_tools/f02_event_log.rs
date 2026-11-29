use super::*;


// ============================================================================
// F02: Tree Event Sourcing, replay & tree Rollback (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f02_run_persists_events_jsonl_and_head() {
    let dir = TestDir::new("f02_persist");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_text("worker", "hello event log")
        .write_to(&dir, "mock.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "hello", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    assert!(log_path.exists(), "events.jsonl must be created");
    let events = read_events_jsonl(&log_path);
    assert!(count_payload_type(&events, "user_input") >= 1);
    assert!(count_payload_type(&events, "model_request") >= 1);
    assert!(count_payload_type(&events, "model_response") >= 1);

    let head = read_head_file(&log_path).expect(".head sidecar must record head event id");
    assert_eq!(val.get("head_event_id").and_then(Value::as_str), Some(head.as_str()));
}

#[test]
fn t1_f02_replay_reconstructs_session_lineage() {
    let dir = TestDir::new("f02_replay");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "write note",
            vec![tool_call("c1", "write", json!({"path": "note.txt", "content": "v1"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "write note", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    let (_, replay) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run_json();
    let replayed_events = replay.get("events").and_then(Value::as_array).expect("replay events");
    assert!(replayed_events.len() >= 4);
}

#[test]
fn t1_f02_tree_rollback_updates_head_without_mutating_log() {
    let dir = TestDir::new("f02_rollback");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "step 1",
            vec![tool_call("c1", "write", json!({"path": "a.txt", "content": "1"}))],
        )
        .push_text("worker", "step 2")
        .write_to(&dir, "mock.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "two steps", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    let before_bytes = fs::read(&log_path).expect("read events before rollback");
    let events = read_events_jsonl(&log_path);
    let target_id = events[1]["id"].as_str().expect("second event id").to_owned();

    let (_, tree_val) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", &target_id, "--json"])
        .run_json();
    assert_eq!(tree_val.get("head").and_then(Value::as_str), Some(target_id.as_str()));
    assert_eq!(read_head_file(&log_path).as_deref(), Some(target_id.as_str()));
    assert_eq!(fs::read(&log_path).expect("read events after rollback"), before_bytes);
}

#[test]
fn t1_f02_tree_fork_creates_new_branch_from_earlier_parent() {
    let dir = TestDir::new("f02_fork");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script1 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "branch a",
            vec![tool_call("c1", "write", json!({"path": "a.txt", "content": "a"}))],
        )
        .push_text("worker", "branch a done")
        .write_to(&dir, "m1.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "branch a", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script1)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    let initial_events = read_events_jsonl(&log_path);
    let root_id = initial_events[0]["id"].as_str().expect("root event id").to_owned();
    let old_tip = read_head_file(&log_path).expect("old head");

    HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", &root_id, "--json"])
        .run_json();

    let script2 = MockScriptBuilder::new()
        .push_text("worker", "branch b done")
        .write_to(&dir, "m2.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "branch b", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script2)
        .arg("--json")
        .run_json();

    let new_events = read_events_jsonl(&log_path);
    let new_tip = read_head_file(&log_path).expect("new head");
    assert_ne!(old_tip, new_tip);
    let lineage = walk_lineage(&new_events, &new_tip);
    assert!(lineage.iter().all(|e| e["id"].as_str() != Some(old_tip.as_str())));
}

#[test]
fn t1_f02_events_include_timestamp_agent_and_executor_kind() {
    let dir = TestDir::new("f02_envelope_fields");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fields", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    for ev in &events {
        assert!(ev.get("id").and_then(Value::as_str).is_some());
        assert!(ev.get("timestamp").and_then(Value::as_str).is_some());
        assert!(ev.get("agent_id").and_then(Value::as_str).is_some());
        assert!(ev.pointer("/executor_kind/kind").is_some());
    }
}

#[test]
fn t2_f02_replay_truncated_trailing_line_recovers() {
    let dir = TestDir::new("f02_trunc_tail");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ok", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&log_path).expect("open log");
    // Trailing incomplete JSON without newline simulates mid-write crash.
    f.write_all(b"{\"id\":\"partial-crash").expect("append partial");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run_json();
    assert!(!val.get("events").and_then(Value::as_array).expect("events").is_empty());
}

#[test]
fn t2_f02_replay_corrupt_middle_line_fails_closed() {
    let dir = TestDir::new("f02_corrupt_mid");
    let log_path = dir.write_file(
        "corrupt.jsonl",
        "{\"id\":\"e1\"}\n{not-valid-json}\n{\"id\":\"e3\"}\n",
    );
    let out = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run();
    assert_failure_diagnostic(&out, "corrupt middle JSONL line must fail closed");
}

#[test]
fn t2_f02_tree_rollback_unknown_event_id_fails() {
    let dir = TestDir::new("f02_bad_rollback");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ok", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let out = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(sess_dir.join("events.jsonl"))
        .args(["--rollback", "nonexistent-event-id", "--json"])
        .run();
    assert_failure_diagnostic(&out, "rolling back to unknown event id must fail");
}

#[test]
fn t2_f02_replay_missing_parent_id_fails_closed() {
    let dir = TestDir::new("f02_dangling_parent");
    let log_path = dir.write_file(
        "dangling.jsonl",
        r#"{"id":"e1","parent_id":"missing-parent","timestamp":"2026-01-01T00:00:00Z","agent_id":"a1","executor_kind":{"kind":"native"},"payload":{"type":"user_input","content":"hi","metadata":{}}}"#,
    );
    let out = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run();
    assert_failure_diagnostic(&out, "dangling parent_id must fail closed");
}

#[test]
fn t2_f02_replay_missing_log_fails_cleanly() {
    let dir = TestDir::new("f02_missing_log");
    let out = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(dir.child("does_not_exist.jsonl"))
        .arg("--json")
        .run();
    assert_failure_diagnostic(&out, "missing log file must fail cleanly");
}
