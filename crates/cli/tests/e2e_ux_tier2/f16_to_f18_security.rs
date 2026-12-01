use super::*;


// ============================================================================
// F16 Boundaries: Actionable Interception Banner (5 tests)
// ============================================================================

#[test]
fn t2_f16_01_banner_option_3_keep_blocked_preserves_denial_and_hits_zero() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_srv = Arc::clone(&hits);
    let stop_srv = Arc::clone(&stop);
    listener.set_nonblocking(true).expect("nonblocking");
    let srv = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            if let Ok((mut s, _)) = listener.accept() {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = s.read(&mut [0u8; 64]);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let dir = TestDir::new("ux_t2_f16_01");
    let overlay = write_overlay_toml(
        &dir,
        "keep_blocked.toml",
        "[sandbox]\nkind = \"local\"\nnetwork_allowed = true\n\n[safety]\nfail_closed = true\nnetwork_mode = \"scoped_whitelist\"\nallowed_cidrs = []\nallowed_domains = [\"authorized.local\"]\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let py_cmd = format!(
        "python3 -c \"import urllib.request; urllib.request.urlopen('http://127.0.0.1:{port}/')\""
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "bash_pty", json!({"command": py_cmd}))])
        .push_text("worker", "kept blocked")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "plain", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"probe\n3\n/quit\n");
    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();

    assert!(out.success);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "[3] Keep blocked must keep hits == 0");
}

#[tokio::test]
async fn t2_f16_02_allow_once_expires_after_single_use() {
    use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![],
        allow_all: false,
        })
    .await
    .expect("start proxy");
    proxy.add_allowed_domain_once("127.0.0.1").await;
    let first = send_proxy_http_get_host(proxy.port(), proxy.token(), "127.0.0.1", srv_addr.port()).await;
    assert!(first.starts_with("HTTP/1.1 200"), "expected 200 on first once use, got: {first}");
    let second = send_proxy_http_get_host(proxy.port(), proxy.token(), "127.0.0.1", srv_addr.port()).await;
    assert!(
        second.starts_with("HTTP/1.1 403"),
        "allow-once entry must expire after single use, got: {second}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn t2_f16_03_allowlist_domain_update_never_relaxes_os_sandbox_home_denial() {
    let dir = TestDir::new("ux_t2_f16_03");
    let ws = dir.mkdir("ws");
    let home_secret = "sk-claude-must-stay-blocked-0011";
    dir.write_fake_claude_creds(&format!(r#"{{"apiKey":"{home_secret}"}}"#), None);

    let overlay = write_overlay_toml(
        &dir,
        "net_and_home.toml",
        "[sandbox]\nkind = \"local\"\nnetwork_allowed = true\n\n[safety]\nfail_closed = true\nnetwork_mode = \"scoped_whitelist\"\nallowed_cidrs = []\nallowed_domains = [\"127.0.0.1\"]\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "c1",
                "bash_pty",
                json!({"command": "cat \"$HOME/.claude/.credentials.json\" 2>&1 || true"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "read home cred"])
        .run();
    assert_no_secrets(&out.stdout, &[home_secret]);
    assert_no_secrets(&fs::read_to_string(sess.join("events.jsonl")).unwrap_or_default(), &[home_secret]);
}

#[test]
fn t2_f16_04_interception_invalid_key_or_duplicate_dismiss_is_safe() {
    let mut state = ChatAppState::new(sample_metrics());
    state.push_net_interception_banner("api.test.local", "blocked");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
}

#[tokio::test]
async fn t2_f16_05_allowlist_persist_rejects_wildcard_star_domain() {
    use qioqio_cli::interactive::interception::{InterceptionChoice, handle_net_interception_choice};
    use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};

    let proxy = Arc::new(
        ScopedNetProxy::start(ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec![],
            allow_all: false,
        })
        .await
        .expect("start proxy"),
    );
    let res = handle_net_interception_choice(&proxy, "*", InterceptionChoice::AllowSession).await;
    assert!(res.is_err(), "wildcard '*' domain must be rejected fail-closed");
}

// ============================================================================
// F17 Boundaries: `/distill` (`ACE-Lite`) Skill Evolution (5 tests)
// ============================================================================

#[test]
fn t2_f17_01_distill_without_verified_recovery_warns_and_writes_nothing() {
    let dir = TestDir::new("ux_t2_f17_01");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"just normal chat\n/distill no-recovery\n/quit\n");
    assert!(out.success);
    assert!(!dir.exists(".agents/skills/no-recovery/SKILL.md"));
}

#[test]
fn t2_f17_02_distill_rejects_path_traversal_skill_names() {
    let dir = TestDir::new("ux_t2_f17_02");
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path":"missing.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path":"ok.txt","content":"1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill ../escape\n/distill a/b\n/distill .\n/quit\n");
    assert!(out.success);
    assert!(!dir.exists("../escape/SKILL.md"));
    assert!(!dir.exists(".agents/skills/a/b/SKILL.md"));
}

#[test]
fn t2_f17_03_distill_cancel_before_confirm_writes_nothing() {
    let dir = TestDir::new("ux_t2_f17_03");
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path":"missing.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path":"ok.txt","content":"1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill cancelled-skill\nn\n/quit\n");
    assert!(out.success);
    assert!(!dir.exists(".agents/skills/cancelled-skill/SKILL.md"));
}

#[test]
fn t2_f17_04_distill_existing_skill_does_not_silently_clobber_without_confirm() {
    let dir = TestDir::new("ux_t2_f17_04");
    dir.write_skill_md("dup-skill", "existing", "ORIGINAL_BODY", None);
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path":"missing.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path":"ok.txt","content":"1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill dup-skill\nn\n/quit\n");
    assert!(out.success);
    assert!(dir.read_file(".agents/skills/dup-skill/SKILL.md").contains("ORIGINAL_BODY"));
}

#[test]
fn t2_f17_05_distill_redacts_secrets_from_generated_skill_md() {
    let dir = TestDir::new("ux_t2_f17_05");
    let secret = "sk-distill-secret-887766";
    dir.write_qioqio_credentials(&format!("[providers.openai]\napi_key = \"{secret}\"\n"));
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "bash_pty", json!({"command": format!("echo {secret} && false")}))],
        )
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path":"ok.txt","content":"1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill sanitized-skill\ny\n/quit\n");
    assert!(out.success);
    let skill_md = dir.read_file(".agents/skills/sanitized-skill/SKILL.md");
    assert_no_secrets(&skill_md, &[secret]);
}

// ============================================================================
// F18 Boundaries: Offline Fail-Closed, Secret Audit & Input Hygiene (3 tests)
// ============================================================================

#[test]
fn t2_f18_01_offline_env_blocks_unmocked_llm_without_leaking_credentials() {
    let dir = TestDir::new("ux_t2_f18_01");
    let secret = "sk-offline-guard-secret-5544";
    dir.write_qioqio_credentials(&format!("[providers.openai]\napi_key = \"{secret}\"\n"));

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--workdir"])
        .arg(dir.path())
        .args(["--prompt", "live call attempt"])
        .run();
    assert_failure_diagnostic(&out, "QIOQIO_OFFLINE=1 without --mock-script must fail closed");
    assert_no_secrets(&out.stdout, &[secret]);
    assert_no_secrets(&out.stderr, &[secret]);
}

#[test]
fn t2_f18_02_session_log_and_events_jsonl_contain_zero_secrets_after_full_ux_flow() {
    let dir = TestDir::new("ux_t2_f18_02");
    let secret = "sk-ant-session-audit-332211";
    dir.write_fake_claude_creds(&format!(r#"{{"apiKey":"{secret}"}}"#), None);
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("echoed {secret}"))
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let outcome = HarnessCmd::new(&dir)
        .env("QIOQIO_LOG", "debug")
        .args(["chat", "--ui", "tui", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("hi".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "[REDACTED]".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert_no_secrets(&outcome.stripped_text(), &[secret]);
    assert_no_secrets(&fs::read_to_string(sess.join("events.jsonl")).unwrap(), &[secret]);
    assert_session_log_clean(&sess, true, &[secret]);
}

#[test]
fn t2_f18_03_control_chars_and_cjk_boundaries_never_crash_plain_or_tui() {
    let mut state = ChatAppState::new(sample_metrics());
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:00:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "mock".to_owned(),
            reasoning: None,
        },
        content: "中文边界测试\x1b[31mANSI\x1b[0m\u{0007}✨".to_owned(),
    }));
    let frame = render_tui_screen(&mut state, 80, 24);
    assert!(!frame.is_empty());

    let dir = TestDir::new("ux_t2_f18_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin("/status 中文测试\n/quit\n".as_bytes());
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}
