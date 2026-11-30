use super::*;


// ============================================================================
// F06: MockLlmProvider, Failover Pool & M09 Router (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f06_mock_llm_provider_drives_offline_run_with_usage() {
    let dir = TestDir::new("f06_usage");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_usage_text("worker", "mock-claude", "done", Some("thought"), (100, 50, 25))
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "usage", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0) >= 100);
    assert!(val.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0) >= 50);
}

#[test]
fn t1_f06_failover_pool_recovers_from_transient_429_to_fallback() {
    let dir = TestDir::new("f06_failover_429");
    let overlay = write_overlay_toml(
        &dir,
        "failover.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["mock-fallback-1"]

[model.failover]
cooldown_secs = 30
max_retries = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "rate limited primary")
        .push_text("worker", "recovered on fallback")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "failover", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.get("final_output").and_then(Value::as_str).unwrap_or("").contains("fallback"));
}

#[test]
fn t1_f06_failover_pool_recovers_from_transient_503() {
    let dir = TestDir::new("f06_failover_503");
    let overlay = write_overlay_toml(
        &dir,
        "failover503.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["mock-fallback-1"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 503, "upstream down")
        .push_text("worker", "healthy fallback")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "503", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f06_reasoning_sandwich_maps_high_medium_high_efforts() {
    let dir = TestDir::new("f06_sandwich");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "sandwich.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[model.reasoning_sandwich]
enabled = true
planning = "high"
execution = "low"
verification = "high"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("planner", "plan", vec![tool_call("c1", "write", json!({"path":"p.txt","content":"1"}))])
        .push_text("planner", "plan complete")
        .push_text("worker", "exec")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sandwich", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let efforts: Vec<&str> = events
        .iter()
        .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .filter_map(|e| e.pointer("/payload/reasoning_effort").and_then(Value::as_str))
        .collect();
    assert!(!efforts.is_empty(), "expected model_request events with reasoning_effort");
    assert!(
        efforts.contains(&"high") && efforts.contains(&"low"),
        "expected ReasoningSandwich to map high (plan) and low (exec) efforts, got: {efforts:?}"
    );
}

#[test]
fn t1_f06_heterogeneous_role_model_routing() {
    let dir = TestDir::new("f06_hetero");
    let overlay = write_overlay_toml(
        &dir,
        "hetero.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.planner]
executor = "native"
model = "claude-sonnet-4-5"
reasoning_effort = "high"

[roles.worker]
executor = "native"
model = "deepseek-reasoner"
reasoning_effort = "medium"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "routed").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "route", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f06_mock_queue_exhausted_fails_cleanly() {
    let dir = TestDir::new("f06_exhausted");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "needs next turn", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"a"}))])
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "exhaust", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "exhausted MockLlmProvider queue must fail cleanly");
}

#[test]
fn t2_f06_permanent_error_does_not_retry_indefinitely() {
    let dir = TestDir::new("f06_perm_err");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_permanent_error("worker", "invalid model schema")
        .push_text("worker", "should not reach")
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "perm err", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "permanent model error must fail cleanly");
}

#[test]
fn t2_f06_all_fallbacks_cooled_down_fails_closed() {
    let dir = TestDir::new("f06_all_down");
    let overlay = write_overlay_toml(
        &dir,
        "all_down.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["fallback-1"]

[model.failover]
cooldown_secs = 60
max_retries = 1
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "p1 down")
        .push_transient_error("worker", 503, "p2 down")
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "all down", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "all fallbacks cooled down must fail closed");
}

#[test]
fn t2_f06_invalid_temperature_rejected_by_profile() {
    let dir = TestDir::new("f06_bad_temp");
    let overlay = write_overlay_toml(&dir, "bad_temp.toml", "[model]\ntemperature = 3.5\n");
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "temp", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "invalid temperature > 2.0 must fail validation");
}

#[test]
fn t2_f06_malformed_mock_script_json_fails_closed() {
    let dir = TestDir::new("f06_bad_script");
    let bad = dir.write_file("bad_mock.json", "{not json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--prompt", "bad", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&bad)
        .run();
    assert_failure_diagnostic(&out, "malformed mock script JSON must fail closed");
}
