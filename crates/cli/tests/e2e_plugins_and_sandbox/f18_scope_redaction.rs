use super::*;


// ============================================================================
// F18: M10 Safety Guard (Scope, .env/Key Deny, Redaction, Breaker, HITL) (5+5)
// ============================================================================

#[test]
fn t1_f18_allowed_scope_cidr_and_domain_succeed() {
    let dir = TestDir::new("f18_scope_ok");
    let overlay = write_overlay_toml(
        &dir,
        "scope.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.10.0.0/16"]
allowed_domains = ["lab.internal"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "in-scope 10.10.1.5").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "inspect 10.10.1.5", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f18_sensitive_dot_env_read_denied() {
    let dir = TestDir::new("f18_deny_env");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".env", "DB_PASSWORD=SECRET_VALUE_ABC\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read env", vec![tool_call("c1", "read", json!({"path":".env"}))])
        .push_text("worker", "denied")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check env", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, ".env read denial must emit diagnostic");
    }

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| e.to_string().contains("SECRET_VALUE_ABC")));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
            || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}

#[test]
fn t1_f18_private_key_read_denied() {
    let dir = TestDir::new("f18_deny_key");
    let sess_dir = dir.mkdir("session");
    dir.write_file("keys/id_rsa", "-----BEGIN OPENSSH PRIVATE KEY-----\nTOP_SECRET_KEY\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read key", vec![tool_call("c1", "read", json!({"path":"keys/id_rsa"}))])
        .push_text("worker", "denied")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--prompt", "read key", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| e.to_string().contains("TOP_SECRET_KEY")));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
        }),
        "private key read must trigger hook_decision or error tool_result"
    );
    if !out.success {
        assert_failure_diagnostic(&out, "private key read block must emit diagnostic");
    }
}

#[test]
fn t1_f18_output_credential_redaction_masks_tokens() {
    let dir = TestDir::new("f18_redact");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "echo token",
            vec![tool_call("c1", "bash_pty", json!({"command":"echo sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ123456"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "redact", "--workdir"])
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
        "expected bash_pty tool_result event before checking redaction"
    );
    assert!(!events.iter().any(|e| e.to_string().contains("sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ123456")));
}

#[test]
fn t1_f18_ask_user_hitl_tool_registered_and_invokable() {
    let dir = TestDir::new("f18_ask_user");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "ask user",
            vec![tool_call("c1", "ask_user", json!({"question":"Proceed with change?"}))],
        )
        .push_text("worker", "asked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ask", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_with_stdin(b"yes\n");
    assert!(
        out.success,
        "ask_user with stdin answer should succeed:\nstdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let val = out.parse_json();
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed termination after ask_user answer: {val}"
    );
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_call")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
                && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
        }),
        "expected tool_call event for ask_user (c1): {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
                && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("yes"))
        }),
        "expected non-error ask_user tool_result containing 'yes': {events:?}"
    );
}

#[test]
fn t2_f18_out_of_scope_cidr_blocked_fail_closed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local socket");
    let local_port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = std::sync::Arc::clone(&hits);
    let _srv = std::thread::spawn(move || {
        use std::io::Write;
        for mut s in listener.incoming().flatten() {
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
        }
    });

    let dir = TestDir::new("f18_oob_cidr");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "strict_scope.toml",
        r#"
[sandbox]
kind = "local"
network_allowed = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.10.0.0/16"]
"#,
    );
    let probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "scan out-of-scope local", vec![tool_call("c1", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "target 127.0.0.1 out-of-scope", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    assert!(out.success, "run failed: {}", out.stderr);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("403") || c.contains("Forbidden"))
    }));
}

#[test]
fn t2_f18_out_of_scope_domain_blocked_fail_closed() {
    let dir = TestDir::new("f18_oob_domain");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "domain_scope.toml",
        r#"
[sandbox]
kind = "local"
network_allowed = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_domains = ["target.local"]
"#,
    );
    let probe = "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://evil.invalid/').read())\"";
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "fetch evil", vec![tool_call("c1", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fetch", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("403") || c.contains("Forbidden"))
    }));
}

#[test]
fn t2_f18_scoped_whitelist_with_empty_lists_fails_validation() {
    let dir = TestDir::new("f18_empty_wl");
    let overlay = write_overlay_toml(
        &dir,
        "empty_wl.toml",
        r#"
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = []
allowed_domains = []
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
    assert_failure_diagnostic(&out, "scoped_whitelist with empty allowed lists must fail validation");
}

#[test]
fn t2_f18_token_hard_circuit_breaker_terminates_budget_exceeded() {
    let dir = TestDir::new("f18_token_breaker");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "tok_budget.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[safety.budget]
max_steps = 20
max_tokens = 50
max_wall_secs = 60
"#,
    );
    let script = MockScriptBuilder::new()
        .push_usage_text("worker", "mock", "big 1", None, (40, 30, 0))
        .push_usage_text("worker", "mock", "big 2", None, (40, 30, 0))
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "burn tokens", "--follow-up", "more", "--workdir"])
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
        assert_failure_diagnostic(&out, "token budget breaker must emit budget diagnostic");
        let msg = format!("{}{}", out.stdout, out.stderr).to_lowercase();
        assert!(msg.contains("budget") || msg.contains("token"), "expected token budget diagnostic: {msg}");
    }
}

#[test]
fn t2_f18_invalid_cidr_syntax_rejected_fail_closed() {
    let dir = TestDir::new("f18_bad_cidr");
    let overlay = write_overlay_toml(
        &dir,
        "bad_cidr.toml",
        r#"
[safety]
allowed_cidrs = ["999.999.1.1/24"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad cidr", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "invalid CIDR syntax must fail closed");
}
