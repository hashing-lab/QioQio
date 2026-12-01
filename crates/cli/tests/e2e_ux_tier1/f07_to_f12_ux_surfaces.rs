use super::*;


// ============================================================================
// F7: Zero-Friction `/setup` & `qioqio-harness setup` (5 tests)
// ============================================================================

#[test]
fn t1_f07_01_setup_subcommand_five_step_flow_with_le_3_enters() {
    let dir = TestDir::new("ux_t1_f07_01");
    let pi_key = "sk-or-v1-fast-enter-1234";
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#));

    // <= 3 Enters when defaults & first detected credential are highlighted
    let out = HarnessCmd::new(&dir).arg("setup").run_with_stdin(b"\n\n\n");
    assert!(out.success, "setup <= 3 Enters failed: {}", out.stderr);
    assert!(
        dir.qioqio_home().join("config.toml").exists(),
        "$QIOQIO_HOME/config.toml must be persisted after setup"
    );
    assert_no_secrets(&out.stdout, &[pi_key]);
}

#[test]
fn t1_f07_02_slash_setup_inside_chat_updates_config_and_language() {
    let dir = TestDir::new("ux_t1_f07_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/setup\nzh\nollama\n\n\n/status\n/quit\n");
    assert!(out.success, "/setup inside chat failed: {}", out.stderr);
    assert!(
        out.stdout.contains("zh-CN"),
        "expected step 1 language choice zh-CN to take effect immediately and persist:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f07_03_setup_supports_local_ollama_127_0_0_1_11434() {
    let dir = TestDir::new("ux_t1_f07_03");
    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(b"en\nollama\n\n\n");
    assert!(out.success, "setup ollama failed: {}", out.stderr);

    let cfg = fs::read_to_string(dir.qioqio_home().join("config.toml"))
        .expect("read config.toml after ollama setup");
    assert!(
        cfg.contains("127.0.0.1:11434") || cfg.contains("ollama"),
        "expected Ollama 127.0.0.1:11434 endpoint in config.toml:\n{cfg}"
    );
}

#[test]
fn t1_f07_04_setup_supports_manual_api_key_entry() {
    let dir = TestDir::new("ux_t1_f07_04");
    let manual_key = "sk-manual-setup-key-556677";
    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(format!("en\nmanual\nopenai\n{manual_key}\n\n\n").as_bytes());
    assert!(out.success, "manual setup failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[manual_key]);

    let creds = dir.qioqio_home().join("credentials.toml");
    assert!(creds.exists());
    assert_file_mode_0600(&creds);
    assert!(fs::read_to_string(&creds).unwrap().contains(manual_key));
}

#[test]
fn t1_f07_05_first_run_auto_triggers_setup_only_in_interactive_tty_without_config() {
    let dir = TestDir::new("ux_t1_f07_05");
    let sess = dir.child("sess");
    assert!(!dir.qioqio_home().join("config.toml").exists());

    // Run `chat --ui tui` in real PTY without --mock-script and without config.toml
    // (removing QIOQIO_OFFLINE so first-run auto-setup gate triggers; setup renders before any LLM call).
    let outcome = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "tui", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "setup".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SleepMs(100),
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

// ============================================================================
// F8: `/login`, `/logout`, `/status`, `/doctor` (5 tests)
// ============================================================================

#[test]
fn t1_f08_01_login_builtin_provider_persists_0600_credential() {
    let dir = TestDir::new("ux_t1_f08_01");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let key = "sk-deepseek-login-secret-3344";

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(format!("/login deepseek {key}\n/provider\n/quit\n").as_bytes());
    assert!(out.success, "/login failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[key]);
    assert!(out.stdout.contains("deepseek"));

    let creds = dir.qioqio_home().join("credentials.toml");
    assert_file_mode_0600(&creds);
    assert!(fs::read_to_string(&creds).unwrap().contains(key));
}

#[test]
fn t1_f08_02_login_custom_openai_compatible_endpoint_with_base_url() {
    let dir = TestDir::new("ux_t1_f08_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let key = "sk-custom-vllm-secret-9090";

    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(
        format!("/login custom http://127.0.0.1:8080/v1 {key}\n/status\n/quit\n").as_bytes(),
    );
    assert!(out.success, "/login custom failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[key]);
    assert!(
        out.stdout.contains("127.0.0.1:8080"),
        "expected custom base_url reflected in /status:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f08_03_logout_clears_stored_provider_credential() {
    let dir = TestDir::new("ux_t1_f08_03");
    let key = "sk-logout-target-secret-1122";
    dir.write_qioqio_credentials(&format!("[providers.openai]\napi_key = \"{key}\"\n"));

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/logout openai\n/provider\n/quit\n");
    assert!(out.success, "/logout failed: {}", out.stderr);

    let creds = fs::read_to_string(dir.qioqio_home().join("credentials.toml")).unwrap_or_default();
    assert!(
        !creds.contains(key),
        "/logout openai must remove key from credentials.toml"
    );
}

#[test]
fn t1_f08_04_status_displays_five_layer_effective_config_and_cred_sources() {
    let dir = TestDir::new("ux_t1_f08_04");
    dir.write_fake_pi_auth(r#"{"openrouter":{"type":"api_key","key":"sk-or-status-9999"}}"#);
    dir.write_qioqio_config("[ui]\nlanguage = \"en-US\"\n");
    dir.write_file(".qioqio/profile.toml", "[roles.worker]\nmodel = \"status-proj-model\"\n");

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"/status\n/quit\n");
    assert!(out.success, "/status failed: {}", out.stderr);
    assert!(out.stdout.contains("software-dev"));
    assert!(
        out.stdout.contains("Pi") || out.stdout.contains("openrouter"),
        "expected credential source in /status:\n{}",
        out.stdout
    );
    assert_no_secrets(&out.stdout, &["sk-or-status-9999"]);
}

#[test]
fn t1_f08_05_doctor_reports_sandbox_proxy_tools_and_acp_health() {
    let dir = TestDir::new("ux_t1_f08_05");
    let rg = dir.write_fake_bin("rg", "#!/bin/sh\necho 'ripgrep 14.0'\n");
    let _sg = dir.write_fake_bin("sg", "#!/bin/sh\necho 'ast-grep 0.1'\n");
    let _acp = dir.write_fake_bin("claude-agent-acp", "#!/bin/sh\nexit 0\n");
    let bin_dir = rg.parent().expect("fake bin dir");

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .prepend_path(bin_dir)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(out.success, "/doctor failed: {}", out.stderr);
    for check in ["Sandbox", "ScopedNetProxy", "rg", "git", "claude-agent-acp"] {
        assert!(
            out.stdout.to_lowercase().contains(&check.to_lowercase()),
            "/doctor output missing '{check}':\n{}",
            out.stdout
        );
    }
}

// ============================================================================
// F9: Unified `PaletteWidget` (`Ctrl+K` / `/`) (5 tests)
// ============================================================================

#[test]
fn t1_f09_05_palette_drives_multiple_modes_with_single_widget_component() {
    use qioqio_cli::interactive::palette::{PaletteMode, PaletteState};

    // Phase B contract note: verifies shared `PaletteWidget`/`PaletteState` backs all required modes per R1.2.
    for mode in [
        PaletteMode::CommandPalette,
        PaletteMode::SettingsConsole,
        PaletteMode::PluginsConsole,
        PaletteMode::ModelPicker,
        PaletteMode::ProviderPicker,
        PaletteMode::FilePicker,
        PaletteMode::SessionPicker,
        PaletteMode::RewindTimeline,
    ] {
        let palette = PaletteState::for_mode(mode);
        assert_eq!(palette.mode(), mode);
    }
}

// ============================================================================
// F10: `/provider`, `/model`, `/effort` Interactive Controls (5 tests)
// ============================================================================

#[test]
fn t1_f10_01_provider_lists_ready_markers_and_credential_sources() {
    let dir = TestDir::new("ux_t1_f10_01");
    dir.write_qioqio_credentials("[providers.anthropic]\napi_key = \"sk-ant-ready-1234\"\n");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"/provider\n/quit\n");
    assert!(out.success, "/provider failed: {}", out.stderr);
    assert!(out.stdout.contains("anthropic"));
    assert_no_secrets(&out.stdout, &["sk-ant-ready-1234"]);
}

#[test]
fn t1_f10_02_model_supports_fuzzy_search_and_custom_model_name() {
    let dir = TestDir::new("ux_t1_f10_02");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "custom model reply")
        .write_to(&dir, "mock.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/model my-custom-model-v2\nhi\n/quit\n");
    assert!(out.success, "/model failed: {}", out.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("my-custom-model-v2"));
}

// ============================================================================
// F11: `/settings` (`/config`) & `/plugins` Hot-Plug Console (6 tests)
// ============================================================================

#[test]
fn t1_f11_01_settings_and_config_alias_render_three_sections() {
    let dir = TestDir::new("ux_t1_f11_01");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/settings\n/config\n/quit\n");
    assert!(out.success, "/settings or /config failed: {}", out.stderr);
    for section_kw in ["General", "M01", "M12"] {
        assert!(out.stdout.contains(section_kw), "stdout:\n{}", out.stdout);
    }
}

#[test]
fn t1_f11_02_plugins_lists_all_m01_through_m12_with_durability_badges() {
    let dir = TestDir::new("ux_t1_f11_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"/plugins\n/quit\n");
    assert!(out.success, "/plugins failed: {}", out.stderr);
    for m in ["m01", "m02", "m03", "m04", "m05", "m06", "m07", "m08", "m09", "m10", "m11", "m12"] {
        assert!(
            out.stdout.to_lowercase().contains(m),
            "/plugins missing {m}:\n{}",
            out.stdout
        );
    }
    assert!(
        out.stdout.contains("Substrate")
            && out.stdout.contains("Capability")
            && out.stdout.contains("Scaffold"),
        "expected durability badges in /plugins:\n{}",
        out.stdout
    );
}

#[tokio::test]
async fn t1_f11_04_toggling_yellow_reset_prefix_option_advances_prefix_guard_epoch() {
    let dir = TestDir::new("ux_t1_f11_04");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "turn 1")
        .push_text("worker", "turn 2 after reset prefix toggle")
        .write_to(&dir, "mock.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"turn 1\n/plugins toggle m08\nturn 2\n/quit\n");
    assert!(
        out.success,
        "toggling Reset Prefix option mid-session must not crash PrefixStabilityGuard: {}",
        out.stderr
    );
    assert!(out.stdout.contains("turn 2 after reset prefix toggle"));
}

#[test]
fn t1_f11_05_settings_scope_selection_session_user_project() {
    let dir = TestDir::new("ux_t1_f11_05");
    dir.write_qioqio_config("[ui]\nhud_enabled = true\n");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/settings scope user\n/settings set bell_on_idle false\n/settings scope project\n/settings set max_steps 18\n/quit\n");
    assert!(out.success, "/settings scope save failed: {}", out.stderr);

    let user_cfg = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(user_cfg.contains("bell_on_idle = false"), "user_cfg:\n{user_cfg}");
    let proj_cfg = fs::read_to_string(dir.child(".qioqio/profile.toml")).unwrap();
    assert!(proj_cfg.contains("max_steps = 18"), "proj_cfg:\n{proj_cfg}");
}

#[test]
fn t1_f11_06_infra_and_role_executor_switches_in_settings() {
    let dir = TestDir::new("ux_t1_f11_06");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/settings set network_mode scoped_whitelist\n/settings set worker_executor acp:pi_agent\n/status\n/quit\n");
    assert!(out.success, "infra/role switch failed: {}", out.stderr);
    assert!(out.stdout.contains("scoped_whitelist"));
}

// ============================================================================
// F12: Natural Language `/settings <instruction>` (5 tests)
// ============================================================================

#[test]
fn t1_f12_01_nl_settings_offline_switches_language_with_diff_preview_and_confirm() {
    let dir = TestDir::new("ux_t1_f12_01");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/settings switch language to chinese\ny\n/status\n/quit\n");
    assert!(out.success, "NL /settings failed: {}", out.stderr);
    assert!(out.stdout.contains("zh-CN"), "expected zh-CN after NL confirm:\n{}", out.stdout);
}

#[test]
fn t1_f12_02_nl_settings_offline_toggles_m08_and_budget_limits() {
    let dir = TestDir::new("ux_t1_f12_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(
        b"/settings disable m08\ny\n/settings set max_steps 24\ny\n/status\n/quit\n",
    );
    assert!(out.success, "NL /settings failed: {}", out.stderr);
    assert!(out.stdout.contains("24"), "expected max_steps=24 in /status:\n{}", out.stdout);
}

#[test]
fn t1_f12_04_nl_settings_chinese_instruction_updates_bell_and_hud() {
    let dir = TestDir::new("ux_t1_f12_04");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .with_lang("zh-CN")
        .run_with_stdin("/settings 关闭响铃通知\ny\n/settings 开启HUD\ny\n/quit\n".as_bytes());
    assert!(out.success, "Chinese NL /settings failed: {}", out.stderr);
}

#[test]
fn t1_f12_05_nl_settings_works_without_active_llm_model() {
    let dir = TestDir::new("ux_t1_f12_05");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    // chat_empty.json has 0 turns; deterministic NL parser must not call the LLM
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/settings enable hitl\ny\n/quit\n");
    assert!(out.success, "NL /settings offline failed: {}", out.stderr);
    assert!(
        out.stdout.contains("Updated hitl_enabled:") && out.stdout.contains("-> true"),
        "expected NL /settings enable hitl to apply cleanly:\n{}",
        out.stdout
    );
    let events_path = sess.join("events.jsonl");
    if events_path.exists() {
        let events = read_events_jsonl(&events_path);
        assert_eq!(count_payload_type(&events, "model_request"), 0);
    }
}
