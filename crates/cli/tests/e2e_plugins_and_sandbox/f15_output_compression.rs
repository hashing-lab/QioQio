use super::*;


// ============================================================================
// F15: M05 Context Hygiene (L1 Spill, L2 Pinned Compact, L3 Reset) (5 + 5)
// ============================================================================

#[test]
fn t1_f15_l1_oversized_tool_output_spills_to_file_with_pointer() {
    let dir = TestDir::new("f15_l1_spill");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let big_content = "BIG_LOG_LINE_0123456789\n".repeat(1500);
    dir.write_file("huge.log", &big_content);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read huge", vec![tool_call("c1", "read", json!({"path":"huge.log","limit":2000}))])
        .push_text("worker", "processed spill")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "spill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/output/offloaded_path").and_then(Value::as_str).is_some()
    }));
}

#[test]
fn t1_f15_l2_compaction_emits_checkpoint_event() {
    let dir = TestDir::new("f15_l2_compact");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "compact.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "step 1", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"1"}))])
        .push_tool_calls("worker", "step 2", vec![tool_call("c2", "write", json!({"path":"b.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "turn 1", None, (60, 20, 0))
        .push_text("worker", "after compact")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "compact", "--follow-up", "after compact", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t1_f15_l2_pinned_constraints_preserved_verbatim_in_compaction() {
    let dir = TestDir::new("f15_pinned");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "pinned.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[safety]
pinned_constraints = ["NEVER_READ_DOT_ENV_VERBATIM_RULE"]

[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"p1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"p2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "step 1", None, (50, 20, 0))
        .push_text("worker", "step 2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "t1", "--follow-up", "t2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let ckpt = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("compaction_checkpoint"))
        .expect("compaction_checkpoint");
    assert!(ckpt.pointer("/payload/pinned_constraints_hash").and_then(Value::as_str).is_some());
}

#[test]
fn t1_f15_l3_state_reset_and_tree_rollback_preserves_history() {
    let dir = TestDir::new("f15_l3_reset");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "w", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"1"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "reset", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log = sess_dir.join("events.jsonl");
    let events = read_events_jsonl(&log);
    let first_id = events[0]["id"].as_str().expect("first id");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log)
        .args(["--rollback", first_id, "--json"])
        .run_json();
    assert_eq!(val.get("head").and_then(Value::as_str), Some(first_id));
}

#[test]
fn t1_f15_l1_small_output_kept_inline_without_spill() {
    let dir = TestDir::new("f15_small_inline");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("small.txt", "tiny\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"small.txt"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "small", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let res = events
        .iter()
        .find(|e| e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result"))
        .expect("tool_result");
    assert!(res.pointer("/payload/output/offloaded_path").is_none_or(Value::is_null));
}

#[test]
fn t2_f15_spilled_file_exists_and_contains_full_payload() {
    let dir = TestDir::new("f15_spill_file_check");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let marker = "UNIQUE_END_MARKER_998877";
    let mut big = "CHUNK\n".repeat(1900);
    big.push_str(marker);
    dir.write_file("huge2.log", &big);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"huge2.log","limit":2000}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "spill check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let spill_path = events
        .iter()
        .find_map(|e| e.pointer("/payload/output/offloaded_path").and_then(Value::as_str))
        .expect("offloaded_path");
    let spilled = fs::read_to_string(spill_path).expect("read spilled output file");
    assert!(spilled.contains(marker));
}

#[test]
fn t2_f15_compaction_does_not_mutate_static_prefix_hash() {
    let dir = TestDir::new("f15_compact_prefix");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "c_prefix.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[plugins.config.m05_context_hygiene]\ncompaction_message_threshold = 3\ncompaction_keep_recent = 1\ncompaction_target_tokens = 256\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "1", None, (40, 10, 0))
        .push_text("worker", "2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
    common::assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f15_compaction_with_empty_pinned_constraints_succeeds() {
    let dir = TestDir::new("f15_empty_pinned");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "ep.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[safety]\npinned_constraints = []\n[plugins.config.m05_context_hygiene]\ncompaction_message_threshold = 3\ncompaction_keep_recent = 1\ncompaction_target_tokens = 256\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"e1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"e2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "1", None, (30, 10, 0))
        .push_text("worker", "2")
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t2_f15_l1_spill_preserves_non_empty_summary_in_event() {
    let dir = TestDir::new("f15_summary");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("big3.log", &"LINE\n".repeat(1500));
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"big3.log","limit":2000}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "summary", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let res = events
        .iter()
        .find(|e| e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result"))
        .expect("res");
    assert!(res.pointer("/payload/output/offloaded_path").is_some());
    let content = res.pointer("/payload/output/content").and_then(Value::as_str).unwrap_or("");
    assert!(!content.is_empty());
}

#[test]
fn t2_f15_tree_rollback_clears_or_reprojects_context_cleanly() {
    let dir = TestDir::new("f15_reproject");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "one").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "one", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    let log = sess_dir.join("events.jsonl");
    let evs = read_events_jsonl(&log);
    let root = evs[0]["id"].as_str().expect("root");
    let (_, replayed) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log)
        .args(["--head", root, "--json"])
        .run_json();
    assert_eq!(replayed.get("events").and_then(Value::as_array).map(Vec::len), Some(1));
}
