use super::*;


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
