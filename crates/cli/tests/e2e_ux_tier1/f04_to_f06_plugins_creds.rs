use super::*;


// ============================================================================
// F4: Runtime Seams (`PrefixGuard`, `ScopedNetProxy`, `M10`, `M01/M03`) (5 tests)
// ============================================================================

#[test]
fn t1_f04_01_prefix_stability_guard_reset_increments_epoch() {
    use qioqio_core::LlmRequest;
    use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};

    let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
    let initial_epoch = guard.epoch();
    let req1 = LlmRequest {
        model: "m".into(),
        static_system_prefix: "sys prompt v1".into(),
        messages: vec![],
        tools: vec![],
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };
    guard.validate(&req1).expect("init baseline");
    guard.reset();
    assert_eq!(guard.epoch(), initial_epoch + 1);
    let req2 = LlmRequest {
        static_system_prefix: "sys prompt v2 after reset".into(),
        ..req1
    };
    guard.validate(&req2).expect("re-init baseline after reset");
}

#[tokio::test]
async fn t1_f04_02_scoped_net_proxy_live_allowlist_and_blocked_event_stream() {
    use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};

    // Exercises M1 `ScopedNetProxy::{start, subscribe_blocked, add_allowed_domain, add_allowed_domain_once}`.
    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let policy = ScopedNetworkPolicy {
        allowed_domains: vec!["already.allowed".to_owned()],
        allowed_cidrs: vec![],
        allow_all: false,
        };
    let proxy = ScopedNetProxy::start(policy).await.expect("start proxy");
    let mut rx = proxy.subscribe_blocked();

    let denied = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "expected 403, got: {denied}");
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("blocked event timeout")
        .expect("blocked event received");
    assert_eq!(ev.target, format!("127.0.0.1:{}", srv_addr.port()));

    proxy.add_allowed_domain_once("127.0.0.1").await;
    let ok_once = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(ok_once.starts_with("HTTP/1.1 200"), "expected 200 on once, got: {ok_once}");
    let after_once = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(after_once.starts_with("HTTP/1.1 403"), "expected 403 after once consumed, got: {after_once}");

    proxy.add_allowed_domain("127.0.0.1").await;
    for _ in 0..2 {
        let ok_persist = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
        assert!(ok_persist.starts_with("HTTP/1.1 200"), "expected 200 on persist, got: {ok_persist}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn t1_f04_03_m10_safety_guard_redactor_masks_dynamically_added_literals() {
    use qioqio_plugins::{SafetyGuardConfig, SafetyGuardPlugin};

    // Exercises M1 `SafetyGuardPlugin::redactor(&self) -> &Redactor`.
    let plugin = SafetyGuardPlugin::new(SafetyGuardConfig::default(), None);
    let secret = "sk-ant-dynamic-secret-998877";
    plugin
        .redactor()
        .add_literals(vec![secret.to_owned()])
        .await;
    let redacted = plugin
        .redactor()
        .redact_str(&format!("token is {secret} here"))
        .await;
    assert!(!redacted.contains(secret), "secret was not redacted: {redacted}");
}

#[test]
fn t1_f04_04_m01_enable_ast_grep_flag_controls_tool_visibility() {
    let dir = TestDir::new("ux_t1_f04_04");
    dir.write_file("src/lib.rs", "pub fn demo() -> i32 { 42 }\n");
    let overlay_on = write_overlay_toml(
        &dir,
        "ast_on.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[plugins.config.m01_exact_search]\nenable_ast_grep = true\n\n[plugins.config.m03_deferred_tools]\ndefer_by_default = false\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "try ast_grep_wrapper",
            vec![tool_call(
                "c1",
                "ast_grep_wrapper",
                json!({ "pattern": "fn demo", "path": "src/lib.rs" }),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay_on)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "find demo"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let results: Vec<_> = events
        .iter()
        .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result"))
        .collect();
    assert!(!results.is_empty());
    let err_msg = results[0]
        .pointer("/payload/output/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        !err_msg.contains("disabled by m01")
            && !err_msg.contains("unknown tool")
            && !err_msg.contains("visible_tool_mask"),
        "ast_grep_wrapper should be registered and visible when enable_ast_grep=true, got: {err_msg}"
    );
}

#[test]
fn t1_f04_05_m03_enable_codemode_flag_controls_tool_visibility() {
    let dir = TestDir::new("ux_t1_f04_05");
    dir.write_file("hello.txt", "world\n");
    let overlay_on = write_overlay_toml(
        &dir,
        "cm_on.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[plugins.config.m03_deferred_tools]\nenable_codemode = true\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "run code_mode",
            vec![tool_call(
                "c1",
                "code_mode",
                json!({
                    "steps": [{ "tool": "read", "args": { "path": "hello.txt" } }]
                }),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay_on)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "batch read"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("code_mode")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
    }));
}

// ============================================================================
// F5: Extensible Bilingual `i18n` (`zh-CN` / `en-US`) (5 tests)
// ============================================================================

#[test]
fn t1_f05_01_lc_all_and_lang_zh_cn_auto_selects_chinese_locale() {
    let dir = TestDir::new("ux_t1_f05_01");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .env("LC_ALL", "zh_CN.UTF-8")
        .run_with_stdin(b"/help\n/quit\n");
    assert!(out.success, "plain chat failed: {}", out.stderr);
    // Chinese descriptions expected alongside English slash command literals
    assert!(
        out.stdout.contains("帮助") || out.stdout.contains("设置") || out.stdout.contains("模型"),
        "expected Chinese help output under LC_ALL=zh_CN.UTF-8:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f05_02_qioqio_lang_overrides_system_locale() {
    let dir = TestDir::new("ux_t1_f05_02");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .env("LC_ALL", "zh_CN.UTF-8")
        .with_lang("en-US")
        .run_with_stdin(b"/help\n/quit\n");
    assert!(out.success, "plain chat failed: {}", out.stderr);
    assert!(
        out.stdout.contains("Available slash commands") || out.stdout.contains("Show help"),
        "expected QIOQIO_LANG=en-US to override LC_ALL=zh_CN.UTF-8:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f05_03_slash_lang_hot_switches_and_persists_in_plain_mode() {
    let dir = TestDir::new("ux_t1_f05_03");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/lang zh\n/status\n/lang en\n/status\n/quit\n");
    assert!(out.success, "plain chat failed: {}", out.stderr);
    assert!(out.stdout.contains("zh-CN"), "expected zh-CN after /lang zh:\n{}", out.stdout);
    assert!(out.stdout.contains("en-US"), "expected en-US after /lang en:\n{}", out.stdout);

    let cfg = fs::read_to_string(dir.qioqio_home().join("config.toml"))
        .expect("config.toml written on /lang");
    assert!(
        cfg.contains("en-US"),
        "expected persisted language in $QIOQIO_HOME/config.toml:\n{cfg}"
    );
}

#[test]
fn t1_f05_04_slash_command_literals_remain_100_percent_english_in_zh_cn() {
    let dir = TestDir::new("ux_t1_f05_04");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .with_lang("zh-CN")
        .run_with_stdin(b"/help\n/quit\n");
    assert!(out.success, "plain chat failed: {}", out.stderr);

    for cmd in [
        "/setup", "/settings", "/plugins", "/model", "/provider", "/login", "/logout", "/effort",
        "/status", "/doctor", "/rewind", "/distill", "/new", "/resume", "/copy", "/stats", "/tree",
        "/bb", "/compact", "/help", "/quit",
    ] {
        assert!(
            out.stdout.contains(cmd),
            "slash command literal '{cmd}' missing in zh-CN /help:\n{}",
            out.stdout
        );
    }
}

#[test]
fn t1_f05_05_test_backend_hud_and_labels_switch_live_on_lang_toggle() {
    // Phase B contract note: `ChatAppState::set_locale` (or `Locale::ZhCn`/`Locale::EnUs`).
    let mut state = ChatAppState::new(sample_metrics());
    state.set_locale(qioqio_cli::i18n::Locale::EnUs);
    let en_frame = render_tui_screen(&mut state, 120, 30);
    assert!(
        en_frame.contains("Transcript") || en_frame.contains("Cache"),
        "expected English TUI labels:\n{en_frame}"
    );

    state.set_locale(qioqio_cli::i18n::Locale::ZhCn);
    let zh_frame = render_tui_screen(&mut state, 120, 30);
    assert!(
        zh_frame.contains("对话") || zh_frame.contains("缓存") || zh_frame.contains("省"),
        "expected Chinese TUI labels after live switch:\n{zh_frame}"
    );
}

// ============================================================================
// F6: Cross-Agent Credential Scanner & `0600` Store (6 tests)
// ============================================================================

#[test]
fn t1_f06_01_scans_pi_opencode_codex_claude_gemini_aider_and_env_masked() {
    let dir = TestDir::new("ux_t1_f06_01");
    let pi_key = "sk-or-v1-pi-secret-9f2a";
    let oc_key = "sk-opencode-secret-4411";
    let cx_key = "sk-codex-secret-8822";
    let cl_key = "sk-ant-claude-secret-7733";
    let gm_key = "AIzaSyGeminiSecret6644";
    let ai_key = "sk-aider-secret-5500";
    let env_key = "sk-env-openai-secret-1199";

    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#));
    dir.write_fake_opencode_auth(&format!(r#"{{"deepseek":{{"type":"api","key":"{oc_key}"}}}}"#));
    dir.write_fake_codex_auth(&format!(r#"{{"OPENAI_API_KEY":"{cx_key}"}}"#), None);
    dir.write_fake_claude_creds(&format!(r#"{{"apiKey":"{cl_key}"}}"#), None);
    dir.write_fake_gemini_env(&format!("GEMINI_API_KEY={gm_key}\n"));
    dir.write_fake_aider_conf(&format!("openai-api-key: {ai_key}\n"));

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .env("OPENAI_API_KEY", env_key)
        .run_with_stdin(b"/provider\n/quit\n");
    assert!(out.success, "/provider failed: {}", out.stderr);

    // Must never echo raw secrets; must surface masked forms / detected sources.
    assert_no_secrets(
        &out.stdout,
        &[pi_key, oc_key, cx_key, cl_key, gm_key, ai_key, env_key],
    );
    for expected_source in ["Pi", "OpenCode", "Codex", "Claude", "Gemini", "Aider"] {
        assert!(
            out.stdout.to_lowercase().contains(&expected_source.to_lowercase()),
            "expected scanned source '{expected_source}' in /provider output:\n{}",
            out.stdout
        );
    }
}

#[test]
fn t1_f06_02_import_credential_creates_0600_credentials_toml() {
    let dir = TestDir::new("ux_t1_f06_02");
    let pi_key = "sk-or-v1-import-secret-9f2a";
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#));

    // Setup step: pick English (2 or default), reuse detected #1, import to credentials.toml, accept defaults.
    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(b"en\n1\nimport\n\n\n");
    assert!(out.success, "setup failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[pi_key]);

    let creds_path = dir.qioqio_home().join("credentials.toml");
    assert!(creds_path.exists(), "credentials.toml must exist after import");
    assert_file_mode_0600(&creds_path);
    let raw = fs::read_to_string(&creds_path).expect("read credentials.toml");
    assert!(raw.contains(pi_key), "imported key stored in 0600 credentials.toml");
}

#[test]
fn t1_f06_03_external_ref_mode_references_source_without_copying_secret() {
    let dir = TestDir::new("ux_t1_f06_03");
    let pi_key = "sk-or-v1-extref-secret-3c4d";
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#));

    let out = HarnessCmd::new(&dir)
        .arg("setup")
        .run_with_stdin(b"en\n1\nexternal_ref\n\n\n");
    assert!(out.success, "setup failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[pi_key]);

    let creds_path = dir.qioqio_home().join("credentials.toml");
    if creds_path.exists() {
        assert_file_mode_0600(&creds_path);
        let raw = fs::read_to_string(&creds_path).expect("read credentials.toml");
        assert!(
            !raw.contains(pi_key),
            "external_ref must not duplicate plaintext key into credentials.toml"
        );
        assert!(
            raw.contains("external_ref"),
            "expected external_ref metadata in credentials.toml:\n{raw}"
        );
    }
}

#[test]
fn t1_f06_04_detects_claude_and_codex_oauth_plus_acp_binaries_on_path() {
    let dir = TestDir::new("ux_t1_f06_04");
    dir.write_fake_claude_creds(
        r#"{"claudeAiOauth":{"accessToken":"oauth-claude-tok-1234","subscriptionType":"max"}}"#,
        None,
    );
    dir.write_fake_codex_auth(
        r#"{"tokens":{"access_token":"oauth-codex-tok-5678","account_id":"acct_1"}}"#,
        None,
    );
    let bin_path = dir.write_fake_bin("claude-agent-acp", "#!/bin/sh\nexit 0\n");
    let _codex_bin = dir.write_fake_bin("codex-acp", "#!/bin/sh\nexit 0\n");
    let bin_dir = bin_path.parent().expect("fake bin parent");

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock)
        .prepend_path(bin_dir)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(out.success, "/doctor failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &["oauth-claude-tok-1234", "oauth-codex-tok-5678"]);
    assert!(
        out.stdout.contains("claude-agent-acp") && out.stdout.contains("codex-acp"),
        "expected ACP adapter discovery in /doctor:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f06_05_pi_models_json_custom_base_url_and_provider_extracted() {
    let dir = TestDir::new("ux_t1_f06_05");
    let key = "sk-pi-custom-url-secret-abcd";
    dir.write_fake_pi_auth(&format!(r#"{{"myproxy":{{"type":"api_key","key":"{key}"}}}}"#));
    dir.write_fake_pi_models(
        r#"{"providers":{"myproxy":{"baseUrl":"http://127.0.0.1:19999/v1","models":[{"id":"custom-pi-model"}]}}}"#,
    );

    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"/provider\n/quit\n");
    assert!(out.success, "/provider failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[key]);
    assert!(
        out.stdout.contains("myproxy") && out.stdout.contains("127.0.0.1:19999"),
        "expected Pi models.json custom baseUrl in /provider:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f06_06_scanned_keys_registered_in_m10_redactor() {
    let dir = TestDir::new("ux_t1_f06_06");
    let secret = "sk-or-v1-redactor-e2e-77889900";
    dir.write_fake_pi_auth(&format!(r#"{{"openrouter":{{"type":"api_key","key":"{secret}"}}}}"#));

    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("Oops echoed key: {secret}"))
        .write_to(&dir, "leak_mock.json");
    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"hello\n/quit\n");
    assert!(out.success, "chat failed: {}", out.stderr);
    assert_no_secrets(&out.stdout, &[secret]);
    assert_no_secrets(&out.stderr, &[secret]);

    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert_no_secrets(&raw_events, &[secret]);
    if sess.join("session.log").exists() {
        assert_session_log_clean(&sess, false, &[secret]);
    }
}
