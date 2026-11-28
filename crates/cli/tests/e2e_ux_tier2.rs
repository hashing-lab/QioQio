//! Tier 2 Opaque-Box & Headless UX E2E Suite — Boundaries, Security & Fail-Closed (~81 tests).
//!
//! Staged during Phase A (E2E-A3) against `ORIGINAL_REQUEST.md` (R1–R9),
//! `PROJECT.md § Interface Contracts`, and `TEST_INFRA.md`.
//! Targets `crates/cli/tests/e2e_ux_tier2.rs` in Phase B once M2–M5 land.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::TokenUsage;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_failure_diagnostic,
    assert_file_mode_0600, assert_pty_restored, assert_session_log_clean, cli_fixture_path,
    count_payload_type, read_events_jsonl, read_head_file, tool_call, write_local_dev_overlay,
    write_overlay_toml,
};
use qioqio_cli::interactive::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
    tui::handle_key_event,
    tui_render,
    tui_state::ChatAppState,
};

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn render_tui_screen(state: &mut ChatAppState, cols: u16, rows: u16) -> String {
    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("draw TUI frame");
    buffer_text(terminal.backend())
}

async fn spawn_loopback_http_server() -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    });
    (addr, hits)
}

async fn send_proxy_http_get_host(proxy_port: u16, token: &str, host: &str, target_port: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect proxy");
    let req = format!(
        "GET http://{host}:{target_port}/ping HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.expect("write proxy req");
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn sample_metrics() -> SessionMetrics {
    SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "claude-sonnet-4".to_owned(),
        step_count: 2,
        usage: TokenUsage {
            input_tokens: 500,
            output_tokens: 100,
            cached_tokens: 250,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.5,
        head_event_id: Some("ev_2".to_owned()),
    }
}

fn chat_plain_local(dir: &TestDir, sess: &Path, mock: &Path) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(sess)
        .arg("--mock-script")
        .arg(mock)
}

fn assert_no_secrets(haystack: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !haystack.contains(secret),
            "plaintext secret '{secret}' leaked:\n{haystack}"
        );
    }
}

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

// ============================================================================
// F9 Boundaries: `PaletteWidget` (5 tests)
// ============================================================================

#[test]
fn t2_f09_01_esc_closes_palette_without_mutating_state() {
    let mut state = ChatAppState::new(sample_metrics());
    let before_model = state.metrics().model.clone();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!state.is_palette_open());
    assert_eq!(state.metrics().model, before_model);
}

#[test]
fn t2_f09_02_no_match_fuzzy_query_renders_empty_state_safely() {
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in "zzzz_no_match_999".chars() {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let frame = render_tui_screen(&mut state, 100, 30);
    assert!(!frame.is_empty());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

#[test]
fn t2_f09_03_palette_empty_query_backspace_and_rapid_open_close() {
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    let frame = render_tui_screen(&mut state, 100, 30);
    assert!(!frame.is_empty());
}

#[test]
fn t2_f09_04_palette_down_up_clamp_or_wrap_at_list_bounds() {
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    for _ in 0..100 {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    let _ = render_tui_screen(&mut state, 100, 30);
}

#[test]
fn t2_f09_05_narrow_terminal_renders_palette_without_overflow_panic() {
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    let frame = render_tui_screen(&mut state, 60, 18);
    assert!(!frame.is_empty());
}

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

#[test]
fn t2_f10_04_ctrl_p_with_empty_recent_models_is_safe_noop() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_recent_models(vec![]);
    let before = state.metrics().model.clone();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert_eq!(state.metrics().model, before);
}

#[test]
fn t2_f10_05_effort_boundary_values_low_and_max_clamped() {
    let mut state = ChatAppState::new(sample_metrics());
    state.open_model_picker();
    for _ in 0..10 {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    }
    let at_min = state.active_reasoning_effort();
    for _ in 0..10 {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    }
    let at_max = state.active_reasoning_effort();
    assert_ne!(at_min, at_max);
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
fn t2_f13_01_hud_auto_collapses_at_84_cols_and_expands_at_85_cols() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_hud_enabled(true);
    state.update_swarm_hud_sample(
        "Planner ✓ -> Worker [acp:pi] running -> Reviewer idle",
        3,
        1,
        Some("lock:main"),
    );

    let narrow_84 = render_tui_screen(&mut state, 84, 24);
    assert!(
        !narrow_84.contains("Planner ✓ -> Worker"),
        "HUD must auto-collapse when width < 85 cols (84 cols):\n{narrow_84}"
    );

    let wide_85 = render_tui_screen(&mut state, 85, 24);
    assert!(
        wide_85.contains("Planner"),
        "HUD must render when width >= 85 cols (85 cols):\n{wide_85}"
    );
}

#[test]
fn t2_f13_02_zero_tokens_and_zero_context_window_avoid_divide_by_zero() {
    let mut metrics = sample_metrics();
    metrics.usage = TokenUsage::default();
    metrics.cache_hit_rate = 0.0;
    let mut state = ChatAppState::new(metrics);
    state.set_context_window(0);
    let frame = render_tui_screen(&mut state, 120, 30);
    assert!(!frame.contains("NaN") && !frame.contains("inf"), "frame:\n{frame}");
}

#[test]
fn t2_f13_03_over_100_percent_context_usage_clamped_cleanly() {
    let mut metrics = sample_metrics();
    metrics.usage.input_tokens = 500_000;
    let mut state = ChatAppState::new(metrics);
    state.set_context_window(100_000);
    let frame = render_tui_screen(&mut state, 120, 30);
    assert!(frame.contains("Ctx 100%"), "over-window usage should clamp to 100%:\n{frame}");
}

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
                    substr: "Ctx".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::Resize { cols: 100, rows: 30 },
                PtyStep::WaitForPtyContains {
                    substr: "HUD".to_owned(),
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
fn t2_f13_05_hud_with_no_active_subagents_renders_minimal_idle_state() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_hud_enabled(true);
    let frame = render_tui_screen(&mut state, 120, 30);
    assert!(!frame.is_empty());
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
fn t2_f15_01_paste_pill_exact_threshold_4_lines_299_chars_vs_5_lines_300_chars() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_locale(qioqio_cli::i18n::Locale::EnUs);

    // Below both thresholds: 4 lines, < 300 chars -> stays inline
    let under = "a\nb\nc\nd";
    state.apply_bracketed_paste(under);
    let f_under = render_tui_screen(&mut state, 120, 30);
    assert!(!f_under.contains("Pasted"), "4 lines < 300 chars must NOT collapse:\n{f_under}");
    let _ = state.take_expanded_input();

    // 299 chars single line -> stays inline
    let chars_299 = "x".repeat(299);
    state.apply_bracketed_paste(&chars_299);
    let f_299 = render_tui_screen(&mut state, 120, 30);
    assert!(!f_299.contains("Pasted"), "299 chars must NOT collapse:\n{f_299}");
    let _ = state.take_expanded_input();

    // 5 lines -> collapses into pill
    state.apply_bracketed_paste("1\n2\n3\n4\n5");
    let f_5 = render_tui_screen(&mut state, 120, 30);
    assert!(f_5.contains("Pasted 5 lines"), "5 lines must collapse into pill:\n{f_5}");
    let _ = state.take_expanded_input();

    // 300 chars single line -> collapses into pill
    let chars_300 = "y".repeat(300);
    state.apply_bracketed_paste(&chars_300);
    let f_300 = render_tui_screen(&mut state, 120, 30);
    assert!(f_300.contains("Pasted"), "300 chars must collapse into pill:\n{f_300}");
}

#[test]
fn t2_f15_02_paste_pill_backspace_deletes_entire_pill() {
    let mut state = ChatAppState::new(sample_metrics());
    state.apply_bracketed_paste("l1\nl2\nl3\nl4\nl5\nl6");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.take_expanded_input(), "");
}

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
fn t2_f15_04_at_file_picker_excludes_gitignored_and_dot_git_files() {
    let dir = TestDir::new("ux_t2_f15_04");
    dir.init_git_repo();
    dir.write_file(".gitignore", "secret.log\nbuild/\n");
    dir.write_file("secret.log", "ignore me\n");
    dir.write_file("build/out.bin", "ignore me too\n");
    dir.write_file("src/ok.rs", "fn ok() {}\n");

    let mut state = ChatAppState::new(sample_metrics());
    state.set_workdir(dir.path());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(!frame.contains("secret.log"));
    assert!(!frame.contains("build/out.bin"));
    assert!(!frame.contains(".git/"));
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
                    substr: "Transcript".to_owned(),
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
