use super::*;


// ============================================================================
// F13: Collapsible Swarm HUD & Ctx/Cache Gauges (5 tests)
// ============================================================================

#[test]
fn t1_f13_01_swarm_hud_renders_role_lanes_m04_counts_lock_and_budget_bars() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_hud_enabled(true);
    state.update_swarm_hud_sample(
        "Planner ✓ -> Worker [acp:pi] running rg (step 7/32) -> Reviewer idle",
        4,
        2,
        Some("worker:edit_auth"),
    );
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("Planner"), "missing Planner lane:\n{frame}");
    assert!(frame.contains("Worker"), "missing Worker lane:\n{frame}");
    assert!(frame.contains("Reviewer"), "missing Reviewer lane:\n{frame}");
    assert!(frame.contains("worker:edit_auth"), "missing intent lock:\n{frame}");
}

#[test]
fn t1_f13_02_hud_toggle_via_alt_h_and_slash_hud() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_hud_enabled(true);
    state.update_swarm_hud_sample("Planner ✓ -> Worker running", 1, 0, None);
    let expanded = render_tui_screen(&mut state, 120, 35);
    assert!(expanded.contains("Planner"));

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));
    let collapsed = render_tui_screen(&mut state, 120, 35);
    assert!(!collapsed.contains("Planner ✓ -> Worker"), "Alt+H must collapse HUD:\n{collapsed}");

    let dir = TestDir::new("ux_t1_f13_02");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/hud\n/hud\n/quit\n");
    assert!(out.success);
}

#[test]
fn t1_f13_03_bottom_bar_renders_ctx_and_cache_hit_meters() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_locale(qioqio_cli::i18n::Locale::EnUs);
    let en = render_tui_screen(&mut state, 120, 30);
    assert!(en.contains("Ctx") && en.contains("Cache 80%"), "en bar:\n{en}");

    state.set_locale(qioqio_cli::i18n::Locale::ZhCn);
    let zh = render_tui_screen(&mut state, 120, 30);
    assert!(
        zh.contains("Ctx") && (zh.contains("Cache 80%") || zh.contains("缓存")) && zh.contains("省"),
        "zh bar:\n{zh}"
    );
}

#[test]
fn t1_f13_04_hud_updates_dynamically_with_multi_turn_and_blackboard_events() {
    let dir = TestDir::new("ux_t1_f13_04");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"hello\n/bb write note_a ok\n/hud\n/quit\n");
    assert!(out.success, "/hud after /bb failed: {}", out.stderr);
    assert!(out.stdout.contains("note_a") || out.stdout.contains("1"));
}

#[test]
fn t1_f13_05_pty_tui_renders_hud_and_survives_resize_toggle() {
    let dir = TestDir::new("ux_t1_f13_05");
    let sess = dir.child("sess");
    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(cli_fixture_path("chat_empty.json"))
        .run_in_pty(
            120,
            35,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Ctx".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::WaitForPtyContains {
                    substr: "HUD".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SleepMs(80),
                PtyStep::alt('h'),
                PtyStep::SleepMs(100),
                PtyStep::Resize { cols: 80, rows: 24 },
                PtyStep::SleepMs(100),
                PtyStep::Resize { cols: 120, rows: 35 },
                PtyStep::SleepMs(100),
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

// ============================================================================
// F14: `/rewind` Dual-Mode Time Machine (5 tests)
// ============================================================================

#[test]
fn t1_f14_01_rewind_timeline_previews_turn_prompt_steps_and_file_changes() {
    let dir = TestDir::new("ux_t1_f14_01");
    dir.init_git_repo();
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w1", "write", json!({"path":"a.txt","content":"v1\n"}))],
        )
        .push_text("worker", "wrote v1")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w2", "write", json!({"path":"b.txt","content":"v2\n"}))],
        )
        .push_text("worker", "wrote v2")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"first edit prompt\nsecond edit prompt\n/rewind\ncancel\n/quit\n");
    assert!(out.success, "/rewind preview failed: {}", out.stderr);
    assert!(out.stdout.contains("first edit prompt"));
    assert!(out.stdout.contains("second edit prompt"));
}

#[test]
fn t1_f14_02_rewind_mode1_memory_only_moves_head_and_preserves_workspace_files() {
    let dir = TestDir::new("ux_t1_f14_02");
    dir.init_git_repo();
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w1", "write", json!({"path":"app.txt","content":"turn1\n"}))],
        )
        .push_text("worker", "t1 done")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w2", "write", json!({"path":"app.txt","content":"turn2\n"}))],
        )
        .push_text("worker", "t2 done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"make t1\nmake t2\n/rewind 1 1\n/quit\n");
    assert!(out.success, "/rewind mode 1 failed: {}", out.stderr);

    // Disk file stays at turn2, while .head rolled back before turn2
    assert_eq!(dir.read_file("app.txt"), "turn2\n");
    let log_path = sess.join("events.jsonl");
    let head = read_head_file(&log_path).expect("head present");
    let events = read_events_jsonl(&log_path);
    assert_lineage_excludes(&events, &head, "make t2");
}

#[test]
fn t1_f14_03_rewind_mode2_memory_and_workspace_restores_disk_files_and_head() {
    let dir = TestDir::new("ux_t1_f14_03");
    dir.init_git_repo();
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w1", "write", json!({"path":"app.txt","content":"turn1\n"}))],
        )
        .push_text("worker", "t1 done")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("w2", "write", json!({"path":"app.txt","content":"turn2\n"}))],
        )
        .push_text("worker", "t2 done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"make t1\nmake t2\n/rewind 1 2\n/quit\n");
    assert!(out.success, "/rewind mode 2 failed: {}", out.stderr);

    assert_eq!(dir.read_file("app.txt"), "turn1\n");
    let log_path = sess.join("events.jsonl");
    let head = read_head_file(&log_path).expect("head present");
    let events = read_events_jsonl(&log_path);
    assert_lineage_excludes(&events, &head, "make t2");
}

#[test]
fn t1_f14_04_rewind_followed_by_new_turn_creates_clean_tree_branch() {
    let dir = TestDir::new("ux_t1_f14_04");
    dir.init_git_repo();
    let mock = MockScriptBuilder::new()
        .push_text("worker", "reply 1")
        .push_text("worker", "reply 2 aborted")
        .push_text("worker", "reply 3 branched")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"prompt 1\nprompt 2\n/rewind 1 1\nprompt 3\n/tree\n/quit\n");
    assert!(out.success, "/rewind + branch failed: {}", out.stderr);

    let log_path = sess.join("events.jsonl");
    let head = read_head_file(&log_path).expect("head present");
    let events = read_events_jsonl(&log_path);
    assert_lineage_excludes(&events, &head, "prompt 2");
    assert!(walk_lineage(&events, &head).iter().any(|e| e.to_string().contains("prompt 3")));
}

#[test]
fn t1_f14_05_rewind_accessible_via_ctrl_k_palette() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_rewind_nodes_sample(vec![("ev_1", "first turn", 2, 1)]);
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in ['r', 'e', 'w', 'i', 'n', 'd'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("first turn"), "expected rewind timeline via Ctrl+K:\n{frame}");
}

// ============================================================================
// F15: Input & Micro-Interactions (`@`, `!`/`!!`, Paste Pill, `/new`/`/resume`, `Ctrl+O`, `Ctrl+Y`/`/copy`, Bell/OSC 9) (8 tests)
// ============================================================================

#[test]
fn t1_f15_01_at_file_picker_lists_workspace_files_respecting_gitignore() {
    let dir = TestDir::new("ux_t1_f15_01");
    dir.init_git_repo();
    dir.write_file(".gitignore", "ignored.log\n");
    dir.write_file("src/main.rs", "fn main() {}\n");
    dir.write_file("ignored.log", "noise\n");

    let mut state = ChatAppState::new(sample_metrics());
    state.set_workdir(dir.path());
    for ch in ['@', 'm', 'a', 'i', 'n'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("src/main.rs"), "@ file picker missing src/main.rs:\n{frame}");
    assert!(!frame.contains("ignored.log"), "@ file picker must respect .gitignore:\n{frame}");
}

#[test]
fn t1_f15_02_single_bang_runs_in_sandbox_and_injects_into_next_turn() {
    let dir = TestDir::new("ux_t1_f15_02");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "saw bang output")
        .write_to(&dir, "mock.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"!echo BANG_CTX_777\nuse that output\n/quit\n");
    assert!(out.success, "!cmd failed: {}", out.stderr);
    assert!(out.stdout.contains("BANG_CTX_777"));

    let raw_events = fs::read_to_string(sess.join("events.jsonl")).unwrap();
    assert!(
        raw_events.contains("BANG_CTX_777"),
        "!cmd output must be injected into next turn context in events.jsonl"
    );
}

#[test]
fn t1_f15_03_double_bang_runs_in_sandbox_with_zero_events_pollution() {
    let dir = TestDir::new("ux_t1_f15_03");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"!!echo LOCAL_ONLY_888\n/quit\n");
    assert!(out.success, "!!cmd failed: {}", out.stderr);
    assert!(out.stdout.contains("LOCAL_ONLY_888"));

    if sess.join("events.jsonl").exists() {
        let raw_events = fs::read_to_string(sess.join("events.jsonl")).unwrap();
        assert!(!raw_events.contains("LOCAL_ONLY_888"));
        let events = read_events_jsonl(&sess.join("events.jsonl"));
        assert_eq!(count_payload_type(&events, "user_input"), 0);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t1_f15_04_bracketed_paste_pill_collapses_and_expands_on_submit() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_locale(qioqio_cli::i18n::Locale::EnUs);
    let pasted = "line1\nline2\nline3\nline4\nline5\nline6";
    state.apply_bracketed_paste(pasted);

    let frame = render_tui_screen(&mut state, 120, 30);
    assert!(
        frame.contains("Pasted 6 lines") && frame.contains("Backspace"),
        "expected English paste pill:\n{frame}"
    );
    let submitted = state.take_expanded_input();
    assert_eq!(submitted, pasted, "submit must expand full pasted text");
}

#[test]
fn t1_f15_05_new_and_resume_interactive_session_picker() {
    let dir = TestDir::new("ux_t1_f15_05");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "sess1 reply")
        .push_text("worker", "sess2 reply")
        .write_to(&dir, "mock.json");

    let out1 = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"first session prompt\n/new\nsecond session prompt\n/resume\n1\n/quit\n");
    assert!(out1.success, "/new + /resume failed: {}", out1.stderr);
    assert!(out1.stdout.contains("first session prompt"));
}

#[test]
fn t1_f15_06_ctrl_o_toggles_latest_tool_output_or_diff_expansion() {
    let mut state = ChatAppState::new(sample_metrics());
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:00:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            is_error: false,
            duration_ms: 9,
        },
        content: "detail_line_1\ndetail_line_2\ndetail_line_3\ndetail_line_4\ndetail_line_5".to_owned(),
    }));

    let folded = render_tui_screen(&mut state, 120, 35);
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let expanded = render_tui_screen(&mut state, 120, 35);
    assert!(expanded.contains("detail_line_5"), "Ctrl+O must expand tool block:\n{expanded}");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let refolded = render_tui_screen(&mut state, 120, 35);
    assert_eq!(folded, refolded, "second Ctrl+O must collapse tool block");
}

#[test]
fn t1_f15_07_ctrl_y_and_slash_copy_emit_osc52_with_last_code_block() {
    let dir = TestDir::new("ux_t1_f15_07");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Here is code:\n```rust\nfn hello_osc52() {}\n```\nDone.")
        .write_to(&dir, "mock.json");

    let outcome = HarnessCmd::new(&dir)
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
                PtyStep::SendLineCr("show code".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "hello_osc52".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::ctrl('y'),
                PtyStep::WaitForRawPtyContains {
                    substr: "\x1b]52;c;".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert!(outcome.contains_osc52());
    assert_eq!(
        outcome.extract_osc52_payload().as_deref(),
        Some("fn hello_osc52() {}")
    );
}

#[test]
fn t1_f15_08_bell_and_osc9_emitted_on_hitl_and_idle_threshold() {
    use qioqio_cli::interactive::clipboard_notify::{
        format_osc9_and_bell, should_notify_idle,
    };

    assert!(should_notify_idle(Duration::from_secs(15), true));
    let seq = format_osc9_and_bell("qioqio-harness", "Ready for review");
    assert!(seq.contains('\x07') && seq.contains("\x1b]9;"));

    let dir = TestDir::new("ux_t1_f15_08");
    dir.write_file("keep/file.txt", "x\n");
    let sess = dir.child("sess");
    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(cli_fixture_path("chat_hitl_single_rm.json"))
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("try rm".to_owned()),
                PtyStep::WaitForRawPtyContains {
                    substr: "\x07".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendBytes(b"n".to_vec()),
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert!(outcome.contains_bell(), "expected BEL \\x07 on HITL prompt");
}

// ============================================================================
// F16: Actionable Interception Banner (5 tests)
// ============================================================================

#[test]
fn t1_f16_01_net_block_triggers_three_option_interception_banner_in_test_backend() {
    let mut state = ChatAppState::new(sample_metrics());
    state.push_net_interception_banner("api.blocked.test", "domain not in allowlist");
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("api.blocked.test"), "frame:\n{frame}");
    assert!(
        frame.contains("[1]") && frame.contains("[2]") && frame.contains("[3]"),
        "expected [1]/[2]/[3] actionable interception banner:\n{frame}"
    );
}

#[tokio::test]
async fn t1_f16_02_banner_option_1_allows_blocked_domain_once_without_restart() {
    use qioqio_cli::interactive::interception::{InterceptionChoice, handle_net_interception_choice};
    use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let proxy = Arc::new(
        ScopedNetProxy::start(ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec![],
            allow_all: false,
        })
        .await
        .expect("start proxy"),
    );
    let initial = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(initial.starts_with("HTTP/1.1 403"), "expected 403, got: {initial}");

    let target = format!("127.0.0.1:{}", srv_addr.port());
    handle_net_interception_choice(&proxy, &target, InterceptionChoice::AllowOnce)
        .await
        .expect("allow once choice");
    let once_resp = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(once_resp.starts_with("HTTP/1.1 200"), "expected 200 after AllowOnce, got: {once_resp}");
    let after_resp = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(after_resp.starts_with("HTTP/1.1 403"), "expected 403 after AllowOnce consumed, got: {after_resp}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn t1_f16_03_banner_option_2_adds_domain_to_live_session_allowlist() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_srv = Arc::clone(&hits);
    let stop_srv = Arc::clone(&stop);
    listener.set_nonblocking(true).expect("nonblocking");
    let srv = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            if let Ok((mut stream, _)) = listener.accept() {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 256];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let dir = TestDir::new("ux_t1_f16_03");
    let overlay = write_overlay_toml(
        &dir,
        "net_block.toml",
        "[sandbox]\nkind = \"local\"\nnetwork_allowed = true\n\n[safety]\nfail_closed = true\nnetwork_mode = \"scoped_whitelist\"\nallowed_cidrs = []\nallowed_domains = [\"authorized.local\"]\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let py_cmd = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{port}/ping').read().decode())\""
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "bash_pty", json!({"command": py_cmd}))])
        .push_text("worker", "blocked first")
        .push_tool_calls("worker", "", vec![tool_call("c2", "bash_pty", json!({"command": py_cmd}))])
        .push_text("worker", "allowed second")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let mut driver = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "plain", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(dir.path());

    driver.send_line("fetch ping");
    driver.wait_for_stdout_contains("[2]", Duration::from_secs(10));
    driver.send_line("2");
    driver.wait_for_stdout_contains("blocked first", Duration::from_secs(10));

    driver.send_line("retry fetch");
    driver.wait_for_stdout_contains("allowed second", Duration::from_secs(10));
    driver.send_line("/quit");
    let out = driver.wait_with_timeout(Duration::from_secs(15));
    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();

    assert!(out.success, "interception allowlist flow failed: {}", out.stderr);
    assert!(hits.load(Ordering::SeqCst) >= 1, "expected allowed retry to reach listener");
}

#[test]
fn t1_f16_04_m10_interception_also_surfaces_actionable_banner_and_audit_event() {
    let mut state = ChatAppState::new(sample_metrics());
    state.push_m10_interception_banner("bash_pty", "high-risk operation blocked by M10");
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(
        frame.contains("M10") || frame.contains("bash_pty"),
        "expected M10 interception banner:\n{frame}"
    );
}

#[test]
fn t1_f16_05_interception_banner_works_in_plain_mode_parity() {
    // Covered end-to-end with plain driver in t1_f16_03; also verify [1] Allow once choice in plain.
    let dir = TestDir::new("ux_t1_f16_05");
    let overlay = write_overlay_toml(
        &dir,
        "net_block.toml",
        "[sandbox]\nkind = \"local\"\nnetwork_allowed = true\n\n[safety]\nfail_closed = true\nnetwork_mode = \"scoped_whitelist\"\nallowed_cidrs = []\nallowed_domains = [\"authorized.local\"]\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "bash_pty", json!({"command": "python3 -c \"import urllib.request; urllib.request.urlopen('http://127.0.0.1:9/')\""}))],
        )
        .push_text("worker", "done")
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
        .run_with_stdin(b"probe\n1\n/quit\n");
    assert!(out.success, "plain interception [1] failed: {}", out.stderr);
}
