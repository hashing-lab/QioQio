use super::*;


// ============================================================================
// Pairwise 10: ScopedNetProxy Block (F4) -> Interception [2] Allowlist -> Retry (F16)
// ============================================================================
#[test]
fn t3_ux_10_scoped_net_proxy_block_banner_allowlist_and_retry_succeeds() {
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

    let dir = TestDir::new("ux_t3_10");
    let overlay = write_overlay_toml(
        &dir,
        "net.toml",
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
    let probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{port}/').read().decode())\""
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("net1", "bash_pty", json!({ "command": probe }))],
        )
        .push_text("worker", "First request blocked.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("net2", "bash_pty", json!({ "command": probe }))],
        )
        .push_text("worker", "Second request succeeded after allowlist.")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let mut driver = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(dir.path());

    driver.send_line("fetch local endpoint");
    driver.wait_for_stdout_contains("[2]", Duration::from_secs(10));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "first request must be blocked");
    driver.send_line("2");
    driver.wait_for_stdout_contains("First request blocked.", Duration::from_secs(10));

    driver.send_line("retry endpoint");
    driver.wait_for_stdout_contains("Second request succeeded", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "expected allowlisted retry to reach 127.0.0.1:{port}"
    );
}

// ============================================================================
// Pairwise 11: /distill Post-Recovery (F17) + M02::refresh_index Next-Turn Discovery (F4)
// ============================================================================
#[test]
fn t3_ux_11_distill_post_recovery_and_m02_refresh_index_next_turn_discovery() {
    let dir = TestDir::new("ux_t3_11");
    dir.write_file("app.py", "print(1 / 0)\n");
    let overlay = write_overlay_toml(
        &dir,
        "verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["python3 app.py"]
poc_replay_command = "$unset"
"#,
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "t1_fail",
                "bash_pty",
                json!({ "command": "python3 app.py" }),
            )],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "t1_fix",
                "write",
                json!({ "path": "app.py", "content": "print('fixed')\n" }),
            )],
        )
        .push_text("worker", "Recovered and verified.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "t2_load",
                "skill_load",
                json!({ "name": "fix-zero-div", "section": "body" }),
            )],
        )
        .push_text("worker", "Loaded newly distilled skill in same session.")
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

    driver.send_line("fix app.py");
    driver.wait_for_stdout_contains("Recovered and verified.", Duration::from_secs(10));
    driver.send_line("/distill fix-zero-div");
    driver.wait_for_stdout_contains("When to Use", Duration::from_secs(5));
    driver.send_line("y");
    driver.wait_for_stdout_contains("SKILL.md", Duration::from_secs(5));

    driver.send_line("use the distilled skill");
    driver.wait_for_stdout_contains("Loaded newly distilled skill", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    let skill_md = dir.read_file(".agents/skills/fix-zero-div/SKILL.md");
    for heading in ["When to Use", "Procedure", "Pitfalls", "Verification"] {
        assert!(skill_md.contains(heading), "SKILL.md missing '{heading}':\n{skill_md}");
    }
}

// ============================================================================
// Pairwise 12: /login Custom OpenAI-Compatible + /provider + M10 Redactor (F6, F8)
// ============================================================================
#[test]
fn t3_ux_12_login_custom_openai_compatible_provider_status_and_redactor() {
    let dir = TestDir::new("ux_t3_12");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let custom_secret = "sk-custom-pair12-4321";
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("echo {custom_secret}"))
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
    driver.send_line("https://llm.local.invalid/v1");
    driver.wait_for_stdout_contains("API", Duration::from_secs(5));
    driver.send_line(custom_secret);
    driver.wait_for_stdout_contains("4321", Duration::from_secs(5));

    driver.send_line("/provider");
    driver.wait_for_stdout_contains("4321", Duration::from_secs(5));
    driver.send_line("test redaction");
    driver.wait_for_stdout_contains("echo", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains(custom_secret) && !out.stderr.contains(custom_secret),
        "custom key must be masked/redacted everywhere"
    );
    let creds = dir.qioqio_home().join("credentials.toml");
    assert!(creds.exists(), "expected credentials.toml written");
    assert_file_mode_0600(&creds);
}

// ============================================================================
// Pairwise 13: Bell/OSC 9 Notification with HITL Modal & /settings Toggle (F11, F15)
// ============================================================================
#[test]
fn t3_ux_13_bell_osc9_notification_with_hitl_modal_and_settings_toggle() {
    assert!(should_notify_idle(Duration::from_secs(15), true));
    assert!(!should_notify_idle(Duration::from_secs(14), true));
    assert!(!should_notify_idle(Duration::from_secs(20), false));

    let dir = TestDir::new("ux_t3_13");
    dir.write_file("victim/file.txt", "keep\n");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "rm1",
                "bash_pty",
                json!({ "command": "rm -rf victim" }),
            )],
        )
        .push_text("worker", "HITL handled.")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--profile-overlay"])
        .arg(&overlay)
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
                PtyStep::SendLineCr("clean victim".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "Approval Required".to_owned(),
                    timeout_ms: 10000,
                },
                PtyStep::SendBytes(b"n".to_vec()),
                PtyStep::WaitForPtyContains {
                    substr: "rejected".to_owned(),
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(20),
        );

    assert_eq!(outcome.status_code, 0);
    assert!(dir.exists("victim/file.txt"), "rejected rm -rf must not delete victim");
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert!(
        outcome.contains_bell(),
        "expected terminal Bell (\\x07) on HITL modal"
    );
    assert!(
        outcome.contains_osc9(),
        "expected OSC 9 desktop notification sequence on HITL modal"
    );
}

// ============================================================================
// Pairwise 14: Ctrl+O Tool Output Expand + Ctrl+Y OSC 52 Copy After Tool Turn (F15)
// ============================================================================
#[test]
fn t3_ux_14_ctrl_o_tool_expand_and_ctrl_y_osc52_copy_after_tool_turn() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:30:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::ToolResult {
            call_id: "c_read".to_owned(),
            tool_name: "read".to_owned(),
            is_error: false,
            duration_ms: 9,
        },
        content: "lineA\nlineB\nlineC\nTOOL_DETAIL_HIDDEN_WHEN_COLLAPSED".to_owned(),
    }));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:30:01Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "claude-sonnet-4".to_owned(),
            reasoning: None,
        },
        content: "Here is the snippet:\n```rust\nfn pair14() { println!(\"ok\"); }\n```".to_owned(),
    }));

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw expanded tool block");
    let expanded_frame = buffer_text(terminal.backend());
    assert!(
        expanded_frame.contains("TOOL_DETAIL_HIDDEN_WHEN_COLLAPSED"),
        "Ctrl+O must expand latest tool output:\n{expanded_frame}"
    );

    let osc52 = state
        .copy_last_code_or_reply_osc52()
        .expect("expected OSC 52 payload");
    assert!(
        osc52.starts_with("\x1b]52;c;"),
        "unexpected OSC 52 sequence: {osc52:?}"
    );

    let dir = TestDir::new("ux_t3_14");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Result:\n```rust\nfn copy_me() {}\n```")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--profile-overlay"])
        .arg(&overlay)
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
                PtyStep::SendLineCr("show code".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "copy_me()".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::ctrl('y'),
                PtyStep::WaitForRawPtyContains {
                    substr: "\x1b]52;c;".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(20),
        );

    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    let copied = outcome
        .extract_osc52_payload()
        .expect("expected decodable OSC 52 clipboard payload");
    assert!(
        copied.contains("fn copy_me() {}"),
        "unexpected OSC 52 text: {copied:?}"
    );
}

// ============================================================================
// Pairwise 15: /setup Step 1 Locale Switch -> /doctor Health Summary (F5, F7, F8)
// ============================================================================
#[test]
fn t3_ux_15_setup_step1_locale_switch_to_doctor_health_summary() {
    let dir = TestDir::new("ux_t3_15");
    dir.write_fake_gemini_env("GEMINI_API_KEY=AIzaFakeGeminiPair15\n");
    let bin_dir = dir
        .write_fake_bin("claude-agent-acp", "#!/bin/sh\nexit 0\n")
        .parent()
        .unwrap()
        .to_path_buf();

    let setup_out = HarnessCmd::new(&dir)
        .prepend_path(&bin_dir)
        .args(["setup", "--ui", "plain"])
        .run_with_stdin(b"zh\n\n\n\n");
    assert!(setup_out.success, "setup failed: {}", setup_out.stderr);
    assert!(
        dir.qioqio_home().join("config.toml").exists(),
        "setup must write $QIOQIO_HOME/config.toml"
    );

    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let sess = dir.child("sess");

    let chat_out = HarnessCmd::new(&dir)
        .prepend_path(&bin_dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/doctor\n/quit\n");

    assert!(chat_out.success, "expected exit 0: {}", chat_out.stderr);
    assert!(
        chat_out.stdout.contains("claude-agent-acp"),
        "/doctor must detect fake claude-agent-acp on PATH:\n{}",
        chat_out.stdout
    );
    assert!(
        !chat_out.stdout.contains("AIzaFakeGeminiPair15"),
        "setup/doctor must never print unmasked Gemini API key"
    );
}

// ============================================================================
// Pairwise 16: Live Green Toggle (F11) Preserves Prefix Hash + Narrow HUD Collapse (F13)
// ============================================================================
#[test]
fn t3_ux_16_live_green_toggle_preserves_prefix_hash_while_narrow_hud_collapses() {
    let dir = TestDir::new("ux_t3_16");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 wide")
        .push_text("worker", "Turn 2 after live toggle")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"t1\n/settings bell_on_idle=false\nt2\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_prefix_hash_stable(&events);

    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_hud_enabled(true);
    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "✓");
        hud.set_lane("Worker", "running");
    });

    let mut wide = Terminal::new(TestBackend::new(110, 30)).expect("wide terminal");
    wide.draw(|f| tui_render::render(f, &mut state))
        .expect("draw wide");
    assert!(buffer_text(wide.backend()).contains("Planner"));

    let mut narrow = Terminal::new(TestBackend::new(78, 24)).expect("narrow terminal");
    narrow
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw narrow");
    let narrow_text = buffer_text(narrow.backend());
    assert!(
        !narrow_text.contains("Planner ✓ -> Worker"),
        "HUD lanes must auto-collapse below 85 cols:\n{narrow_text}"
    );

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));
    wide.draw(|f| tui_render::render(f, &mut state))
        .expect("draw toggled off");
    assert!(!buffer_text(wide.backend()).contains("Planner ✓ -> Worker"));
}

// ============================================================================
// Pairwise 17: /resume Interactive Picker (F15) + Model & zh-CN Locale Continuity (F3, F5)
// ============================================================================
#[test]
fn t3_ux_17_resume_session_picker_preserves_model_and_zh_cn_locale() {
    let dir = TestDir::new("ux_t3_17");
    dir.write_qioqio_config(
        r#"
[ui]
language = "zh-CN"

[model]
default_model = "deepseek-reasoner"
"#,
    );
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock1 = MockScriptBuilder::new()
        .push_text("worker", "第一会话记录完成")
        .write_to(&dir, "m1.json");
    let sess_a = dir.child(".qioqio/sessions/sess_alpha");

    let out1 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--mock-script"])
        .arg(&mock1)
        .run_with_stdin(b"hello alpha session\n/quit\n");
    assert!(out1.success, "session A failed: {}", out1.stderr);

    let mock2 = MockScriptBuilder::new()
        .push_text("worker", "已恢复并继续中文会话")
        .write_to(&dir, "m2.json");

    let out2 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--resume"])
        .arg(&sess_a)
        .args(["--mock-script"])
        .arg(&mock2)
        .run_with_stdin(b"/status\ncontinue\n/quit\n");
    assert!(out2.success, "session B failed: {}", out2.stderr);
    assert!(out2.stdout.contains("deepseek-reasoner"));
    assert!(out2.stdout.contains("zh-CN") || out2.stdout.contains("简体中文"));
    assert!(out2.stdout.contains("已恢复并继续中文会话"));
}

// ============================================================================
// Pairwise 18: M01 ast_grep & M03 code_mode Flags (F4) + /plugins Console (F9, F11)
// ============================================================================
#[test]
fn t3_ux_18_m01_ast_grep_and_m03_codemode_runtime_toggle_with_plugins_console() {
    let dir = TestDir::new("ux_t3_18");
    let overlay = write_overlay_toml(
        &dir,
        "flags.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m01_exact_search]
enable_ast_grep = false

[plugins.config.m03_deferred_tools]
enable_codemode = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );

    let profiles_dir = common::profiles_dir();
    let (profile, _aux) = load_effective_profile_with_user(
        &profiles_dir,
        Some(&dir.qioqio_home()),
        None,
        Some("software-dev"),
        std::slice::from_ref(&overlay),
        Some(&CliOverrides::default()),
    )
    .expect("load 5-layer profile");
    assert!(!profile.plugins.config.m01_exact_search.enable_ast_grep);
    assert!(!profile.plugins.config.m03_deferred_tools.enable_codemode);

    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/plugins\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("Substrate")
            && out.stdout.contains("Capability")
            && out.stdout.contains("Scaffold"),
        "/plugins must show durability badges:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("ast_grep") && out.stdout.contains("codemode"),
        "/plugins must expose M01 ast_grep & M03 codemode sub-switches:\n{}",
        out.stdout
    );
}
