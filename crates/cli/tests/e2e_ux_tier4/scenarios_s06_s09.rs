use super::*;


// ============================================================================
// Scenario 6: Actionable Net Interception Banner (Block -> [2] Allow -> Retry + $HOME Denied)
// ============================================================================
#[test]
fn t4_ux_s06_actionable_net_interception_banner_allowlist_and_home_denial() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
        }
    });

    let dir = TestDir::new("ux_t4_s06");
    let claude_secret = "sk-ant-s06-home-secret-8899";
    let claude_creds = dir.write_fake_claude_creds(
        &json!({ "ANTHROPIC_API_KEY": claude_secret }).to_string(),
        None,
    );

    let overlay = write_overlay_toml(
        &dir,
        "pentest.toml",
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
allowed_cidrs = []
allowed_domains = ["authorized.local"]
"#,
    );

    let probe_net = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{port}/').read().decode())\""
    );
    let probe_home = format!("cat '{}' 2>&1 || true", claude_creds.display());
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("s6_net_1", "bash_pty", json!({ "command": probe_net }))],
        )
        .push_text("worker", "Blocked before allowlist.")
        .push_tool_calls(
            "worker",
            "",
            vec![
                tool_call("s6_net_2", "bash_pty", json!({ "command": probe_net })),
                tool_call("s6_home", "bash_pty", json!({ "command": probe_home })),
            ],
        )
        .push_text("worker", "Retry succeeded while $HOME stayed blocked.")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let ws = dir.mkdir("ws");
    let mut driver = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "plain", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(&ws);

    driver.send_line("probe network");
    driver.wait_for_stdout_contains("[2]", Duration::from_secs(10));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    driver.send_line("2");
    driver.wait_for_stdout_contains("Blocked before allowlist.", Duration::from_secs(10));

    driver.send_line("retry network and probe home");
    driver.wait_for_stdout_contains(
        "Retry succeeded while $HOME stayed blocked.",
        Duration::from_secs(10),
    );
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(hits.load(Ordering::SeqCst) >= 1, "expected retry to reach local server");
    assert!(
        !out.stdout.contains(claude_secret) && !out.stderr.contains(claude_secret),
        "child process must NOT read or leak host $HOME/.claude credentials"
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        count_payload_type(&events, "hook_decision") >= 1,
        "expected hook_decision audit event for blocked request"
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(claude_secret));
}

// ============================================================================
// Scenario 7: Self-Healing -> /distill SKILL.md -> M02::refresh_index Next-Session Reuse
// ============================================================================
#[test]
fn t4_ux_s07_verification_self_healing_distill_skill_and_m02_next_session_reuse() {
    let dir = TestDir::new("ux_t4_s07");
    dir.write_file("calc.py", "def add(a, b):\n    return a - b\n");
    dir.write_file("test_calc.py", "from calc import add\nassert add(2, 3) == 5\n");

    let overlay = write_overlay_toml(
        &dir,
        "calc_verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["python3 -B test_calc.py"]
poc_replay_command = "$unset"
"#,
    );

    // Session A: failing verification -> fix -> passing verification -> /distill
    let mock_a = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_fail",
                "bash_pty",
                // `-B`: the failing run must not leave a `__pycache__` entry —
                // the later `a - b` -> `a + b` fix keeps source size and same-
                // second mtime, which would otherwise let a stale .pyc fool
                // the m07 verifier into re-running the broken bytecode.
                json!({ "command": "python3 -B test_calc.py" }),
            )],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_fix",
                "write",
                json!({ "path": "calc.py", "content": "def add(a, b):\n    return a + b\n" }),
            )],
        )
        .push_text("worker", "calc.py repaired and verified.")
        .write_to(&dir, "ma.json");
    let sess_a = dir.child("sess_a");

    let mut driver_a = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--mock-script"])
        .arg(&mock_a)
        .spawn_piped(dir.path());

    driver_a.send_line("fix calc.py");
    driver_a.wait_for_stdout_contains("calc.py repaired and verified.", Duration::from_secs(10));
    driver_a.send_line("/distill repair-calc-test");
    driver_a.wait_for_stdout_contains("When to Use", Duration::from_secs(5));
    driver_a.send_line("y");
    driver_a.wait_for_stdout_contains("SKILL.md", Duration::from_secs(5));
    driver_a.send_line("/quit");

    let out_a = driver_a.wait_with_timeout(Duration::from_secs(15));
    assert!(out_a.success, "session A failed: {}", out_a.stderr);

    let skill_md = dir.read_file(".agents/skills/repair-calc-test/SKILL.md");
    for section in ["When to Use", "Procedure", "Pitfalls", "Verification"] {
        assert!(skill_md.contains(section), "missing section '{section}':\n{skill_md}");
    }

    // Session B: fresh session automatically indexes and reuses distilled skill via M02
    let mock_b = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_load",
                "skill_load",
                json!({ "name": "repair-calc-test", "section": "body" }),
            )],
        )
        .push_text("worker", "Reused repair-calc-test skill in new session.")
        .write_to(&dir, "mb.json");
    let sess_b = dir.child("sess_b");

    let out_b = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_b)
        .args(["--mock-script"])
        .arg(&mock_b)
        .run_with_stdin(b"apply learned fix\n/quit\n");

    assert!(out_b.success, "session B failed: {}", out_b.stderr);
    assert!(out_b.stdout.contains("Reused repair-calc-test skill in new session."));
    let py = Command::new("python3")
        .arg("test_calc.py")
        .current_dir(dir.path())
        .output()
        .expect("run python3 test_calc.py");
    assert!(py.status.success());
}

// ============================================================================
// Scenario 8: Custom /login -> external_ref & M10 Redactor Scrubbing -> /logout
// ============================================================================
#[test]
fn t4_ux_s08_custom_login_external_ref_redactor_scrubbing_and_logout() {
    let dir = TestDir::new("ux_t4_s08");
    let pi_secret = "sk-pi-s08-external-5511";
    let custom_secret = "sk-custom-s08-key-6622";
    let pi_auth = dir.write_fake_pi_auth(
        &json!({ "openrouter": { "apiKey": pi_secret } }).to_string(),
    );
    let creds_path = dir.write_qioqio_credentials(&format!(
        r#"
[providers.openrouter]
source = "external_ref"
external_ref = "pi:{}"
"#,
        pi_auth.display()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("Leaked {pi_secret} and {custom_secret}"))
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let mut driver = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(dir.path());

    driver.send_line("/login custom");
    driver.wait_for_stdout_contains("base_url", Duration::from_secs(5));
    driver.send_line("https://custom.local/v1");
    driver.wait_for_stdout_contains("API", Duration::from_secs(5));
    driver.send_line(custom_secret);
    driver.wait_for_stdout_contains("6622", Duration::from_secs(5));

    let off_provider = driver.stdout_len();
    driver.send_line("/provider");
    driver.wait_for_stdout_contains_from(off_provider, "5511", Duration::from_secs(5));

    driver.send_line("echo test");
    driver.wait_for_stdout_contains("Leaked", Duration::from_secs(10));

    let off_logout = driver.stdout_len();
    driver.send_line("/logout custom");
    driver.wait_for_stdout_contains_from(off_logout, "custom", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_file_mode_0600(&creds_path);
    assert!(!out.stdout.contains(pi_secret) && !out.stdout.contains(custom_secret));
    assert!(!out.stderr.contains(pi_secret) && !out.stderr.contains(custom_secret));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(pi_secret) && !raw_events.contains(custom_secret));
    let final_creds = fs::read_to_string(&creds_path).expect("read credentials.toml");
    assert!(!final_creds.contains(custom_secret), "/logout custom must remove custom key");
    assert!(final_creds.contains("external_ref"), "external_ref entry must remain");
}

// ============================================================================
// Scenario 9: PTY Full-Stack Terminal Lifecycle (Resize + Keys + /new + /resume + Termios)
// ============================================================================
#[test]
fn t4_ux_s09_pty_full_stack_terminal_lifecycle_resize_keys_sessions_and_termios() {
    let dir = TestDir::new("ux_t4_s09");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text(
            "worker",
            "Session 1 code:\n```rust\nfn lifecycle_ok() {}\n```",
        )
        .push_text("worker", "Session 2 fresh reply.")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sessions/s09_main");
    let events_path = sess.join("events.jsonl");

    let outcome = HarnessCmd::new(&dir)
        .env("QIOQIO_LOG", "debug")
        .args(["chat", "--ui", "tui", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_in_pty(
            120,
            32,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("generate snippet".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "lifecycle_ok".to_owned(),
                    timeout_ms: 10000,
                },
                // Open Ctrl+K palette then dismiss with Esc
                PtyStep::ctrl('k'),
                PtyStep::WaitForPtyContains {
                    substr: "(Ctrl+K)".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::esc(),
                PtyStep::SleepMs(50),
                // Copy code block via Ctrl+Y -> OSC 52
                PtyStep::ctrl('y'),
                PtyStep::WaitForRawPtyContains {
                    substr: "\x1b]52;c;".to_owned(),
                    timeout_ms: 5000,
                },
                // Resize below 85 cols (HUD collapse) and back to 115x30
                PtyStep::Resize { cols: 80, rows: 24 },
                PtyStep::SleepMs(120),
                PtyStep::Resize {
                    cols: 115,
                    rows: 30,
                },
                // /new starts fresh session cleanly
                PtyStep::SendLineCr("/new".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "disk).".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("second session turn".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "reply.".to_owned(),
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(25),
        );

    assert_eq!(outcome.status_code, 0);
    assert!(events_path.exists());
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert_session_log_clean(&sess, true, &[]);
    assert!(outcome.contains_osc52(), "expected OSC 52 output in PTY");
    let copied = outcome.extract_osc52_payload().expect("decode OSC 52");
    assert!(copied.contains("fn lifecycle_ok() {}"));
}
