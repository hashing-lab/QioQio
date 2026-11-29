use super::*;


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
