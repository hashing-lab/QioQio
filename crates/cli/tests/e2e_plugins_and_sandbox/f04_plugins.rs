use super::*;


// ============================================================================
// F04: 6-Stage Onion Plugin Kernel & Durability (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f04_plugins_fire_onion_hooks_during_run() {
    let dir = TestDir::new("f04_hooks");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"a"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "hooks", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.is_empty());
}

#[test]
fn t1_f04_disable_scaffolds_excludes_m12_without_breaking_substrate() {
    let dir = TestDir::new("f04_no_scaffolds");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"ok.txt","content":"ok"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "run", "--profile", "software-dev", "--profile-overlay",
        ])
        .arg(&overlay)
        .args([
            "--disable-scaffolds", "--prompt", "run without scaffolds", "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists("ok.txt"));
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| {
        e.pointer("/payload/plugin_id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")
    }));
}

#[test]
fn t1_f04_plugin_subset_assembly_via_profile_overlay() {
    let dir = TestDir::new("f04_subset");
    let overlay = write_overlay_toml(
        &dir,
        "subset.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
enabled = ["m04_state_blackboard", "m10_safety_guard"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "subset ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "subset", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f04_on_stop_retry_reenters_loop_when_verifier_fails() {
    let dir = TestDir::new("f04_stop_retry");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
max_stop_retries = 2

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 2
stop_verify_commands = ["test -f verified.flag"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "first attempt misses flag")
        .push_tool_calls(
            "worker",
            "self heal",
            vec![tool_call("c1", "write", json!({"path":"verified.flag","content":"ok"}))],
        )
        .push_text("worker", "second attempt passes")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "heal", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists("verified.flag"));
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f04_m12_scaffold_plugin_active_by_default_unless_disabled() {
    let dir = TestDir::new("f04_m12_default");
    let (_, agents_val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--json"])
        .run_json();
    let plugins = agents_val
        .get("plugins")
        .and_then(Value::as_array)
        .expect("plugins array in agents --json");
    assert!(
        plugins.iter().any(|p| p.get("id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")),
        "expected m12_temporary_scaffolds in active plugins: {agents_val}"
    );
}

#[test]
fn t2_f04_max_stop_retries_exhausted_terminates_cleanly() {
    let dir = TestDir::new("f04_retry_limit");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "fail_verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
max_stop_retries = 1

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 1
stop_verify_commands = ["false"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "attempt 1")
        .push_text("worker", "attempt 2")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "always fail stop", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result event when stop_verify_commands fails"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(
            v.pointer("/termination/kind").and_then(Value::as_str),
            Some("max_stop_retries_exceeded")
        );
    } else {
        assert_failure_diagnostic(
            &out,
            "max_stop_retries exhausted must exit cleanly or emit verification diagnostic",
        );
    }
}

#[test]
fn t2_f04_before_agent_fail_closed_aborts_on_invalid_safety_config() {
    let dir = TestDir::new("f04_fail_closed");
    let overlay = write_overlay_toml(
        &dir,
        "bad_safety.toml",
        r#"
[safety]
fail_closed = true
network_mode = "unrestricted"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "fail_closed with unrestricted network_mode must abort");
}

#[test]
fn t2_f04_disable_scaffolds_reflected_in_agents_listing() {
    let dir = TestDir::new("f04_agents_noscaffold");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--disable-scaffolds", "--json"])
        .run_json();
    let plugins = val.get("plugins").and_then(Value::as_array).expect("plugins");
    assert!(
        !plugins.iter().any(|p| p.get("id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")),
        "m12 must be unloaded when --disable-scaffolds is passed"
    );
}

#[test]
fn t2_f04_zero_max_stop_retries_with_verifier_rejected() {
    let dir = TestDir::new("f04_zero_stop");
    let overlay = write_overlay_toml(
        &dir,
        "zero_stop.toml",
        r#"
[plugins]
max_stop_retries = 0
enabled = ["m07_deterministic_verifier"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "zero", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_stop_retries=0 with verifier enabled must fail validation");
}

#[test]
fn t2_f04_empty_plugin_list_runs_minimal_kernel() {
    let dir = TestDir::new("f04_empty_plugins");
    let overlay = write_overlay_toml(
        &dir,
        "empty_plugins.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
enabled = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "bare kernel").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bare", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}
