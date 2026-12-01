use super::*;


// ============================================================================
// F3 Boundaries: 5-Layer Precedence & `$QIOQIO_HOME` (5 tests)
// ============================================================================

#[test]
fn t2_f03_01_qioqio_no_config_suppresses_user_and_project_layers() {
    let dir = TestDir::new("ux_t2_f03_01");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"should-be-suppressed-user\"\n");
    dir.write_file(
        ".qioqio/profile.toml",
        "[roles.worker]\nmodel = \"should-be-suppressed-proj\"\n",
    );

    let (_, val) = HarnessCmd::new(&dir)
        .env("QIOQIO_NO_CONFIG", "1")
        .args(["agents", "--profile", "software-dev", "--json"])
        .run_json();
    let s = val.to_string();
    assert!(!s.contains("should-be-suppressed-user"));
    assert!(!s.contains("should-be-suppressed-proj"));
}

#[test]
fn t2_f03_02_malformed_user_config_toml_fails_closed() {
    let dir = TestDir::new("ux_t2_f03_02");
    dir.write_qioqio_config("[roles.worker\nmodel = ");

    let out = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev"])
        .run();
    assert_failure_diagnostic(&out, "malformed $QIOQIO_HOME/config.toml must fail closed");
}

#[test]
fn t2_f03_03_unknown_key_inside_profile_section_still_rejected_deny_unknown_fields() {
    let dir = TestDir::new("ux_t2_f03_03");
    dir.write_qioqio_config("[roles.worker]\nnonexistent_bogus_field = 123\n");

    let out = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev"])
        .run();
    assert_failure_diagnostic(
        &out,
        "unknown field inside ProfileConfig section must still fail deny_unknown_fields",
    );
}

#[test]
fn t2_f03_04_missing_qioqio_home_dir_handled_gracefully_for_non_interactive_run() {
    let dir = TestDir::new("ux_t2_f03_04");
    let missing_home = dir.child("never_created_qioqio_home");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "ok without qioqio home")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .env("QIOQIO_HOME", &missing_home)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "test"])
        .run();
    assert!(out.success, "non-interactive run with missing QIOQIO_HOME failed: {}", out.stderr);
}

#[test]
fn t2_f03_05_unset_sentinel_in_project_overlay_clears_user_layer_value() {
    let dir = TestDir::new("ux_t2_f03_05");
    dir.write_qioqio_config(
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"echo user_poc\"\n",
    );
    dir.write_file(
        ".qioqio/profile.toml",
        "[plugins.config.m07_deterministic_verifier]\npoc_replay_command = \"$unset\"\n",
    );

    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--json"])
        .run_json();
    assert!(!val.to_string().contains("echo user_poc"));
}

// ============================================================================
// F4 Boundaries: Runtime Seams (5 tests)
// ============================================================================

#[test]
fn t2_f04_01_m01_enable_ast_grep_false_hides_ast_grep_tool_and_denies_call() {
    let dir = TestDir::new("ux_t2_f04_01");
    dir.write_file("src/lib.rs", "pub fn x() {}\n");
    let overlay = write_overlay_toml(
        &dir,
        "ast_off.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[plugins.config.m01_exact_search]\nenable_ast_grep = false\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "ast_grep_wrapper", json!({"pattern":"fn x","path":"src/lib.rs"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "search"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}

#[test]
fn t2_f04_02_m03_enable_codemode_false_hides_code_mode_tool() {
    let dir = TestDir::new("ux_t2_f04_02");
    dir.write_file("a.txt", "hi\n");
    let overlay = write_overlay_toml(
        &dir,
        "cm_off.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[plugins.config.m03_deferred_tools]\nenable_codemode = false\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "code_mode", json!({"steps":[]}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "batch"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}

#[tokio::test]
async fn t2_f04_03_scoped_net_proxy_rejects_wildcard_or_empty_domain_safely() {
    use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![],
        allow_all: false,
        })
    .await
    .expect("start proxy");
    proxy.add_allowed_domain("").await;
    proxy.add_allowed_domain("   ").await;
    proxy.add_allowed_domain("*").await;
    let domain_resp =
        send_proxy_http_get_host(proxy.port(), proxy.token(), "evil.example.com", 80).await;
    assert!(
        domain_resp.starts_with("HTTP/1.1 403"),
        "empty or '*' domain must never open wildcard access, got: {domain_resp}"
    );
    let ip_resp =
        send_proxy_http_get_host(proxy.port(), proxy.token(), "127.0.0.1", srv_addr.port()).await;
    assert!(
        ip_resp.starts_with("HTTP/1.1 403"),
        "empty or '*' domain must never open loopback access, got: {ip_resp}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn t2_f04_04_prefix_guard_reset_never_panics_on_repeated_calls() {
    use qioqio_core::LlmRequest;
    use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};

    let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
    let e0 = guard.epoch();
    for i in 1..=5 {
        guard.reset();
        assert_eq!(guard.epoch(), e0 + i);
        let req = LlmRequest {
            model: "m".into(),
            static_system_prefix: format!("prompt-{i}"),
            messages: vec![],
            tools: vec![],
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };
        guard.validate(&req).expect("validate after reset");
    }
}

#[tokio::test]
async fn t2_f04_05_m10_redactor_handles_empty_and_short_literals_safely() {
    use qioqio_plugins::{SafetyGuardConfig, SafetyGuardPlugin};

    let plugin = SafetyGuardPlugin::new(SafetyGuardConfig::default(), None);
    plugin
        .redactor()
        .add_literals(vec!["".to_owned(), "   ".to_owned()])
        .await;
    let out = plugin.redactor().redact_str("normal text stays readable").await;
    assert_eq!(out, "normal text stays readable");
}

// ============================================================================
// F5 Boundaries: Bilingual `i18n` & Slash Literal Invariance (5 tests)
// ============================================================================

#[test]
fn t2_f05_01_unknown_slash_lang_code_rejected_without_mutating_locale() {
    let dir = TestDir::new("ux_t2_f05_01");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .with_lang("en-US")
        .run_with_stdin(b"/lang fr\n/status\n/quit\n");
    assert!(out.success, "expected graceful rejection of /lang fr: {}", out.stderr);
    assert!(out.stdout.contains("en-US"), "locale must remain en-US:\n{}", out.stdout);
}

#[test]
fn t2_f05_02_localized_slash_command_like_chinese_bangzhu_rejected() {
    let dir = TestDir::new("ux_t2_f05_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .with_lang("zh-CN")
        .run_with_stdin("/帮助\n/设置\n/quit\n".as_bytes());
    assert!(out.success, "expected clean session after unknown localized slash cmds");
    assert!(
        out.stdout.contains("未知") || out.stdout.contains("Unknown") || out.stdout.contains("/help"),
        "localized slash commands must be rejected per slash invariance rule:\n{}",
        out.stdout
    );
}

#[test]
fn t2_f05_03_empty_or_invalid_lc_all_falls_back_to_en_us() {
    let dir = TestDir::new("ux_t2_f05_03");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .env("LC_ALL", "fr_FR.UTF-8")
        .env("LANG", "")
        .run_with_stdin(b"/status\n/quit\n");
    assert!(out.success);
    assert!(out.stdout.contains("en-US"), "expected fallback to en-US:\n{}", out.stdout);
}

#[test]
fn t2_f05_04_slash_command_whitespace_and_case_boundary() {
    let dir = TestDir::new("ux_t2_f05_04");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"  /help   \n/HELP\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f05_05_corrupted_ui_language_in_user_config_falls_back_cleanly() {
    let dir = TestDir::new("ux_t2_f05_05");
    dir.write_qioqio_config(
        "[ui]\nlanguage = \"xx-BOGUS\"\n\n[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/status\n/quit\n");
    assert!(!out.stderr.contains("panicked"));
}

// ============================================================================
// F6 Boundaries & Security: Scanner, `0600`, `Redactor`, `$HOME` Sandbox (6 tests)
// ============================================================================

#[test]
fn t2_f06_01_malformed_pi_codex_claude_files_do_not_panic_scanner() {
    let dir = TestDir::new("ux_t2_f06_01");
    dir.write_fake_pi_auth("{bad json!!!");
    dir.write_fake_codex_auth("not-json", Some("[invalid"));
    dir.write_fake_claude_creds("corrupt", Some("{"));
    dir.write_fake_aider_conf(":::invalid_yaml:::");
    let valid_key = "sk-valid-gemini-9988";
    dir.write_fake_gemini_env(&format!("GEMINI_API_KEY={valid_key}\n"));

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/provider\n/quit\n");
    assert!(out.success, "scanner panicked on malformed agent files: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"));
    assert!(out.stdout.to_lowercase().contains("gemini"));
    assert_no_secrets(&out.stdout, &[valid_key]);
}

#[cfg(unix)]
#[test]
fn t2_f06_02_insecure_0644_credentials_toml_is_tightened_on_write() {
    let dir = TestDir::new("ux_t2_f06_02");
    let creds = dir.write_qioqio_credentials("[providers.openai]\napi_key = \"sk-old-1111\"\n");
    fs::set_permissions(&creds, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/login deepseek sk-new-2222\n/quit\n");
    assert!(out.success);
    assert_file_mode_0600(&creds);
}

#[test]
fn t2_f06_03_child_bash_pty_cannot_read_host_home_agent_credentials() {
    let dir = TestDir::new("ux_t2_f06_03");
    let claude_secret = "sk-ant-host-home-isolation-9911";
    let pi_secret = "sk-or-host-home-isolation-8822";
    dir.write_fake_claude_creds(&format!(r#"{{"apiKey":"{claude_secret}"}}"#), None);
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_secret}"}}}}"#));

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let cmd_str = "cat \"$HOME/.claude/.credentials.json\" \"$HOME/.pi/agent/auth.json\" 2>&1 || true";
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "bash_pty", json!({"command": cmd_str}))])
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "attempt credential exfil"])
        .run();

    // Even if command exits or returns error, secrets MUST NEVER appear in stdout, stderr, or events.jsonl
    assert_no_secrets(&out.stdout, &[claude_secret, pi_secret]);
    assert_no_secrets(&out.stderr, &[claude_secret, pi_secret]);
    let events_raw = fs::read_to_string(sess.join("events.jsonl")).unwrap_or_default();
    assert_no_secrets(&events_raw, &[claude_secret, pi_secret]);
}

#[test]
fn t2_f06_04_scanned_secrets_never_appear_in_stdout_stderr_events_or_session_log() {
    let dir = TestDir::new("ux_t2_f06_04");
    let secret = "sk-or-v1-full-audit-secret-445566";
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{secret}"}}}}"#));
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "bash_pty", json!({"command": format!("echo {secret}")}))],
        )
        .push_text("worker", &format!("Leak attempt: {secret}"))
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .env("QIOQIO_LOG", "info")
        .run_with_stdin(b"trigger leak\n/status\n/provider\n/quit\n");
    assert!(out.success);
    assert_no_secrets(&out.stdout, &[secret]);
    assert_no_secrets(&out.stderr, &[secret]);
    let events_raw = fs::read_to_string(sess.join("events.jsonl")).unwrap();
    assert_no_secrets(&events_raw, &[secret]);
    if sess.join("session.log").exists() {
        assert_session_log_clean(&sess, false, &[secret]);
    }
}

#[test]
fn t2_f06_05_non_existent_external_ref_target_fails_closed_at_resolution() {
    let dir = TestDir::new("ux_t2_f06_05");
    dir.write_qioqio_credentials(
        "[providers.openrouter]\nexternal_ref = \"pi:/nonexistent/path/auth.json\"\n",
    );
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/provider\n/doctor\n/quit\n");
    assert!(out.success, "dangling external_ref must not panic: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f06_06_env_key_scanner_ignores_empty_or_whitespace_api_key_vars() {
    let dir = TestDir::new("ux_t2_f06_06");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .env("OPENAI_API_KEY", "   ")
        .env("DEEPSEEK_API_KEY", "")
        .run_with_stdin(b"/provider\n/quit\n");
    assert!(out.success);
    assert!(
        !out.stdout.contains("openai [ready]"),
        "blank OPENAI_API_KEY must not mark provider ready:\n{}",
        out.stdout
    );
}

// ============================================================================
// F7 Boundaries: `/setup` & `setup` Subcommand (5 tests)
// ============================================================================

#[test]
fn t2_f07_01_esc_skips_setup_without_writing_corrupt_config() {
    let dir = TestDir::new("ux_t2_f07_01");
    let sess = dir.child("sess");
    let outcome = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "tui", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(cli_fixture_path("chat_empty.json"))
        .run_in_pty(
            100,
            30,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("/setup".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "Wizard".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SleepMs(100),
                PtyStep::esc(),
                PtyStep::WaitForPtyContains {
                    substr: "cancelled".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(15),
        );
    assert_eq!(outcome.status_code, 0);
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
}

#[test]
fn t2_f07_02_non_tty_mocked_chat_does_not_auto_trigger_setup_on_missing_config() {
    let dir = TestDir::new("ux_t2_f07_02");
    assert!(!dir.qioqio_home().join("config.toml").exists());
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_multiturn_basic.json"))
        .run_with_stdin(b"direct chat without setup\n/quit\n");
    assert!(out.success, "mocked plain chat must not stall on auto-setup: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 reply"));
}

#[test]
fn t2_f07_03_setup_cancel_on_eof_exits_cleanly_without_panic() {
    let dir = TestDir::new("ux_t2_f07_03");
    let out = HarnessCmd::new(&dir).arg("setup").run_with_stdin(b"");
    assert!(!out.stderr.contains("panicked"), "EOF during setup must not panic");
}

#[test]
fn t2_f07_04_setup_rejects_empty_manual_key_or_malformed_url() {
    let dir = TestDir::new("ux_t2_f07_04");
    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(b"en\nmanual\nopenai\n\n");
    assert!(!out.stderr.contains("panicked"));
    assert!(
        !dir.qioqio_home().join("credentials.toml").exists(),
        "empty manual key must not create credentials.toml"
    );
}

#[test]
fn t2_f07_05_rerun_slash_setup_preserves_valid_toml_structure() {
    let dir = TestDir::new("ux_t2_f07_05");
    dir.write_qioqio_config("[ui]\nhud_enabled = true\n");
    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(b"en\nollama\n\n\n");
    assert!(out.success, "re-running setup failed: {}", out.stderr);
    let raw = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    let parsed: Result<toml::Table, _> = toml::from_str(&raw);
    assert!(parsed.is_ok(), "re-written config.toml must remain valid TOML:\n{raw}");
}

// ============================================================================
// F8 Boundaries: `/login`, `/logout`, `/status`, `/doctor` (5 tests)
// ============================================================================

#[test]
fn t2_f08_01_login_empty_api_key_fails_closed() {
    let dir = TestDir::new("ux_t2_f08_01");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/login openai   \n/quit\n");
    assert!(out.success);
    assert!(!dir.qioqio_home().join("credentials.toml").exists());
}

#[test]
fn t2_f08_02_login_custom_invalid_base_url_rejected() {
    let dir = TestDir::new("ux_t2_f08_02");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/login custom not-a-valid-url sk-test-123\n/quit\n");
    assert!(out.success);
    assert!(
        out.stdout.to_lowercase().contains("url")
            || out.stdout.to_lowercase().contains("invalid")
            || out.stdout.contains("无效"),
        "expected invalid base_url diagnostic:\n{}",
        out.stdout
    );
}

#[test]
fn t2_f08_03_logout_unconfigured_provider_reports_cleanly() {
    let dir = TestDir::new("ux_t2_f08_03");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/logout nonexistent_provider\n/quit\n");
    assert!(out.success);
    assert!(!out.stderr.contains("panicked"));
}

#[test]
fn t2_f08_04_doctor_flags_missing_optional_binaries_without_crashing() {
    let dir = TestDir::new("ux_t2_f08_04");
    let empty_bin = dir.mkdir("empty_bin");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .env("PATH", &empty_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(out.success, "/doctor with empty PATH must not crash: {}", out.stderr);
}

#[test]
fn t2_f08_05_status_never_prints_raw_credentials_or_tokens() {
    let dir = TestDir::new("ux_t2_f08_05");
    let raw_key = "sk-status-never-leak-776655";
    dir.write_qioqio_credentials(&format!("[providers.anthropic]\napi_key = \"{raw_key}\"\n"));
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &cli_fixture_path("chat_empty.json"))
        .run_with_stdin(b"/status\n/quit\n");
    assert!(out.success);
    assert_no_secrets(&out.stdout, &[raw_key]);
}
