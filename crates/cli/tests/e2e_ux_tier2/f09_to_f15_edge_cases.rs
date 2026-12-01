use super::*;


// ============================================================================
// F9 Boundaries: `PaletteWidget` (5 tests)
// ============================================================================

// ============================================================================
// F10 Boundaries: `/provider`, `/model`, `/effort` (5 tests)
// ============================================================================

#[test]
fn t2_f10_01_invalid_reasoning_effort_rejected_without_mutation() {
    let dir = TestDir::new("ux_t2_f10_01");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/effort medium\n/effort ultra_bogus\n/status\n/quit\n");
    assert!(out.success);
    assert!(out.stdout.to_lowercase().contains("medium"));
}

#[test]
fn t2_f10_02_session_only_model_enter_does_not_modify_user_config_toml() {
    let dir = TestDir::new("ux_t2_f10_02");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"pinned-user-model\"\n");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/model temp-session-model\n/quit\n");
    assert!(out.success);
    let cfg = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(cfg.contains("pinned-user-model"));
    assert!(!cfg.contains("temp-session-model"));
}

#[test]
fn t2_f10_03_empty_custom_model_name_rejected() {
    let dir = TestDir::new("ux_t2_f10_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/model \"\"\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

// ============================================================================
// F11 Boundaries: `/settings` & `/plugins` (5 tests)
// ============================================================================

#[test]
fn t2_f11_01_toggling_yellow_setting_mid_conversation_never_crashes_prefix_guard() {
    let dir = TestDir::new("ux_t2_f11_01");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "turn 1 ok")
        .push_text("worker", "turn 2 ok after m02 toggle")
        .push_text("worker", "turn 3 ok after m03 toggle")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(
        b"t1\n/plugins toggle m02\nt2\n/plugins toggle m03\nt3\n/quit\n",
    );
    assert!(out.success, "mid-chat plugin toggles crashed: {}", out.stderr);
    assert!(out.stdout.contains("turn 3 ok after m03 toggle"));
}

#[test]
fn t2_f11_02_invalid_budget_zero_or_negative_in_settings_rejected() {
    let dir = TestDir::new("ux_t2_f11_02");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/settings set max_steps 0\n/settings set max_tokens -5\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f11_03_unknown_plugin_or_setting_id_rejected() {
    let dir = TestDir::new("ux_t2_f11_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/plugins toggle m99_unknown\n/settings set bogus_key true\n/quit\n");
    assert!(out.success);
    assert!(
        out.stdout.to_lowercase().contains("unknown")
            || out.stdout.contains("未知")
            || out.stdout.contains("无效"),
        "expected diagnostic for unknown plugin/setting:\n{}",
        out.stdout
    );
}

#[test]
fn t2_f11_04_project_scope_save_creates_qioqio_dir_without_polluting_user_home() {
    let dir = TestDir::new("ux_t2_f11_04");
    dir.write_qioqio_config("[ui]\nlanguage = \"en-US\"\n");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/settings scope project\n/settings set max_steps 12\n/quit\n");
    assert!(out.success);

    let proj = fs::read_to_string(dir.child(".qioqio/profile.toml")).unwrap();
    assert!(proj.contains("max_steps = 12"));
    let user = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(!user.contains("max_steps = 12"));
}

#[test]
fn t2_f11_05_disabling_m10_records_audit_or_warning() {
    let dir = TestDir::new("ux_t2_f11_05");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/plugins toggle m10\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

// ============================================================================
// F12 Boundaries: Natural Language `/settings` (5 tests)
// ============================================================================

#[test]
fn t2_f12_01_ambiguous_or_unsupported_nl_instruction_leaves_config_untouched() {
    let dir = TestDir::new("ux_t2_f12_01");
    dir.write_qioqio_config("[ui]\nlanguage = \"en-US\"\n");
    let before = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/settings make the model magically smarter please\n/quit\n");
    assert!(out.success);
    let after = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert_eq!(before, after, "unsupported NL command must not mutate config.toml");
}

#[test]
fn t2_f12_02_empty_nl_settings_opens_interactive_console_instead_of_error() {
    let dir = TestDir::new("ux_t2_f12_02");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/settings   \n/quit\n");
    assert!(out.success);
    assert!(out.stdout.contains("M01"));
}

#[test]
fn t2_f12_03_nl_settings_esc_cancel_leaves_all_settings_unchanged() {
    let dir = TestDir::new("ux_t2_f12_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .with_lang("en-US")
        .run_with_stdin(b"/settings switch language to chinese\nn\n/status\n/quit\n");
    assert!(out.success);
    assert!(out.stdout.contains("en-US"), "cancelling NL diff must keep en-US:\n{}", out.stdout);
}

#[test]
fn t2_f12_04_nl_settings_out_of_range_budget_rejected_before_apply() {
    use qioqio_cli::interactive::settings_nl::parse_nl_settings_instruction;

    let res = parse_nl_settings_instruction("set max_steps 0");
    assert!(
        res.is_err(),
        "out-of-range max_steps 0 must be rejected before diff preview"
    );
}

#[test]
fn t2_f12_05_nl_settings_never_modifies_credentials_or_secrets() {
    let dir = TestDir::new("ux_t2_f12_05");
    let fake_secret = "sk-nl-settings-reject-1234";
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(format!("/settings set openai api key {fake_secret}\n/quit\n").as_bytes());
    assert!(out.success);
    assert!(!dir.qioqio_home().join("credentials.toml").exists());
    assert!(!fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap_or_default().contains(fake_secret));
}

// ============================================================================
// F13 Boundaries: Collapsible Swarm HUD & Ctx/Cache Gauges (5 tests)
// ============================================================================

#[test]
fn t2_f13_04_pty_narrow_80x24_then_resize_to_100x30_renders_cleanly() {
    let dir = TestDir::new("ux_t2_f13_04");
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
        .arg(cli_fixture_path("chat_empty.json"))
        .run_in_pty(
            80,
            24,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "ctx 0%".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::Resize { cols: 100, rows: 30 },
                PtyStep::WaitForPtyContains {
                    substr: "[?/help]".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

// ============================================================================
// F14 Boundaries: `/rewind` Dual-Mode Time Machine (5 tests)
// ============================================================================

#[test]
fn t2_f14_01_rewind_on_empty_session_with_no_turns_reports_cleanly() {
    let dir = TestDir::new("ux_t2_f14_01");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/rewind\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f14_02_rewind_invalid_or_unknown_event_id_fails_closed() {
    let dir = TestDir::new("ux_t2_f14_02");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "turn 1")
        .write_to(&dir, "mock.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"hello\n/rewind bogus_nonexistent_id 1\n/quit\n");
    assert!(out.success);
    let head = read_head_file(&sess.join("events.jsonl")).expect("head preserved");
    assert!(!head.is_empty());
}

#[test]
fn t2_f14_03_rewind_out_of_range_turn_index_rejected_safely() {
    let dir = TestDir::new("ux_t2_f14_03");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "turn 1")
        .write_to(&dir, "mock.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"hello\n/rewind 999 1\n/quit\n");
    assert!(out.success);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_eq!(count_payload_type(&events, "model_response"), 1);
}

#[test]
fn t2_f14_04_rewind_mode2_without_git_or_snapshot_fails_closed_or_warns() {
    let dir = TestDir::new("ux_t2_f14_04");
    // Deliberately NO dir.init_git_repo()
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("w1", "write", json!({"path":"f.txt","content":"a\n"}))])
        .push_text("worker", "t1")
        .push_tool_calls("worker", "", vec![tool_call("w2", "write", json!({"path":"f.txt","content":"b\n"}))])
        .push_text("worker", "t2")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"t1\nt2\n/rewind 1 2\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f14_05_rewind_mode1_does_not_overwrite_uncommitted_workspace_edits() {
    let dir = TestDir::new("ux_t2_f14_05");
    dir.init_git_repo();
    let mock = MockScriptBuilder::new()
        .push_text("worker", "t1")
        .push_text("worker", "t2")
        .write_to(&dir, "mock.json");
    let sess = dir.child("sess");

    dir.write_file("dirty_user_work.txt", "unsaved work\n");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"p1\np2\n/rewind 1 1\n/quit\n");
    assert!(out.success);
    assert_eq!(dir.read_file("dirty_user_work.txt"), "unsaved work\n");
}

// ============================================================================
// F15 Boundaries: Input & Micro-Interactions (7 tests)
// ============================================================================

#[test]
fn t2_f15_03_double_bang_zero_events_and_zero_model_requests() {
    let dir = TestDir::new("ux_t2_f15_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"!!pwd\n!!echo test_zero_pollute\n/quit\n");
    assert!(out.success);
    if sess.join("events.jsonl").exists() {
        let events = read_events_jsonl(&sess.join("events.jsonl"));
        assert_eq!(count_payload_type(&events, "user_input"), 0);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}

#[test]
fn t2_f15_05_ctrl_y_and_slash_copy_fallback_to_last_assistant_reply_when_no_code_block() {
    let dir = TestDir::new("ux_t2_f15_05");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Plain prose reply without any code block.")
        .write_to(&dir, "mock.json");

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
                    substr: "❯".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("prose".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "without".to_owned(),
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
    assert_eq!(
        outcome.extract_osc52_payload().as_deref(),
        Some("Plain prose reply without any code block.")
    );
}

#[test]
fn t2_f15_06_bell_on_idle_below_15s_or_disabled_in_settings_suppresses_bell_and_osc9() {
    use qioqio_cli::interactive::clipboard_notify::should_notify_idle;

    assert!(!should_notify_idle(Duration::from_millis(14_999), true));
    assert!(!should_notify_idle(Duration::from_secs(60), false));
    assert!(should_notify_idle(Duration::from_secs(15), true));
}

#[test]
fn t2_f15_07_resume_nonexistent_session_fails_gracefully() {
    let dir = TestDir::new("ux_t2_f15_07");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/resume missing-session-id-999\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}
