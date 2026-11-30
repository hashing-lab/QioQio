use super::*;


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
