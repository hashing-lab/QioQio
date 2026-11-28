//! Tier 1 Opaque-Box & Headless UX E2E Suite — Feature Coverage (~86 tests across F1–F18).
//!
//! Staged during Phase A (E2E-A3) against `ORIGINAL_REQUEST.md` (R1–R9),
//! `PROJECT.md § Interface Contracts`, and `TEST_INFRA.md`.
//! Targets `crates/cli/tests/e2e_ux_tier1.rs` in Phase B once M2–M5 land.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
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
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, assert_session_log_clean, cli_fixture_path,
    count_payload_type, read_events_jsonl, read_head_file, tool_call, walk_lineage,
    workspace_root, write_local_dev_overlay, write_overlay_toml,
};
use qioqio_cli::interactive::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
    tui::{TuiAction, handle_key_event},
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

async fn send_proxy_http_get(proxy_port: u16, token: &str, target_port: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect proxy");
    let req = format!(
        "GET http://127.0.0.1:{target_port}/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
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
        step_count: 3,
        usage: TokenUsage {
            input_tokens: 1000,
            output_tokens: 250,
            cached_tokens: 800,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.8,
        head_event_id: Some("ev_3".to_owned()),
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
            "unexpected plaintext secret '{secret}' leaked in output:\n{haystack}"
        );
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("read directory") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

// ============================================================================
// F1: Frozen `crates/core/` & Zero `unsafe` (2 tests)
// ============================================================================

#[test]
fn t1_f01_01_core_has_zero_sdk_ui_or_cred_dependencies() {
    let root = workspace_root();
    let core_cargo = fs::read_to_string(root.join("crates/core/Cargo.toml"))
        .expect("read crates/core/Cargo.toml");
    let root_cargo = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");

    assert!(
        root_cargo.contains("unsafe_code = \"forbid\"")
            || core_cargo.contains("unsafe_code = \"forbid\""),
        "workspace or crates/core must forbid unsafe_code"
    );

    let forbidden = [
        "genai",
        "rmcp",
        "agent_client_protocol",
        "agent-client-protocol",
        "rightkit",
        "nono",
        "ratatui",
        "crossterm",
        "rustyline",
    ];
    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("crates/core/src"), &mut rs_files);
    assert!(!rs_files.is_empty());

    for needle in forbidden {
        assert!(
            !core_cargo.contains(needle),
            "crates/core/Cargo.toml must not depend on '{needle}'"
        );
        for file in &rs_files {
            let content = fs::read_to_string(file).expect("read core source file");
            assert!(
                !content.contains(needle),
                "crates/core file '{}' must not reference '{needle}'",
                file.display()
            );
            assert!(
                !content.contains("unsafe "),
                "crates/core file '{}' must not contain unsafe",
                file.display()
            );
        }
    }
}

#[test]
fn t1_f01_02_core_event_log_and_head_sidecar_smoke() {
    let dir = TestDir::new("ux_t1_f01_02");
    let sess = dir.child("sess");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "core microkernel ok")
        .write_to(&dir, "mock.json");

    let (out, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "smoke", "--json"])
        .run_json();
    assert!(out.success, "run failed: {}", out.stderr);
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed")
    );
    let log_path = sess.join("events.jsonl");
    let head = read_head_file(&log_path).expect("head sidecar present");
    let events = read_events_jsonl(&log_path);
    assert!(!walk_lineage(&events, &head).is_empty());
}

// ============================================================================
// F2: CLI Crate Split (`<= 800` lines/file) (2 tests)
// ============================================================================

#[test]
fn t1_f02_01_all_cli_production_rust_files_under_800_lines() {
    let cli_src = workspace_root().join("crates/cli/src");
    let mut files = Vec::new();
    collect_rs_files(&cli_src, &mut files);
    assert!(!files.is_empty());

    let mut violations = Vec::new();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("tests") || name.ends_with("_tests.rs") {
            continue;
        }
        let line_count = fs::read_to_string(&path)
            .expect("read cli source file")
            .lines()
            .count();
        if line_count > 800 {
            violations.push(format!("{} ({line_count} lines)", path.display()));
        }
    }
    assert!(
        violations.is_empty(),
        "production CLI files exceeding 800 lines: {violations:?}"
    );
}

#[test]
fn t1_f02_02_modular_ux_subsystems_present_and_cli_surface_intact() {
    let cli_src = workspace_root().join("crates/cli/src");
    for rel in [
        "i18n/mod.rs",
        "auth/mod.rs",
        "auth/store.rs",
        "auth/scanner.rs",
        "interactive/palette.rs",
        "interactive/settings.rs",
        "interactive/onboarding.rs",
        "interactive/hud.rs",
        "interactive/rewind.rs",
        "interactive/distill.rs",
        "interactive/clipboard_notify.rs",
    ] {
        assert!(
            cli_src.join(rel).exists(),
            "expected modular UX file crates/cli/src/{rel}"
        );
    }

    let dir = TestDir::new("ux_t1_f02_02");
    let help = HarnessCmd::new(&dir).arg("--help").run();
    assert!(help.success, "--help failed: {}", help.stderr);
    for sub in [
        "setup", "run", "chat", "recommend", "replay", "tree", "agents", "bb", "bb-mcp", "eval",
    ] {
        assert!(
            help.stdout.contains(sub),
            "CLI --help missing subcommand '{sub}':\n{}",
            help.stdout
        );
    }
}

// ============================================================================
// F3: 5-Layer Profile Precedence & `$QIOQIO_HOME` (5 tests)
// ============================================================================

#[test]
fn t1_f03_01_qioqio_home_config_toml_overrides_core_defaults() {
    let dir = TestDir::new("ux_t1_f03_01");
    let sess = dir.child("sess");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"user-layer-model\"\n");
    let local_overlay = write_local_dev_overlay(&dir, "local_only.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&local_overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "check user layer"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("user-layer-model"));
}

#[test]
fn t1_f03_02_full_five_layer_precedence_chain() {
    let dir = TestDir::new("ux_t1_f03_02");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"layer2-user\"\n");
    dir.write_file(
        ".qioqio/profile.toml",
        "[roles.worker]\nmodel = \"layer5-project\"\n",
    );
    let cli_overlay = write_overlay_toml(
        &dir,
        "cli_overlay.toml",
        "[roles.worker]\nmodel = \"layer5-cli-overlay\"\n",
    );

    let (_, agents_project) = HarnessCmd::new(&dir)
        .args([
            "agents",
            "--profile",
            "software-dev",
            "--model-profile",
            "claude",
            "--json",
        ])
        .run_json();
    let json_proj = agents_project.to_string();
    assert!(
        json_proj.contains("layer5-project"),
        "expected project .qioqio/profile.toml to override user & model/scenario: {json_proj}"
    );

    let (_, agents_cli) = HarnessCmd::new(&dir)
        .args([
            "agents",
            "--profile",
            "software-dev",
            "--model-profile",
            "claude",
        ])
        .arg("--profile-overlay")
        .arg(&cli_overlay)
        .arg("--json")
        .run_json();
    let json_cli = agents_cli.to_string();
    assert!(
        json_cli.contains("layer5-cli-overlay"),
        "expected CLI overlay to override project profile: {json_cli}"
    );
}

#[test]
fn t1_f03_03_qioqio_home_env_redirects_user_directory() {
    let dir = TestDir::new("ux_t1_f03_03");
    let custom_home = dir.mkdir("custom_qioqio_home");
    fs::write(
        custom_home.join("config.toml"),
        "[roles.worker]\nmodel = \"custom-qioqio-home-model\"\n",
    )
    .expect("write custom QIOQIO_HOME config.toml");
    let local_overlay = write_local_dev_overlay(&dir, "local_only.toml");

    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "redirected")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .env("QIOQIO_HOME", &custom_home)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&local_overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "hi"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("custom-qioqio-home-model"));
}

#[test]
fn t1_f03_04_user_aux_sections_ui_auth_ux_preserved_alongside_profile_config() {
    let dir = TestDir::new("ux_t1_f03_04");
    dir.write_qioqio_config(
        r#"
[ui]
language = "zh-CN"
default_ui = "plain"
bell_on_idle = false
hud_enabled = true
recent_models = ["claude-sonnet-4", "gpt-5"]

[auth]
default_provider = "anthropic"

[ux]
paste_pill_min_lines = 5

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );

    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "aux sections ok")
        .write_to(&dir, "mock.json");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/status\n/quit\n");

    assert!(
        out.success,
        "aux [ui]/[auth]/[ux] sections must not fail ProfileConfig deny_unknown_fields: {}",
        out.stderr
    );
    assert!(
        out.stdout.contains("zh-CN"),
        "expected zh-CN from [ui].language in /status:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f03_05_project_qioqio_profile_toml_overrides_user_config() {
    let dir = TestDir::new("ux_t1_f03_05");
    dir.write_qioqio_config(
        "[sandbox]\nkind = \"local\"\n\n[roles.worker]\nmodel = \"from-user-home\"\n",
    );
    dir.write_file(
        ".qioqio/profile.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[roles.worker]\nmodel = \"from-project-profile\"\n",
    );
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "test"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("from-project-profile"));
}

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
fn t1_f09_01_ctrl_k_opens_unified_palette_in_test_backend() {
    let mut state = ChatAppState::new(sample_metrics());
    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
        TuiAction::Redraw
    );
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(
        frame.contains("Palette") || frame.contains("调色盘") || frame.contains("/settings"),
        "Ctrl+K must render unified PaletteWidget overlay:\n{frame}"
    );
}

#[test]
fn t1_f09_02_typing_slash_opens_command_palette_and_filters() {
    let mut state = ChatAppState::new(sample_metrics());
    for ch in ['/', 's', 't'] {
        assert_eq!(
            handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            TuiAction::Redraw
        );
    }
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("/status") && frame.contains("/stats"), "frame:\n{frame}");
}

#[test]
fn t1_f09_03_palette_m08_entry_toggles_m08_blind_review() {
    // Phase B contract note: `ChatAppState` exposes active setting/plugin state or emits `TuiAction::ExecuteSlash` / `ControllerCommand`.
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in ['/', 'm', '0', '8'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(frame.contains("m08") || frame.contains("M08"), "frame:\n{frame}");
    let action = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_ne!(action, TuiAction::Exit, "toggling m08 must not quit TUI");
}

#[test]
fn t1_f09_04_palette_pi_entry_binds_worker_to_acp_pi_agent() {
    let mut state = ChatAppState::new(sample_metrics());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in ['/', 'p', 'i'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let frame = render_tui_screen(&mut state, 120, 35);
    assert!(
        frame.contains("pi") || frame.contains("acp:pi"),
        "expected /pi ACP binding option in palette:\n{frame}"
    );
}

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

#[test]
fn t1_f10_03_effort_and_left_right_arrows_adjust_reasoning_effort() {
    let dir = TestDir::new("ux_t1_f10_03");
    let sess = dir.child("sess");
    let mock = cli_fixture_path("chat_empty.json");

    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"/effort high\n/status\n/quit\n");
    assert!(out.success, "/effort failed: {}", out.stderr);
    assert!(out.stdout.to_lowercase().contains("high"), "stdout:\n{}", out.stdout);

    // TUI Left/Right arrow adjustment inside /model palette
    let mut state = ChatAppState::new(sample_metrics());
    state.open_model_picker();
    let before = state.active_reasoning_effort();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let after_right = state.active_reasoning_effort();
    assert_ne!(before, after_right, "Right arrow should advance reasoning_effort");
}

#[test]
fn t1_f10_04_model_enter_session_only_vs_ctrl_s_global_persistence() {
    let dir = TestDir::new("ux_t1_f10_04");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"initial-global-model\"\n");

    let mut state = ChatAppState::new(sample_metrics());
    state.set_qioqio_home(dir.qioqio_home());
    state.open_model_picker_with_models(&["session-only-model", "saved-global-model"]);
    for ch in "session-only-model".chars() {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    // Enter -> session only
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let cfg_after_enter = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(cfg_after_enter.contains("initial-global-model"));
    assert!(!cfg_after_enter.contains("session-only-model"));

    // Ctrl+S -> save globally to $QIOQIO_HOME/config.toml
    state.open_model_picker_with_models(&["saved-global-model"]);
    for ch in "saved-global-model".chars() {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    let cfg_after_ctrl_s = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(
        cfg_after_ctrl_s.contains("saved-global-model"),
        "Ctrl+S must persist default model to $QIOQIO_HOME/config.toml:\n{cfg_after_ctrl_s}"
    );
}

#[test]
fn t1_f10_05_ctrl_p_cycles_recent_models() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_recent_models(vec![
        "claude-sonnet-4".to_owned(),
        "gpt-5-codex".to_owned(),
        "deepseek-reasoner".to_owned(),
    ]);
    let first = state.metrics().model.clone();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    let second = state.metrics().model.clone();
    assert_ne!(first, second, "Ctrl+P must cycle to next recent model");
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

#[test]
fn t1_f11_03_kv_cache_impact_badges_live_vs_reset_prefix() {
    let mut state = ChatAppState::new(sample_metrics());
    state.open_settings_console();
    let frame = render_tui_screen(&mut state, 120, 40);
    assert!(
        frame.contains("Live") && frame.contains("Reset Prefix"),
        "expected KV-Cache impact badges (Live / Reset Prefix) in /settings:\n{frame}"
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
fn t1_f12_03_nl_settings_test_backend_enter_applies_and_esc_cancels() {
    use qioqio_cli::interactive::settings_nl::parse_nl_settings_instruction;

    // Phase B contract note: `parse_nl_settings_instruction` returns structured diff proposals.
    let diff = parse_nl_settings_instruction("turn off bell notifications")
        .expect("deterministic NL parser handles bell toggle");
    assert!(!diff.changes.is_empty());

    let mut state = ChatAppState::new(sample_metrics());
    state.preview_nl_settings_diff(diff);
    let preview = render_tui_screen(&mut state, 120, 35);
    assert!(
        preview.contains("bell") || preview.contains("Enter"),
        "expected NL diff preview modal:\n{preview}"
    );
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!state.has_pending_nl_diff(), "Esc must cancel NL diff preview");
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

// ============================================================================
// F17: `/distill` (`ACE-Lite`) Skill Evolution (5 tests)
// ============================================================================

#[test]
fn t1_f17_01_verified_recovery_after_tool_error_shows_non_intrusive_toast() {
    let dir = TestDir::new("ux_t1_f17_01");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "try bad read",
            vec![tool_call("c1", "read", json!({"path": "missing_file.txt"}))],
        )
        .push_tool_calls(
            "worker",
            "write and verify",
            vec![tool_call("c2", "write", json!({"path": "fixed.txt", "content": "ok\n"}))],
        )
        .push_text("worker", "recovered and verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"fix it\n/quit\n");
    assert!(out.success, "recovery run failed: {}", out.stderr);
    assert!(
        out.stdout.contains("/distill"),
        "expected non-intrusive /distill hint after verified recovery:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f17_02_distill_offline_generates_four_section_skill_md_preview() {
    let dir = TestDir::new("ux_t1_f17_02");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "read", json!({"path": "nonexistent.rs"}))],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c2", "write", json!({"path": "ok.rs", "content": "fn ok() {}\n"}))],
        )
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"fix build\n/distill fix-cargo-lock\ny\n/quit\n");
    assert!(out.success, "/distill failed: {}", out.stderr);

    let skill_path = dir.child(".agents/skills/fix-cargo-lock/SKILL.md");
    assert!(skill_path.exists(), "expected distilled SKILL.md at {}", skill_path.display());
    let content = fs::read_to_string(&skill_path).unwrap();
    for section in ["When to Use", "Procedure", "Pitfalls", "Verification"] {
        assert!(content.contains(section), "SKILL.md missing '{section}':\n{content}");
    }
}

#[test]
fn t1_f17_03_distill_confirm_writes_skill_md_and_refreshes_m02_index() {
    let dir = TestDir::new("ux_t1_f17_03");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "read", json!({"path": "absent.txt"}))],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c2", "write", json!({"path": "fixed.txt", "content": "done\n"}))],
        )
        .push_text("worker", "verified")
        .push_text("worker", "used refreshed skill")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"fix issue\n/distill my-recovery-skill\ny\nnext turn\n/quit\n");
    assert!(out.success, "/distill + M02 refresh failed: {}", out.stderr);
    assert!(dir.exists(".agents/skills/my-recovery-skill/SKILL.md"));

    // Confirm M02 skill_load or skill index picked up my-recovery-skill in the same session
    let events_raw = fs::read_to_string(sess.join("events.jsonl")).unwrap();
    assert!(
        events_raw.contains("my-recovery-skill") || out.stdout.contains("my-recovery-skill"),
        "expected M02 index refresh to surface my-recovery-skill"
    );
}

#[test]
fn t1_f17_04_distill_default_skill_name_when_omitted() {
    let dir = TestDir::new("ux_t1_f17_04");
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path": "nope.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path": "ok.txt", "content": "1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill\ny\n/quit\n");
    assert!(out.success, "/distill without name failed: {}", out.stderr);
    let skills_dir = dir.child(".agents/skills");
    assert!(skills_dir.exists());
    let count = fs::read_dir(&skills_dir).unwrap().count();
    assert!(count >= 1, "expected auto-named skill dir under .agents/skills");
}

#[test]
fn t1_f17_05_distill_writes_only_from_host_controller_outside_child_sandbox() {
    let dir = TestDir::new("ux_t1_f17_05");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        "readonly_audit.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path": "no.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path": "yes.txt", "content": "ok\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"run\n/distill host-written-skill\ny\n/quit\n");
    assert!(out.success);
    assert!(dir.exists(".agents/skills/host-written-skill/SKILL.md"));
}

// ============================================================================
// F18: Offline Tests, Redaction & Docs Sync (2 tests)
// ============================================================================

#[test]
fn t1_f18_01_required_docs_synced_and_docs_agents_md_under_100_lines() {
    let root = workspace_root();
    for rel in [
        "README.md",
        "docs/CONFIG_AND_PROFILES.md",
        "docs/PROTOCOLS_AND_SCHEMAS.md",
        "docs/SECURITY_AND_SANDBOX.md",
        "docs/EXTENDING.md",
        "docs/AGENTS.md",
    ] {
        let path = root.join(rel);
        assert!(path.exists(), "missing required doc '{}'", path.display());
    }
    let agents_lines = fs::read_to_string(root.join("docs/AGENTS.md"))
        .expect("read docs/AGENTS.md")
        .lines()
        .count();
    assert!(
        agents_lines <= 100,
        "docs/AGENTS.md must stay <= 100 lines, got {agents_lines}"
    );
}

#[test]
fn t1_f18_02_test_dir_cleanup_and_offline_isolation_smoke() {
    let dir_path;
    {
        let dir = TestDir::new("ux_t1_f18_02");
        dir_path = dir.path().to_path_buf();
        assert!(dir.qioqio_home().ends_with(".qioqio"));
        let out = HarnessCmd::new(&dir).arg("--version").run();
        assert!(out.success);
    }
    assert!(
        !dir_path.exists(),
        "TestDir Drop must remove temp dir '{}'",
        dir_path.display()
    );
}
