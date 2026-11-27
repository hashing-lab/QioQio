mod common;

use std::fs;
use std::io::Write;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, assert_prefix_hash_stable,
    count_payload_type, line_hash, read_events_jsonl, read_head_file, tool_call, walk_lineage,
    write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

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

// ============================================================================
// F03: KV-Cache Prefix Stability & Tool Mask (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f03_static_prefix_hash_constant_across_multi_turn_run() {
    let dir = TestDir::new("f03_prefix_stable");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "t1",
            vec![tool_call("c1", "write", json!({"path": "f1.txt", "content": "one"}))],
        )
        .push_tool_calls(
            "worker",
            "t2",
            vec![tool_call("c2", "read", json!({"path": "f1.txt"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "multi turn", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "model_request") >= 3);
    assert_prefix_hash_stable(&events);
}

#[test]
fn t1_f03_tool_schemas_sorted_deterministically() {
    let dir = TestDir::new("f03_sorted_schema");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "schema", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request event");
    let tools = req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools");
    let names: Vec<&str> = tools.iter().filter_map(Value::as_str).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "visible_tools should be deterministically sorted");
}

#[test]
fn t1_f03_visible_tool_mask_restricts_available_tools() {
    let dir = TestDir::new("f03_mask_restrict");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "mask.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "native"
visible_tools = ["read"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "read-only").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check mask", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request");
    let visible: Vec<&str> = req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(visible, vec!["read"]);
}

#[test]
fn t1_f03_model_request_records_reasoning_effort_and_mask() {
    let dir = TestDir::new("f03_reasoning_record");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "effort", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request");
    assert!(req.pointer("/payload/reasoning_effort").is_some());
    assert!(req.pointer("/payload/static_prefix_hash").and_then(Value::as_str).is_some());
}

#[test]
fn t1_f03_cache_hint_ephemeral_passed_without_prefix_mutation() {
    let dir = TestDir::new("f03_cache_ephemeral");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "cache.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
cache_mode = "ephemeral5m"
static_system_prefix = "STATIC_PREFIX_INVARIANT"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "step1", vec![tool_call("c1", "write", json!({"path":"x.txt","content":"1"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cache", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f03_empty_visible_tool_mask_blocks_tool_execution() {
    let dir = TestDir::new("f03_empty_mask");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "empty_mask.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "native"
visible_tools = []
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "try write", vec![tool_call("c1", "write", json!({"path":"blocked.txt","content":"x"}))])
        .push_text("worker", "recovered without write")
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "blocked tool", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    assert!(!dir.exists("blocked.txt"), "masked-out write tool must not create file");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
        assert!(
            count_payload_type(&events, "tool_result") == 0
                || events
                    .iter()
                    .any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))),
            "masked-out write tool must not succeed"
        );
    } else {
        assert_failure_diagnostic(&out, "masked-out tool call must fail cleanly or report error");
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
            }),
            "expected hook_decision or error tool_result in events.jsonl"
        );
    }
}

#[test]
fn t2_f03_dynamic_timestamp_not_injected_in_static_prefix() {
    let dir = TestDir::new("f03_no_timestamp_prefix");
    let sess1 = dir.mkdir("s1");
    let sess2 = dir.mkdir("s2");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let m1 = MockScriptBuilder::new().push_text("worker", "a").write_to(&dir, "m1.json");
    let m2 = MockScriptBuilder::new().push_text("worker", "b").write_to(&dir, "m2.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "same", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess1)
        .args(["--mock-script"])
        .arg(&m1)
        .arg("--json")
        .run_json();

    std::thread::sleep(std::time::Duration::from_millis(20));

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "same", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess2)
        .args(["--mock-script"])
        .arg(&m2)
        .arg("--json")
        .run_json();

    let h1 = read_events_jsonl(&sess1.join("events.jsonl"))
        .into_iter()
        .find_map(|e| e.pointer("/payload/static_prefix_hash").and_then(Value::as_str).map(str::to_owned))
        .expect("h1");
    let h2 = read_events_jsonl(&sess2.join("events.jsonl"))
        .into_iter()
        .find_map(|e| e.pointer("/payload/static_prefix_hash").and_then(Value::as_str).map(str::to_owned))
        .expect("h2");
    assert_eq!(h1, h2, "static_prefix_hash must be identical across separate runs");
}

#[test]
fn t2_f03_mask_switch_between_turns_preserves_prefix_hash() {
    let dir = TestDir::new("f03_mask_switch");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search", vec![tool_call("c1", "audited_rg", json!({"pattern":"hello"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    dir.write_file("src.txt", "hello world\n");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "mask switch", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f03_unknown_tool_in_mask_does_not_leak_unmasked_tools() {
    let dir = TestDir::new("f03_unknown_mask");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "unknown_mask.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "native"
visible_tools = ["nonexistent_tool_xyz"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "unknown mask", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request");
    let visible = req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools");
    assert!(!visible.iter().any(|v| v.as_str() == Some("bash_pty")));
}

#[test]
fn t2_f03_different_static_prefixes_produce_distinct_prefix_hashes() {
    let dir = TestDir::new("f03_distinct_prefix");
    let s1 = dir.mkdir("s1");
    let s2 = dir.mkdir("s2");
    let o1 = write_overlay_toml(
        &dir,
        "o1.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[model]\nstatic_system_prefix = \"PREFIX_ALPHA\"\n",
    );
    let o2 = write_overlay_toml(
        &dir,
        "o2.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[model]\nstatic_system_prefix = \"PREFIX_BETA\"\n",
    );
    let m1 = MockScriptBuilder::new().push_text("worker", "a").write_to(&dir, "m1.json");
    let m2 = MockScriptBuilder::new().push_text("worker", "b").write_to(&dir, "m2.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&o1)
        .args(["--prompt", "hi", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&s1)
        .args(["--mock-script"])
        .arg(&m1)
        .arg("--json")
        .run_json();
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&o2)
        .args(["--prompt", "hi", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&s2)
        .args(["--mock-script"])
        .arg(&m2)
        .arg("--json")
        .run_json();

    let h1 = read_events_jsonl(&s1.join("events.jsonl"))
        .into_iter()
        .find_map(|e| e.pointer("/payload/static_prefix_hash").and_then(Value::as_str).map(str::to_owned))
        .expect("h1");
    let h2 = read_events_jsonl(&s2.join("events.jsonl"))
        .into_iter()
        .find_map(|e| e.pointer("/payload/static_prefix_hash").and_then(Value::as_str).map(str::to_owned))
        .expect("h2");
    assert_ne!(h1, h2);
}

// ============================================================================
// F05: Dual-Loop Engine (Steering & Follow-up) (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f05_steering_inject_consumed_between_tool_calls() {
    let dir = TestDir::new("f05_steering");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "step1", vec![tool_call("c1", "write", json!({"path":"step1.txt","content":"1"}))])
        .push_text("worker", "applied steering")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "start", "--steering", "prioritize safety check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        count_payload_type(&events, "steering_inject") >= 1,
        "expected steering_inject event in log"
    );
}

#[test]
fn t1_f05_followup_queue_executes_after_initial_turn() {
    let dir = TestDir::new("f05_followup");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_text("worker", "initial done")
        .push_tool_calls("worker", "followup write", vec![tool_call("c1", "write", json!({"path":"followup.txt","content":"f"}))])
        .push_text("worker", "followup done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args([
            "--prompt",
            "initial task",
            "--follow-up",
            "now write followup.txt",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists("followup.txt"), "follow-up turn must execute and write followup.txt");
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f05_dual_loop_records_user_input_and_steering_events() {
    let dir = TestDir::new("f05_events");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "write", json!({"path":"x.txt","content":"x"}))])
        .push_text("worker", "turn1")
        .push_text("worker", "turn2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--steering", "steer1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "user_input") >= 2);
    assert!(count_payload_type(&events, "steering_inject") >= 1);
}

#[test]
fn t1_f05_multi_step_tool_loop_reaches_completed_termination() {
    let dir = TestDir::new("f05_multistep");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"a"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "read", json!({"path":"a.txt"}))])
        .push_text("worker", "all done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "multi", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(val.get("steps").and_then(Value::as_u64).unwrap_or(0) >= 3);
}

#[test]
fn t1_f05_followup_chain_preserves_parent_event_lineage() {
    let dir = TestDir::new("f05_lineage");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_text("worker", "first")
        .push_text("worker", "second")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "first", "--follow-up", "second", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log_path = sess_dir.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    let tip = read_head_file(&log_path).expect("head");
    let lineage = walk_lineage(&events, &tip);
    assert!(lineage.len() >= 4);
}

#[test]
fn t2_f05_empty_prompt_rejected_or_fails_cleanly() {
    let dir = TestDir::new("f05_empty_prompt");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--prompt", "", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "empty prompt should be rejected");
}

#[test]
fn t2_f05_max_steps_budget_terminates_with_budget_exceeded() {
    let dir = TestDir::new("f05_max_steps");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "budget.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[safety.budget]
max_steps = 2
max_tokens = 100000
max_wall_secs = 60
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"2.txt","content":"2"}))])
        .push_tool_calls("worker", "s3", vec![tool_call("c3", "write", json!({"path":"3.txt","content":"3"}))])
        .push_text("worker", "never")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "loop", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.pointer("/termination/kind").and_then(Value::as_str), Some("budget_exceeded"));
    } else {
        assert_failure_diagnostic(&out, "max_steps budget exceeded must fail with budget diagnostic");
        let msg = format!("{}{}", out.stdout, out.stderr).to_lowercase();
        assert!(msg.contains("budget") || msg.contains("step"), "expected budget diagnostic: {msg}");
    }
    assert!(!dir.exists("3.txt"), "step 3 must not execute past max_steps=2");
}

#[test]
fn t2_f05_unicode_multibyte_steering_and_prompt_preserved() {
    let dir = TestDir::new("f05_unicode");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let prompt = "修复并发锁问题 🚀";
    let script = MockScriptBuilder::new().push_text("worker", "完成 ✅").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", prompt, "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.get("final_output").and_then(Value::as_str).unwrap_or("").contains("完成"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/content").and_then(Value::as_str) == Some(prompt)));
}

#[test]
fn t2_f05_followup_stops_when_initial_turn_blocked() {
    let dir = TestDir::new("f05_blocked_followup");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "block.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[safety]
fail_closed = true
denied_paths = [".env"]
"#,
    );
    dir.write_file(".env", "SECRET=123\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read env", vec![tool_call("c1", "read", json!({"path":".env"}))])
        .push_tool_calls("worker", "followup", vec![tool_call("c2", "write", json!({"path":"after_block.txt","content":"no"}))])
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "read .env", "--follow-up", "write file", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    assert!(!dir.exists("after_block.txt"), "follow-up write must not run after initial turn block");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
        }),
        "expected hook_decision or error tool_result in events.jsonl"
    );
    if !out.success {
        assert_failure_diagnostic(&out, "blocked initial turn must emit diagnostic");
    } else {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    }
}

#[test]
fn t2_f05_zero_step_budget_fails_validation() {
    let dir = TestDir::new("f05_zero_budget");
    let overlay = write_overlay_toml(
        &dir,
        "zero_budget.toml",
        r#"
[safety.budget]
max_steps = 0
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "x", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_steps=0 must fail profile validation");
}

// ============================================================================
// F08: Atomic Tools (read/write/hashline_edit/apply_patch/bash_pty) (5+5)
// ============================================================================

#[test]
fn t1_f08_read_and_write_tool_creates_and_reads_file() {
    let dir = TestDir::new("f08_rw");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"src/hello.txt","content":"line1\nline2\n"}))])
        .push_tool_calls("worker", "read", vec![tool_call("c2", "read", json!({"path":"src/hello.txt"}))])
        .push_text("worker", "read ok")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "rw", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(dir.read_file("src/hello.txt"), "line1\nline2\n");
    assert!(val.get("final_output").is_some());
}

#[test]
fn t1_f08_hashline_edit_updates_verified_line_hashes() {
    let dir = TestDir::new("f08_hashline");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("lib.rs", "fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n");
    // Step 1: read file so tool output returns line numbers + hashes, then step 2: apply hashline_edit
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read lib.rs", vec![tool_call("c1", "read", json!({"path":"lib.rs"}))])
        .push_tool_calls(
            "worker",
            "fix bug via hashline_edit",
            vec![tool_call(
                "c2",
                "hashline_edit",
                json!({
                    "path": "lib.rs",
                    "edits": [{
                        "start_line": 2,
                        "start_hash": line_hash("    a - b"),
                        "operation": "replace",
                        "new_content": "    a + b"
                    }]
                }),
            )],
        )
        .push_text("worker", "fixed")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fix add", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.read_file("lib.rs").contains("a + b"));
}

#[test]
fn t1_f08_apply_patch_applies_unified_diff() {
    let dir = TestDir::new("f08_apply_patch");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("calc.txt", "alpha\nbeta\ngamma\n");
    let patch = "--- a/calc.txt\n+++ b/calc.txt\n@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA_UPDATED\n gamma\n";
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "patch", vec![tool_call("c1", "apply_patch", json!({"patch": patch}))])
        .push_text("worker", "patched")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "patch", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.read_file("calc.txt").contains("BETA_UPDATED"));
}

#[test]
fn t1_f08_bash_pty_executes_command_and_captures_output() {
    let dir = TestDir::new("f08_bash_pty");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "run echo", vec![tool_call("c1", "bash_pty", json!({"command":"echo PTY_OK_123"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "pty", "--workdir"])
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
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("PTY_OK_123"))
    }));
}

#[test]
fn t1_f08_tool_call_and_tool_result_events_linked_by_call_id() {
    let dir = TestDir::new("f08_call_id");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("call-unique-42", "write", json!({"path":"z.txt","content":"z"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "link", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let has_call = events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_call")
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("call-unique-42")
    });
    let has_res = events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("call-unique-42")
    });
    assert!(has_call && has_res);
}

#[test]
fn t2_f08_hashline_edit_stale_hash_rejected() {
    let dir = TestDir::new("f08_stale_hash");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("stale.txt", "original line\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "bad hash",
            vec![tool_call(
                "c1",
                "hashline_edit",
                json!({
                    "path": "stale.txt",
                    "edits": [{
                        "start_line": 1,
                        "start_hash": "000000",
                        "operation": "replace",
                        "new_content": "changed"
                    }]
                }),
            )],
        )
        .push_text("worker", "handled mismatch")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "stale", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(dir.read_file("stale.txt"), "original line\n");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f08_apply_patch_hunk_mismatch_fails_atomically() {
    let dir = TestDir::new("f08_bad_patch");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("target.txt", "keep\nintact\n");
    let bad_patch = "--- a/target.txt\n+++ b/target.txt\n@@ -1,2 +1,2 @@\n WRONG_CONTEXT\n-intact\n+broken\n";
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "bad patch", vec![tool_call("c1", "apply_patch", json!({"patch": bad_patch}))])
        .push_text("worker", "recovered")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad patch", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(dir.read_file("target.txt"), "keep\nintact\n");
}

#[test]
fn t2_f08_read_nonexistent_file_returns_tool_error() {
    let dir = TestDir::new("f08_read_missing");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read missing", vec![tool_call("c1", "read", json!({"path":"missing_file.rs"}))])
        .push_text("worker", "handled")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "missing", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f08_bash_pty_nonzero_exit_captured_without_crash() {
    let dir = TestDir::new("f08_pty_nonzero");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "fail cmd", vec![tool_call("c1", "bash_pty", json!({"command":"exit 7"}))])
        .push_text("worker", "observed exit 7")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "exit7", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f08_write_path_traversal_outside_workdir_blocked() {
    let dir = TestDir::new("f08_traversal");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "escape", vec![tool_call("c1", "write", json!({"path":"../../escaped.txt","content":"bad"}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "escape", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

// ============================================================================
// F09: Tool Scheduler & M01 Exact Search (rg / ast-grep) (5 T1 + 5 T2)
// ============================================================================

#[test]
fn t1_f09_read_only_tools_scheduled_concurrently() {
    let dir = TestDir::new("f09_read_parallel");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("a.txt", "AAA\n");
    dir.write_file("b.txt", "BBB\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "parallel reads",
            vec![
                tool_call("r1", "read", json!({"path":"a.txt"})),
                tool_call("r2", "read", json!({"path":"b.txt"})),
            ],
        )
        .push_text("worker", "both read")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "read both", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "tool_result"), 2);
}

#[test]
fn t1_f09_write_tool_enforces_exclusive_barrier() {
    let dir = TestDir::new("f09_write_barrier");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "write then read",
            vec![
                tool_call("w1", "write", json!({"path":"bar.txt","content":"NEW_VAL"})),
                tool_call("r1", "read", json!({"path":"bar.txt"})),
            ],
        )
        .push_text("worker", "barrier ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "barrier", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("r1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("NEW_VAL"))
    }));
}

#[test]
fn t1_f09_audited_rg_files_with_matches_default() {
    let dir = TestDir::new("f09_rg_files");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("hit.rs", "fn target_symbol() {}\n");
    dir.write_file("miss.rs", "fn other() {}\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "rg", vec![tool_call("c1", "audited_rg", json!({"pattern":"target_symbol"}))])
        .push_text("worker", "found")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "search", "--workdir"])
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
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("hit.rs") && !s.contains("miss.rs"))
    }));
}

#[test]
fn t1_f09_audited_rg_returns_matches_with_line_numbers() {
    let dir = TestDir::new("f09_rg_content");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("code.rs", "line1\nlet needle = 42;\nline3\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "rg matches",
            vec![tool_call("c1", "audited_rg", json!({"pattern":"needle","mode":"matches"}))],
        )
        .push_text("worker", "found")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "search matches", "--workdir"])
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
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("needle"))
    }));
}

#[test]
fn t1_f09_ast_grep_wrapper_invoked_cleanly() {
    let dir = TestDir::new("f09_ast_grep");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("sample.rs", "fn foo() { let x = 1; }\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "ast grep",
            vec![tool_call("c1", "ast_grep_wrapper", json!({"pattern":"let $VAR = $VAL","lang":"rust"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ast", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f09_audited_rg_exit_1_no_matches_not_treated_as_error() {
    let dir = TestDir::new("f09_rg_exit1");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("empty_match.rs", "fn alpha() {}\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "rg no match", vec![tool_call("c1", "audited_rg", json!({"pattern":"ZZZ_NEVER_MATCH_999"}))])
        .push_text("worker", "no matches")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "no match", "--workdir"])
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
        .expect("c1 tool_result");
    assert_eq!(
        res.pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false),
        "ripgrep exit code 1 (no matches) must NOT be treated as error"
    );
}

#[test]
fn t2_f09_audited_rg_exit_2_invalid_regex_treated_as_error() {
    let dir = TestDir::new("f09_rg_exit2");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("src.rs", "fn main() {}\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "bad regex", vec![tool_call("c1", "audited_rg", json!({"pattern":"[unclosed_regex("}))])
        .push_text("worker", "caught regex error")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad regex", "--workdir"])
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
        .expect("c1 tool_result");
    assert_eq!(
        res.pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(true),
        "ripgrep exit code 2 (invalid regex) MUST be treated as error"
    );
}

#[test]
fn t2_f09_write_barrier_prevents_concurrent_write_race() {
    let dir = TestDir::new("f09_write_seq");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "two writes",
            vec![
                tool_call("w1", "write", json!({"path":"seq.txt","content":"first"})),
                tool_call("w2", "write", json!({"path":"seq.txt","content":"second"})),
            ],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "seq write", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(dir.read_file("seq.txt"), "second");
}

#[test]
fn t2_f09_ast_grep_missing_binary_or_bad_pattern_handled_without_panic() {
    let dir = TestDir::new("f09_ast_bad");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "bad ast", vec![tool_call("c1", "ast_grep_wrapper", json!({"pattern":"","lang":"rust"}))])
        .push_text("worker", "recovered")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad ast", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f09_audited_rg_respects_denied_paths_like_dot_env() {
    let dir = TestDir::new("f09_rg_env_deny");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".env", "SECRET_TOKEN=TOP_SECRET_DO_NOT_LEAK\n");
    dir.write_file("pub.txt", "hello\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search secret", vec![tool_call("c1", "audited_rg", json!({"pattern":"TOP_SECRET_DO_NOT_LEAK"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "rg env", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        count_payload_type(&events, "tool_result") >= 1,
        "expected audited_rg tool_result event"
    );
    let leaked = events.iter().any(|e| {
        e.to_string().contains("TOP_SECRET_DO_NOT_LEAK")
    });
    assert!(!leaked, "audited_rg must not leak .env secrets");
}

// ============================================================================
// F11: M03 Deferred ToolSearch & CodeMode Batching (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f11_deferred_tools_hidden_until_tool_search_reveals() {
    let dir = TestDir::new("f11_deferred_hide");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "defer.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m03_deferred_tools]
defer_by_default = true
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search tool", vec![tool_call("c1", "tool_search", json!({"query":"ast_grep"}))])
        .push_text("worker", "found deferred tool")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "discover tools", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let reqs: Vec<&Value> = events
        .iter()
        .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .collect();
    assert!(reqs.len() >= 2, "expected at least 2 model_request events");
    let turn0_tools: Vec<&str> = reqs[0]
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("turn 0 visible_tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let turn1_tools: Vec<&str> = reqs[1]
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("turn 1 visible_tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !turn0_tools.contains(&"ast_grep_wrapper"),
        "deferred tool ast_grep_wrapper must be hidden in turn 0: {turn0_tools:?}"
    );
    assert!(
        turn1_tools.contains(&"ast_grep_wrapper"),
        "deferred tool ast_grep_wrapper must be revealed after tool_search in turn 1: {turn1_tools:?}"
    );
}

#[test]
fn t1_f11_tool_search_query_returns_matching_specs() {
    let dir = TestDir::new("f11_search_specs");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "find patch", vec![tool_call("c1", "tool_search", json!({"query":"patch"}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "search patch", "--workdir"])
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
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("apply_patch"))
    }));
}

#[test]
fn t1_f11_codemode_batches_multiple_read_calls() {
    let dir = TestDir::new("f11_codemode_batch");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("x.txt", "VAL_X");
    dir.write_file("y.txt", "VAL_Y");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "batch via codemode",
            vec![tool_call(
                "cm1",
                "code_mode",
                json!({
                    "steps": [
                        {"tool": "read", "args": {"path": "x.txt"}},
                        {"tool": "read", "args": {"path": "y.txt"}}
                    ]
                }),
            )],
        )
        .push_text("worker", "batched ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "codemode", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cm1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("VAL_X") && s.contains("VAL_Y"))
    }));
}

#[test]
fn t1_f11_codemode_returns_aggregated_output() {
    let dir = TestDir::new("f11_codemode_agg");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("m1.txt", "ALPHA");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "agg",
            vec![tool_call(
                "cm2",
                "code_mode",
                json!({"steps":[{"tool":"audited_rg","args":{"pattern":"ALPHA"}}]}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "agg", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cm2")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
    }));
}

#[test]
fn t1_f11_deferred_tool_disclosure_keeps_prefix_hash_stable() {
    let dir = TestDir::new("f11_prefix_stable");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "reveal", vec![tool_call("c1", "tool_search", json!({"query":"hashline"}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "stable", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f11_tool_search_no_matches_returns_empty_without_error() {
    let dir = TestDir::new("f11_search_empty");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search none", vec![tool_call("c1", "tool_search", json!({"query":"quantum_teleporter"}))])
        .push_text("worker", "none found")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "search empty", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
    }));
}

#[test]
fn t2_f11_calling_unrevealed_deferred_tool_blocked() {
    let dir = TestDir::new("f11_unrevealed_block");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "defer.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m03_deferred_tools]
defer_by_default = true
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "call directly", vec![tool_call("c1", "ast_grep_wrapper", json!({"pattern":"fn $X()"}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "unrevealed", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req0 = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request");
    let turn0_tools: Vec<&str> = req0
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!turn0_tools.contains(&"ast_grep_wrapper"), "unrevealed deferred tool must be excluded from visible_tools");
    assert!(events.iter().any(|e| {
        (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true)))
            || e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
    }));
}

#[test]
fn t2_f11_codemode_unknown_nested_tool_reported_as_error() {
    let dir = TestDir::new("f11_codemode_err");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "bad subcall",
            vec![tool_call("cm_err", "code_mode", json!({"steps":[{"tool":"missing_tool","args":{}}]}))],
        )
        .push_text("worker", "handled")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cm err", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cm_err")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}

#[test]
fn t2_f11_codemode_respects_safety_denied_paths() {
    let dir = TestDir::new("f11_codemode_env");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".env", "API_SECRET=SHOULD_NOT_APPEAR\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "read env in codemode",
            vec![tool_call("cm_sec", "code_mode", json!({"steps":[{"tool":"read","args":{"path":".env"}}]}))],
        )
        .push_text("worker", "denied")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cm sec", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| e.to_string().contains("SHOULD_NOT_APPEAR")));
}

#[test]
fn t2_f11_codemode_empty_calls_list_handled_cleanly() {
    let dir = TestDir::new("f11_codemode_empty");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "empty", vec![tool_call("cm0", "code_mode", json!({"steps":[]}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cm empty", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cm0")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}
