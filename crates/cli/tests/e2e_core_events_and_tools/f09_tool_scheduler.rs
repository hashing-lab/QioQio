use super::*;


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
