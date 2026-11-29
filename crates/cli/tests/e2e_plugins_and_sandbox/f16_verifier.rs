use super::*;


// ============================================================================
// F16: M07 Deterministic Verifier (PostToolUse & on_stop retries) (5 + 5)
// ============================================================================

#[test]
fn t1_f16_on_stop_command_passes_and_emits_verification_result() {
    let dir = TestDir::new("f16_pass");
    let sess_dir = dir.mkdir("session");
    dir.write_file("done.flag", "1");
    let overlay = write_overlay_toml(
        &dir,
        "v_pass.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f done.flag\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "verified").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "verify", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "verification_result") >= 1);
}

#[test]
fn t1_f16_on_stop_failure_triggers_self_heal_and_succeeds() {
    let dir = TestDir::new("f16_self_heal");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "v_heal.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 3\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 3\nstop_verify_commands = [\"grep -q PASS_TOKEN check.txt\"]\n",
    );
    dir.write_file("check.txt", "FAIL_TOKEN\n");
    let script = MockScriptBuilder::new()
        .push_text("worker", "premature finish")
        .push_tool_calls("worker", "fix check.txt", vec![tool_call("c1", "write", json!({"path":"check.txt","content":"PASS_TOKEN\n"}))])
        .push_text("worker", "now passing")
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

    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "verification_result") >= 2);
}

#[test]
fn t1_f16_post_tool_use_light_check_runs_after_edit() {
    let dir = TestDir::new("f16_post_tool");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "post_tool.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\npost_tool_commands = [\"true\"]\nstop_verify_commands = [\"true\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"f.txt","content":"1"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "post tool", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f16_multiple_stop_verify_commands_must_all_pass() {
    let dir = TestDir::new("f16_multi_cmd");
    dir.write_file("a.ok", "1");
    dir.write_file("b.ok", "1");
    let overlay = write_overlay_toml(
        &dir,
        "multi.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f a.ok\", \"test -f b.ok\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "multi", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f16_verification_diagnostics_recorded_in_event() {
    let dir = TestDir::new("f16_diag");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "diag.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 2\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 2\nstop_verify_commands = [\"test -f ok.flag || (echo MISSING_OK_FLAG >&2 && exit 1)\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "try1")
        .push_tool_calls("worker", "fix", vec![tool_call("c1", "write", json!({"path":"ok.flag","content":"1"}))])
        .push_text("worker", "try2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "diag", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
            && e.pointer("/payload/passed") == Some(&Value::Bool(false))
            && e.to_string().contains("MISSING_OK_FLAG")
    }));
}

#[test]
fn t2_f16_retry_limit_exceeded_stops_infinite_loop() {
    let dir = TestDir::new("f16_limit");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "limit.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 1\nstop_verify_commands = [\"exit 2\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "1")
        .push_text("worker", "2")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "limit", "--workdir"])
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
        "expected failed verification_result event"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "retry limit exceeded must report verification diagnostic");
    }
}

#[test]
fn t2_f16_second_stop_command_failure_blocks_even_if_first_passes() {
    let dir = TestDir::new("f16_partial_fail");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "partial.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 1\nstop_verify_commands = [\"true\", \"false\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "1").push_text("worker", "2").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "partial", "--workdir"])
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
        "expected failed verification_result when second stop_verify_command fails"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "second stop_verify_command failure must report diagnostic");
    }
}

#[test]
fn t2_f16_empty_stop_verify_commands_allows_completion() {
    let dir = TestDir::new("f16_empty_cmds");
    let overlay = write_overlay_toml(
        &dir,
        "empty_v.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "empty cmds", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f16_verifier_runs_in_workdir_not_caller_cwd() {
    let dir = TestDir::new("f16_cwd");
    let sub = dir.mkdir("sub_workdir");
    fs::write(sub.join("in_workdir.txt"), "yes").expect("write marker");
    let overlay = write_overlay_toml(
        &dir,
        "cwd.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f in_workdir.txt\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cwd", "--workdir"])
        .arg(&sub)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t2_f16_post_tool_failure_feeds_diagnostic_back_to_agent() {
    let dir = TestDir::new("f16_post_tool_fail");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "pt_fail.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\npost_tool_commands = [\"test -f required.txt\"]\nstop_verify_commands = [\"test -f required.txt\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "w1", vec![tool_call("c1", "write", json!({"path":"other.txt","content":"1"}))])
        .push_tool_calls("worker", "w2", vec![tool_call("c2", "write", json!({"path":"required.txt","content":"1"}))])
        .push_text("worker", "fixed")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "post tool fail", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}
