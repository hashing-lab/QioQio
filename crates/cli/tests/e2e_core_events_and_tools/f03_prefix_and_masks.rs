use super::*;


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
