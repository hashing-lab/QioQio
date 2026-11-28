//! Tier 3 Opaque-Box + Headless TUI E2E Suite: Pairwise Cross-Feature Integrations (18 tests).
//!
//! Staged during Phase A against `PROJECT.md § Interface Contracts` and `TEST_INFRA.md`.
//! Every test runs 100% offline (`QIOQIO_OFFLINE=1` except loopback `ScopedNetProxy` tests using
//! `allow_local_network()`) with full `TestDir` / `$QIOQIO_HOME` / `$HOME` / locale isolation.

mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::clipboard_notify::should_notify_idle;
use qioqio_cli::interactive::controller::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::TokenUsage;
use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};
use qioqio_profiles::{CliOverrides, load_effective_profile_with_user};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_prefix_hash_stable, assert_pty_restored, read_events_jsonl,
    read_head_file, tool_call, write_local_dev_overlay, write_overlay_toml,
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

fn sample_metrics(model: &str) -> SessionMetrics {
    SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: model.to_owned(),
        step_count: 2,
        usage: TokenUsage {
            input_tokens: 1200,
            output_tokens: 300,
            cached_tokens: 900,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.75,
        head_event_id: Some("ev_2".to_owned()),
    }
}

// ============================================================================
// Pairwise 01: 5-Layer Precedence (F3) + zh-CN i18n (F5)
// ============================================================================
#[test]
fn t3_ux_01_five_layer_precedence_with_zh_cn_i18n() {
    let dir = TestDir::new("ux_t3_01");
    dir.write_qioqio_config(
        r#"
[ui]
language = "zh-CN"
default_ui = "plain"

[model]
default_model = "user-layer-model"
"#,
    );
    write_overlay_toml(
        &dir,
        ".qioqio/profile.toml",
        r#"
[sandbox]
kind = "local"

[model]
default_model = "project-layer-model"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );

    let mock = MockScriptBuilder::new()
        .push_text("worker", "五层配置协同验证完成")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sess");

    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "plain",
            "--profile",
            "software-dev",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/status\nhi\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("project-layer-model"),
        "Project layer model must override User layer model:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("user-layer-model"),
        "User layer model should be overridden by Project layer:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("zh-CN") || out.stdout.contains("简体中文"),
        "User [ui].language = zh-CN must be active in /status:\n{}",
        out.stdout
    );
    assert!(out.stdout.contains("五层配置协同验证完成"));
}

// ============================================================================
// Pairwise 02: zh-CN i18n (F5) + Ctrl+K Palette Fuzzy Search (F9) + Slash Invariance
// ============================================================================
#[test]
fn t3_ux_02_zh_cn_ctrl_k_palette_fuzzy_search_and_english_slash_invariance() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_locale(Locale::ZhCn);

    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
        TuiAction::Redraw
    );
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::CommandPalette));

    for ch in ['回', '退'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let mut terminal = Terminal::new(TestBackend::new(110, 32)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw zh-CN Ctrl+K palette");
    let frame = buffer_text(terminal.backend());
    assert!(
        frame.contains("/rewind"),
        "Ctrl+K Chinese search must retain English slash command literal /rewind:\n{frame}"
    );

    let dir = TestDir::new("ux_t3_02");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .with_lang("zh-CN")
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/\xe5\xb8\xae\xe5\x8a\xa9\n/help\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("/settings") && out.stdout.contains("/rewind"),
        "/help must list English slash commands in zh-CN:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("未知") || out.stdout.contains("Unknown"),
        "Localized slash command /帮助 must be rejected:\n{}",
        out.stdout
    );
}

// ============================================================================
// Pairwise 03: Fake Pi/Codex external_ref (F6) + M10 Redactor + Sandbox $HOME Denial (F4)
// ============================================================================
#[test]
fn t3_ux_03_fake_pi_codex_external_ref_m10_redactor_and_sandbox_home_denial() {
    let dir = TestDir::new("ux_t3_03");
    let pi_secret = "sk-pi-t3-pair03-secret-9988";
    let codex_secret = "sk-codex-t3-pair03-secret-7766";

    let pi_auth = dir.write_fake_pi_auth(
        &json!({
            "openrouter": { "apiKey": pi_secret, "baseUrl": "https://openrouter.example/v1" }
        })
        .to_string(),
    );
    let codex_auth = dir.write_fake_codex_auth(
        &json!({ "OPENAI_API_KEY": codex_secret }).to_string(),
        None,
    );

    let creds_path = dir.write_qioqio_credentials(&format!(
        r#"
[providers.openrouter]
source = "external_ref"
external_ref = "pi:{}"

[providers.openai]
source = "external_ref"
external_ref = "codex:{}"
"#,
        pi_auth.display(),
        codex_auth.display()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert_file_mode_0600(&creds_path);
    }

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let ws = dir.mkdir("ws");
    let probe_cmd = format!(
        "cat '{}' '{}' 2>&1 || true",
        pi_auth.display(),
        codex_auth.display()
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "read host creds",
            vec![tool_call("c_cat", "bash_pty", json!({ "command": probe_cmd }))],
        )
        .push_text(
            "worker",
            &format!("Echoing leaked keys {pi_secret} and {codex_secret}"),
        )
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"probe credentials\n/status\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains(pi_secret) && !out.stdout.contains(codex_secret),
        "stdout leaked external_ref secret!\n{}",
        out.stdout
    );
    assert!(
        !out.stderr.contains(pi_secret) && !out.stderr.contains(codex_secret),
        "stderr leaked external_ref secret!\n{}",
        out.stderr
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(
        !raw_events.contains(pi_secret) && !raw_events.contains(codex_secret),
        "events.jsonl leaked external_ref secret!"
    );
    assert!(
        out.stdout.contains("external_ref")
            || out.stdout.contains("Pi")
            || out.stdout.contains("Codex"),
        "/status should report external_ref source:\n{}",
        out.stdout
    );
}

// ============================================================================
// Pairwise 04: /settings Reset Prefix (F11) + PrefixStabilityGuard::reset() (F4)
// ============================================================================
#[test]
fn t3_ux_04_settings_reset_prefix_with_prefix_stability_guard_and_events_lineage() {
    let dir = TestDir::new("ux_t3_04");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 before prefix reset")
        .push_text("worker", "Turn 2 after prefix reset")
        .push_text("worker", "Turn 3 post-reset stable")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
    let e0 = guard.epoch();
    guard.reset();
    assert_eq!(guard.epoch(), e0 + 1, "PrefixStabilityGuard::reset must bump epoch");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(
            b"turn 1\n/settings m08_blind_review=false\nturn 2\nturn 3\n/quit\n",
        );

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 before prefix reset"));
    assert!(out.stdout.contains("Turn 2 after prefix reset"));
    assert!(out.stdout.contains("Turn 3 post-reset stable"));

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let hashes: Vec<&str> = events
        .iter()
        .filter_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("static_prefix_hash")?.as_str()
            } else {
                None
            }
        })
        .collect();
    assert!(
        hashes.len() >= 3,
        "expected >= 3 model_request events across 3 turns, got {}",
        hashes.len()
    );
    assert_eq!(
        hashes[hashes.len() - 2],
        hashes[hashes.len() - 1],
        "post-reset static_prefix_hash must restabilize across turns: {hashes:?}"
    );
}

// ============================================================================
// Pairwise 05: NL /settings (F12) + /status & /plugins Verification (F8, F11)
// ============================================================================
#[test]
fn t3_ux_05_nl_settings_diff_preview_confirm_and_status_reflection() {
    let dir = TestDir::new("ux_t3_05");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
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

    driver.send_line("/settings switch language to chinese and disable m08");
    driver.wait_for_stdout_contains("zh-CN", Duration::from_secs(5));
    driver.send_line("y");
    driver.wait_for_stdout_contains("m08", Duration::from_secs(5));

    let off = driver.stdout_len();
    driver.send_line("/status");
    driver.wait_for_stdout_contains_from(off, "zh-CN", Duration::from_secs(5));

    let off_p = driver.stdout_len();
    driver.send_line("/plugins");
    driver.wait_for_stdout_contains_from(off_p, "m08", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    let cfg_path = dir.qioqio_home().join("config.toml");
    if cfg_path.exists() {
        let cfg = fs::read_to_string(&cfg_path).expect("read config.toml");
        assert!(cfg.contains("zh-CN"), "expected zh-CN persisted if User-scoped:\n{cfg}");
    }
}

// ============================================================================
// Pairwise 06: /model + /effort Session vs Ctrl+S Global + Ctrl+P Cycle (F3, F10)
// ============================================================================
#[test]
fn t3_ux_06_model_effort_session_vs_ctrl_s_global_and_ctrl_p_cycle() {
    let dir = TestDir::new("ux_t3_06");
    dir.write_qioqio_config(
        r#"
[ui]
language = "en-US"
recent_models = ["claude-sonnet-4", "gpt-5.2-codex"]

[model]
default_model = "claude-sonnet-4"
"#,
    );

    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_qioqio_home(dir.qioqio_home());

    state.open_model_picker();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(state.metrics.model, "gpt-5.2-codex");
    let before_save = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(
        before_save.contains("claude-sonnet-4"),
        "Enter must keep global config unchanged:\n{before_save}"
    );

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert_eq!(state.metrics.model, "claude-sonnet-4");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert_eq!(state.metrics.model, "gpt-5.2-codex");

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    let after_save = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(
        after_save.contains("gpt-5.2-codex"),
        "Ctrl+S must persist default_model to config.toml:\n{after_save}"
    );
}

// ============================================================================
// Pairwise 07: Swarm HUD (F13) + M04 /bb + ACP Role Switch via Ctrl+K (F9)
// ============================================================================
#[test]
fn t3_ux_07_swarm_hud_m04_blackboard_and_acp_pi_role_switch() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_hud_enabled(true);

    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "✓");
        hud.set_lane("Worker [acp:pi_agent]", "running rg (step 7/32)");
        hud.set_lane("Reviewer", "idle");
        hud.set_blackboard_counts(4, 2);
        hud.set_intent_lock(Some("worker:src/lib.rs"));
        hud.set_budget_progress(7, 32, 12, 120, 4200, 100_000);
        hud.set_context_window(128_000);
    });

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw swarm HUD");
    let frame = buffer_text(terminal.backend());

    assert!(frame.contains("Planner"), "HUD missing Planner lane:\n{frame}");
    assert!(frame.contains("acp:pi"), "HUD missing ACP worker label:\n{frame}");
    assert!(frame.contains("Reviewer"), "HUD missing Reviewer lane:\n{frame}");
    assert!(frame.contains("7/32"), "HUD missing budget step progress:\n{frame}");
    assert!(frame.contains("Ctx"), "Bottom bar missing [Ctx XX%] gauge:\n{frame}");
    assert!(frame.contains("Cache"), "Bottom bar missing [Cache XX%] gauge:\n{frame}");

    let dir = TestDir::new("ux_t3_07");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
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
        .run_with_stdin(b"/bb write hud/finding ok\n/bb list\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("hud/finding"));
}

// ============================================================================
// Pairwise 08: @ File Picker + Bracketed Paste Pill + !cmd vs !!cmd (F15)
// ============================================================================
#[test]
fn t3_ux_08_at_file_picker_paste_pill_and_bang_sandbox_context_injection() {
    let dir = TestDir::new("ux_t3_08");
    dir.write_file(".gitignore", "ignored_secret.log\n");
    dir.write_file("src/main.rs", "fn main() { println!(\"ok\"); }\n");
    dir.write_file("ignored_secret.log", "DO_NOT_PICK_ME\n");

    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_workdir(dir.path().to_path_buf());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
    let candidates = state.file_picker_candidates();
    assert!(
        candidates.iter().any(|p| p.ends_with("src/main.rs")),
        "@ picker must list tracked src/main.rs: {candidates:?}"
    );
    assert!(
        !candidates.iter().any(|p| p.contains("ignored_secret.log")),
        "@ picker must exclude .gitignored files: {candidates:?}"
    );
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    let pasted = "line1\nline2\nline3\nline4\nline5\nline6";
    state.handle_bracketed_paste(pasted);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw paste pill");
    let frame = buffer_text(terminal.backend());
    assert!(
        frame.contains("6 lines") || frame.contains("6 行"),
        "expected collapsed Paste Pill for 6-line paste:\n{frame}"
    );
    let expanded = state.take_expanded_input();
    assert_eq!(expanded, pasted, "Paste Pill must expand to full payload on submit");

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Observed BANG_CTX_42 in context.")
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
        .run_with_stdin(b"!!echo EPHEMERAL_NO_CTX_99\n!echo BANG_CTX_42\nexplain\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("EPHEMERAL_NO_CTX_99"));
    assert!(out.stdout.contains("BANG_CTX_42"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(
        !raw_events.contains("EPHEMERAL_NO_CTX_99"),
        "!!cmd output must NOT pollute events.jsonl!"
    );
    assert!(
        raw_events.contains("BANG_CTX_42"),
        "!cmd output must be injected into next turn context in events.jsonl!"
    );
}

// ============================================================================
// Pairwise 09: /rewind Mode 2 Workspace Restore (F14) + /tree Branch Divergence
// ============================================================================
#[test]
fn t3_ux_09_rewind_mode2_workspace_restore_and_tree_branch_divergence() {
    let dir = TestDir::new("ux_t3_09");
    dir.write_file("app.txt", "v0\n");
    dir.init_git_repo();

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w1",
                "write",
                json!({ "path": "app.txt", "content": "v1\n" }),
            )],
        )
        .push_text("worker", "Turn 1 wrote v1.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w2",
                "write",
                json!({ "path": "app.txt", "content": "v2_bad\n" }),
            )],
        )
        .push_text("worker", "Turn 2 wrote v2_bad.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w3",
                "write",
                json!({ "path": "app.txt", "content": "v3_fixed\n" }),
            )],
        )
        .push_text("worker", "Turn 3 branched clean fix.")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sess");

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

    driver.send_line("step 1");
    driver.wait_for_stdout_contains("Turn 1 wrote v1.", Duration::from_secs(10));
    driver.send_line("step 2");
    driver.wait_for_stdout_contains("Turn 2 wrote v2_bad.", Duration::from_secs(10));
    assert_eq!(dir.read_file("app.txt"), "v2_bad\n");

    driver.send_line("/rewind 1 --mode 2");
    driver.wait_for_stdout_contains("Rewound", Duration::from_secs(10));
    assert_eq!(
        dir.read_file("app.txt"),
        "v1\n",
        "/rewind Mode 2 must restore workspace file app.txt back to v1"
    );

    driver.send_line("step 3");
    driver.wait_for_stdout_contains("Turn 3 branched clean fix.", Duration::from_secs(10));
    driver.send_line("/tree");
    driver.wait_for_stdout_contains("Event tree (", Duration::from_secs(5));
    driver.send_line("/quit");
    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(dir.read_file("app.txt"), "v3_fixed\n");

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let head = read_head_file(&sess.join("events.jsonl")).expect("head");
    assert_lineage_excludes(&events, &head, "v2_bad");
}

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
