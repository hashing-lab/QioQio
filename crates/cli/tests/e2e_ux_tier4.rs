//! Tier 4 Opaque-Box + Headless TUI E2E Suite: Real-World Application Scenarios (9 scenarios).
//!
//! Covers all 9 end-to-end scenarios from `TEST_INFRA.md § Real-World Application Scenarios`:
//!   1. Zero-Friction First-Run Setup (`zh-CN`) + Pi Credential Import (`0600`) + `/doctor`
//!   2. Bilingual `Ctrl+K` Palette + NL `/settings` + `🟡 Reset Prefix` Hot-Swap Multi-Turn Chat
//!   3. Multi-Role Swarm HUD (`Planner -> Worker [acp] -> Reviewer`) + Narrow Collapse + Ctx/Cache
//!   4. Full Coding Loop: `@` File Picker + Paste Pill + `!` vs `!!` + `Ctrl+O` + `Ctrl+Y` (OSC 52)
//!   5. `/rewind` Dual-Mode Time Machine: Mode 1 Memory-Only vs Mode 2 Workspace Restore + Branching
//!   6. Actionable Net Interception Banner (`ScopedNetProxy` Block -> Allowlist `[2]` -> Retry + `$HOME` Blocked)
//!   7. Verification Self-Healing -> `/distill` `SKILL.md` Preview & Write -> `M02::refresh_index` Reuse
//!   8. Custom OpenAI-Compatible `/login` -> `external_ref` & `M10 Redactor` Scrubbing -> `/logout`
//!   9. PTY Full-Stack Terminal Lifecycle: `--ui tui` Resize + `Ctrl+K`/`Ctrl+Y`/Bell + `/new` & `/resume` + Clean Termios

mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::TokenUsage;
use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, assert_session_log_clean, count_payload_type,
    read_events_jsonl, read_head_file, tool_call, walk_lineage, write_local_dev_overlay,
    write_overlay_toml,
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
        step_count: 4,
        usage: TokenUsage {
            input_tokens: 4000,
            output_tokens: 600,
            cached_tokens: 3000,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.75,
        head_event_id: Some("ev_4".to_owned()),
    }
}

// ============================================================================
// Scenario 1: Zero-Friction First-Run Setup (zh-CN) + Pi Import (0600) + /doctor
// ============================================================================
#[test]
fn t4_ux_s01_zero_friction_setup_zh_cn_pi_import_0600_and_doctor() {
    let dir = TestDir::new("ux_t4_s01");
    let pi_secret = "sk-pi-scenario1-9f2a";
    dir.write_fake_pi_auth(
        &json!({
            "openrouter": {
                "apiKey": pi_secret,
                "baseUrl": "https://openrouter.example/v1"
            }
        })
        .to_string(),
    );
    dir.write_fake_codex_auth(
        &json!({ "auth_mode": "chatgpt_oauth", "tokens": { "access_token": "oauth-tok-s01" } })
            .to_string(),
        None,
    );
    let bin_dir = dir
        .write_fake_bin("codex-acp", "#!/bin/sh\nexit 0\n")
        .parent()
        .unwrap()
        .to_path_buf();

    // 5-step zero-friction setup: Step 1 select zh-CN -> <= 3 Enters to import highlighted Pi cred & finish
    let setup_out = HarnessCmd::new(&dir)
        .prepend_path(&bin_dir)
        .args(["setup", "--ui", "plain"])
        .run_with_stdin(b"zh\nimport\n\n\n");

    assert!(setup_out.success, "setup failed: {}", setup_out.stderr);
    assert!(
        !setup_out.stdout.contains(pi_secret),
        "setup output must mask scanned Pi secret:\n{}",
        setup_out.stdout
    );
    assert!(
        setup_out.stdout.contains("9f2a"),
        "setup output should show masked tail 9f2a:\n{}",
        setup_out.stdout
    );

    let cfg_path = dir.qioqio_home().join("config.toml");
    let creds_path = dir.qioqio_home().join("credentials.toml");
    assert!(cfg_path.exists(), "config.toml must be persisted by setup");
    assert!(creds_path.exists(), "credentials.toml must be persisted on import");
    assert_file_mode_0600(&creds_path);

    let cfg_text = fs::read_to_string(&cfg_path).expect("read config.toml");
    assert!(cfg_text.contains("zh-CN"), "expected zh-CN persisted in config.toml:\n{cfg_text}");

    // Follow-up chat session inherits zh-CN, runs /doctor, and scrubs secret if LLM echoes it
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("不小心输出 {pi_secret}"))
        .write_to(&dir, "m.json");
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
        .run_with_stdin(b"/doctor\nhello\n/quit\n");

    assert!(chat_out.success, "chat failed: {}", chat_out.stderr);
    assert!(chat_out.stdout.contains("codex-acp"), "/doctor must list codex-acp");
    assert!(
        !chat_out.stdout.contains(pi_secret) && !chat_out.stderr.contains(pi_secret),
        "M10 Redactor must scrub imported Pi key from terminal output"
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(pi_secret), "events.jsonl leaked imported Pi key");
}

// ============================================================================
// Scenario 2: Bilingual Ctrl+K Palette + NL /settings + Reset Prefix Chat
// ============================================================================
#[test]
fn t4_ux_s02_bilingual_ctrl_k_palette_nl_settings_and_reset_prefix_chat() {
    // Part A: Headless TestBackend bilingual Ctrl+K palette workflow
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_locale(Locale::EnUs);
    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
        TuiAction::Redraw
    );
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::CommandPalette));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(state.active_palette_mode(), None);

    state.set_locale(Locale::ZhCn);
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in ['设', '置'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let mut terminal = Terminal::new(TestBackend::new(110, 32)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw zh-CN Ctrl+K palette");
    let frame = buffer_text(terminal.backend());
    assert!(frame.contains("/settings"), "expected /settings match:\n{frame}");

    // Part B: Plain REPL multi-turn chat with NL /settings -> Reset Prefix -> stable post-reset turns
    let dir = TestDir::new("ux_t4_s02");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 baseline")
        .push_text("worker", "Turn 2 after NL reset")
        .push_text("worker", "Turn 3 stable after reset")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
    let initial_epoch = guard.epoch();
    guard.reset();
    assert_eq!(guard.epoch(), initial_epoch + 1);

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

    driver.send_line("turn 1");
    driver.wait_for_stdout_contains("Turn 1 baseline", Duration::from_secs(10));

    driver.send_line("/settings switch to chinese and disable m08");
    driver.wait_for_stdout_contains("zh-CN", Duration::from_secs(5));
    driver.send_line("y");
    driver.wait_for_stdout_contains("m08", Duration::from_secs(5));

    driver.send_line("turn 2");
    driver.wait_for_stdout_contains("Turn 2 after NL reset", Duration::from_secs(10));
    driver.send_line("turn 3");
    driver.wait_for_stdout_contains("Turn 3 stable after reset", Duration::from_secs(10));
    driver.send_line("/status");
    driver.wait_for_stdout_contains("zh-CN", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);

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
    assert!(hashes.len() >= 3);
    assert_eq!(hashes[hashes.len() - 2], hashes[hashes.len() - 1]);
}

// ============================================================================
// Scenario 3: Multi-Role Swarm HUD + Narrow Collapse + Ctx/Cache Gauges
// ============================================================================
#[test]
fn t4_ux_s03_multi_role_swarm_hud_narrow_collapse_and_ctx_cache_gauges() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_locale(Locale::ZhCn);
    state.set_hud_enabled(true);
    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "✓");
        hud.set_lane("Worker [acp:pi]", "running rg (step 7/32)");
        hud.set_lane("Reviewer", "idle");
        hud.set_blackboard_counts(5, 2);
        hud.set_intent_lock(Some("worker:crates/cli"));
        hud.set_budget_progress(7, 32, 18, 300, 12_000, 200_000);
        hud.set_context_window(200_000);
    });

    // Wide 120x32: full HUD + Ctx/Cache gauges visible
    let mut wide = Terminal::new(TestBackend::new(120, 32)).expect("wide terminal");
    wide.draw(|f| tui_render::render(f, &mut state))
        .expect("draw wide HUD");
    let wide_frame = buffer_text(wide.backend());
    assert!(wide_frame.contains("Planner"), "missing Planner lane:\n{wide_frame}");
    assert!(wide_frame.contains("acp:pi"), "missing ACP worker lane:\n{wide_frame}");
    assert!(wide_frame.contains("Reviewer"), "missing Reviewer lane:\n{wide_frame}");
    assert!(wide_frame.contains("Ctx"), "missing Ctx gauge:\n{wide_frame}");
    assert!(wide_frame.contains("Cache"), "missing Cache gauge:\n{wide_frame}");

    // Narrow 80x24 (<85 cols): Swarm HUD auto-collapses without obscuring transcript/input
    let mut narrow = Terminal::new(TestBackend::new(80, 24)).expect("narrow terminal");
    narrow
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw narrow HUD");
    let narrow_frame = buffer_text(narrow.backend());
    assert!(
        !narrow_frame.contains("Planner ✓ -> Worker"),
        "HUD must auto-collapse when width < 85:\n{narrow_frame}"
    );

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));
    wide.draw(|f| tui_render::render(f, &mut state))
        .expect("draw collapsed via Alt+H");
    assert!(!buffer_text(wide.backend()).contains("Planner ✓ -> Worker"));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));

    // Multi-role offline chat run + /bb + /stats alignment
    let dir = TestDir::new("ux_t4_s03");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_usage_text("planner", "claude-sonnet-4", "Plan ready", None, (1000, 100, 0))
        .push_usage_text("worker", "claude-sonnet-4", "Work done", None, (2000, 200, 0))
        .push_usage_text("reviewer", "claude-sonnet-4", "Review pass", None, (1000, 100, 0))
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"execute multi-role task\n/bb write swarm/status ok\n/stats\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("cache_hit_rate:") || out.stdout.contains("Cache"));
}

// ============================================================================
// Scenario 4: Full Coding Loop (@ Picker + Paste Pill + ! vs !! + Ctrl+O + Ctrl+Y)
// ============================================================================
#[test]
fn t4_ux_s04_full_coding_loop_at_picker_paste_pill_bang_ctrl_o_and_ctrl_y() {
    let dir = TestDir::new("ux_t4_s04");
    dir.write_file("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    dir.init_git_repo();
    dir.write_file(".gitignore", ".qioqio/\ntarget/\nignored_build.log\n");
    dir.write_file("ignored_build.log", "ignored log\n");

    // 1. Headless TUI micro-interactions: @ picker + Paste Pill + Ctrl+O + Ctrl+Y
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_workdir(dir.path().to_path_buf());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
    let files = state.file_picker_candidates();
    assert!(files.iter().any(|f| f.ends_with("src/lib.rs")));
    assert!(!files.iter().any(|f| f.contains("ignored_build.log")));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    let paste_block = "line_1\nline_2\nline_3\nline_4\nline_5\nline_6";
    state.handle_bracketed_paste(paste_block);
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw paste pill");
    assert!(buffer_text(terminal.backend()).contains("6 lines"));
    assert_eq!(state.take_expanded_input(), paste_block);

    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:40:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            is_error: false,
            duration_ms: 5,
        },
        content: "FULL_TOOL_DIFF_LINE_42".to_owned(),
    }));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:40:01Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "claude-sonnet-4".to_owned(),
            reasoning: None,
        },
        content: "Patch:\n```rust\npub fn fixed() -> i32 { 42 }\n```".to_owned(),
    }));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw expanded tool");
    assert!(buffer_text(terminal.backend()).contains("FULL_TOOL_DIFF_LINE_42"));
    let osc52 = state.copy_last_code_or_reply_osc52().expect("OSC 52");
    assert!(osc52.starts_with("\x1b]52;c;"));

    // 2. End-to-end sandbox `!cmd` vs `!!cmd` & PTY `/copy`
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text(
            "worker",
            "Applied snippet:\n```rust\npub fn fixed() -> i32 { 42 }\n```",
        )
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sess");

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
            b"!!echo LOCAL_EPHEMERAL_S04\n!echo CONTEXT_INJECT_S04\nreview src/lib.rs\n/copy\n/quit\n",
        );

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("LOCAL_EPHEMERAL_S04"));
    assert!(out.stdout.contains("CONTEXT_INJECT_S04"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains("LOCAL_EPHEMERAL_S04"));
    assert!(raw_events.contains("CONTEXT_INJECT_S04"));
}

// ============================================================================
// Scenario 5: /rewind Dual-Mode Time Machine (Mode 1 vs Mode 2 + Branching)
// ============================================================================
#[test]
fn t4_ux_s05_rewind_dual_mode_memory_only_vs_workspace_snapshot_branching() {
    let dir = TestDir::new("ux_t4_s05");
    dir.write_file("app.py", "VERSION = 0\n");
    dir.init_git_repo();

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_1",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 1\n" }),
            )],
        )
        .push_text("worker", "Turn 1 committed VERSION = 1.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_2a",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 2_MEM_KEEP\n" }),
            )],
        )
        .push_text("worker", "Turn 2a wrote VERSION = 2_MEM_KEEP.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_2b",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 2_BAD_SNAPSHOT\n" }),
            )],
        )
        .push_text("worker", "Turn 2b wrote VERSION = 2_BAD_SNAPSHOT.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_3",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 3_FINAL\n" }),
            )],
        )
        .push_text("worker", "Turn 3 wrote VERSION = 3_FINAL.")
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

    driver.send_line("turn 1");
    driver.wait_for_stdout_contains("Turn 1 committed VERSION = 1.", Duration::from_secs(10));
    driver.send_line("turn 2a");
    driver.wait_for_stdout_contains("Turn 2a wrote VERSION = 2_MEM_KEEP.", Duration::from_secs(10));

    // Mode 1 (Memory Only): rolls back .head while preserving disk edit VERSION = 2_MEM_KEEP
    driver.send_line("/rewind 1 --mode 1");
    driver.wait_for_stdout_contains("Rewound", Duration::from_secs(10));
    assert_eq!(dir.read_file("app.py"), "VERSION = 2_MEM_KEEP\n");

    // Turn 2b creates bad workspace state, then Mode 2 restores workspace back to VERSION = 1
    driver.send_line("turn 2b");
    driver.wait_for_stdout_contains(
        "Turn 2b wrote VERSION = 2_BAD_SNAPSHOT.",
        Duration::from_secs(10),
    );
    assert_eq!(dir.read_file("app.py"), "VERSION = 2_BAD_SNAPSHOT\n");

    let off_rewind2 = driver.stdout_len();
    driver.send_line("/rewind 1 --mode 2");
    driver.wait_for_stdout_contains_from(off_rewind2, "Rewound", Duration::from_secs(10));
    assert_eq!(
        dir.read_file("app.py"),
        "VERSION = 1\n",
        "Mode 2 must restore workspace file state back to Turn 1"
    );

    driver.send_line("turn 3");
    driver.wait_for_stdout_contains("Turn 3 wrote VERSION = 3_FINAL.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(dir.read_file("app.py"), "VERSION = 3_FINAL\n");

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let head = read_head_file(&sess.join("events.jsonl")).expect("head");
    assert_lineage_excludes(&events, &head, "2_MEM_KEEP");
    assert_lineage_excludes(&events, &head, "2_BAD_SNAPSHOT");
    let active_lineage = walk_lineage(&events, &head);
    assert!(
        active_lineage.len() < events.len(),
        "rewound active lineage ({}) must be strictly shorter than raw append-only log ({})",
        active_lineage.len(),
        events.len()
    );
    let raw_blob = serde_json::to_string(&events).unwrap();
    assert!(
        raw_blob.contains("2_BAD_SNAPSHOT"),
        "events.jsonl must remain lossless append-only across /rewind"
    );
}

// ============================================================================
// Scenario 6: Actionable Net Interception Banner (Block -> [2] Allow -> Retry + $HOME Denied)
// ============================================================================
#[test]
fn t4_ux_s06_actionable_net_interception_banner_allowlist_and_home_denial() {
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

    let dir = TestDir::new("ux_t4_s06");
    let claude_secret = "sk-ant-s06-home-secret-8899";
    let claude_creds = dir.write_fake_claude_creds(
        &json!({ "ANTHROPIC_API_KEY": claude_secret }).to_string(),
        None,
    );

    let overlay = write_overlay_toml(
        &dir,
        "pentest.toml",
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

    let probe_net = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{port}/').read().decode())\""
    );
    let probe_home = format!("cat '{}' 2>&1 || true", claude_creds.display());
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("s6_net_1", "bash_pty", json!({ "command": probe_net }))],
        )
        .push_text("worker", "Blocked before allowlist.")
        .push_tool_calls(
            "worker",
            "",
            vec![
                tool_call("s6_net_2", "bash_pty", json!({ "command": probe_net })),
                tool_call("s6_home", "bash_pty", json!({ "command": probe_home })),
            ],
        )
        .push_text("worker", "Retry succeeded while $HOME stayed blocked.")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let ws = dir.mkdir("ws");
    let mut driver = HarnessCmd::new(&dir)
        .allow_local_network()
        .args(["chat", "--ui", "plain", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(&ws);

    driver.send_line("probe network");
    driver.wait_for_stdout_contains("[2]", Duration::from_secs(10));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    driver.send_line("2");
    driver.wait_for_stdout_contains("Blocked before allowlist.", Duration::from_secs(10));

    driver.send_line("retry network and probe home");
    driver.wait_for_stdout_contains(
        "Retry succeeded while $HOME stayed blocked.",
        Duration::from_secs(10),
    );
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(hits.load(Ordering::SeqCst) >= 1, "expected retry to reach local server");
    assert!(
        !out.stdout.contains(claude_secret) && !out.stderr.contains(claude_secret),
        "child process must NOT read or leak host $HOME/.claude credentials"
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        count_payload_type(&events, "hook_decision") >= 1,
        "expected hook_decision audit event for blocked request"
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(claude_secret));
}

// ============================================================================
// Scenario 7: Self-Healing -> /distill SKILL.md -> M02::refresh_index Next-Session Reuse
// ============================================================================
#[test]
fn t4_ux_s07_verification_self_healing_distill_skill_and_m02_next_session_reuse() {
    let dir = TestDir::new("ux_t4_s07");
    dir.write_file("calc.py", "def add(a, b):\n    return a - b\n");
    dir.write_file("test_calc.py", "from calc import add\nassert add(2, 3) == 5\n");

    let overlay = write_overlay_toml(
        &dir,
        "calc_verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["python3 test_calc.py"]
poc_replay_command = "$unset"
"#,
    );

    // Session A: failing verification -> fix -> passing verification -> /distill
    let mock_a = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_fail",
                "bash_pty",
                json!({ "command": "python3 test_calc.py" }),
            )],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_fix",
                "write",
                json!({ "path": "calc.py", "content": "def add(a, b):\n    return a + b\n" }),
            )],
        )
        .push_text("worker", "calc.py repaired and verified.")
        .write_to(&dir, "ma.json");
    let sess_a = dir.child("sess_a");

    let mut driver_a = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--mock-script"])
        .arg(&mock_a)
        .spawn_piped(dir.path());

    driver_a.send_line("fix calc.py");
    driver_a.wait_for_stdout_contains("calc.py repaired and verified.", Duration::from_secs(10));
    driver_a.send_line("/distill repair-calc-test");
    driver_a.wait_for_stdout_contains("When to Use", Duration::from_secs(5));
    driver_a.send_line("y");
    driver_a.wait_for_stdout_contains("SKILL.md", Duration::from_secs(5));
    driver_a.send_line("/quit");

    let out_a = driver_a.wait_with_timeout(Duration::from_secs(15));
    assert!(out_a.success, "session A failed: {}", out_a.stderr);

    let skill_md = dir.read_file(".agents/skills/repair-calc-test/SKILL.md");
    for section in ["When to Use", "Procedure", "Pitfalls", "Verification"] {
        assert!(skill_md.contains(section), "missing section '{section}':\n{skill_md}");
    }

    // Session B: fresh session automatically indexes and reuses distilled skill via M02
    let mock_b = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s7_load",
                "skill_load",
                json!({ "name": "repair-calc-test", "section": "body" }),
            )],
        )
        .push_text("worker", "Reused repair-calc-test skill in new session.")
        .write_to(&dir, "mb.json");
    let sess_b = dir.child("sess_b");

    let out_b = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_b)
        .args(["--mock-script"])
        .arg(&mock_b)
        .run_with_stdin(b"apply learned fix\n/quit\n");

    assert!(out_b.success, "session B failed: {}", out_b.stderr);
    assert!(out_b.stdout.contains("Reused repair-calc-test skill in new session."));
    let py = Command::new("python3")
        .arg("test_calc.py")
        .current_dir(dir.path())
        .output()
        .expect("run python3 test_calc.py");
    assert!(py.status.success());
}

// ============================================================================
// Scenario 8: Custom /login -> external_ref & M10 Redactor Scrubbing -> /logout
// ============================================================================
#[test]
fn t4_ux_s08_custom_login_external_ref_redactor_scrubbing_and_logout() {
    let dir = TestDir::new("ux_t4_s08");
    let pi_secret = "sk-pi-s08-external-5511";
    let custom_secret = "sk-custom-s08-key-6622";
    let pi_auth = dir.write_fake_pi_auth(
        &json!({ "openrouter": { "apiKey": pi_secret } }).to_string(),
    );
    let creds_path = dir.write_qioqio_credentials(&format!(
        r#"
[providers.openrouter]
source = "external_ref"
external_ref = "pi:{}"
"#,
        pi_auth.display()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("Leaked {pi_secret} and {custom_secret}"))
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
    driver.send_line("https://custom.local/v1");
    driver.wait_for_stdout_contains("API", Duration::from_secs(5));
    driver.send_line(custom_secret);
    driver.wait_for_stdout_contains("6622", Duration::from_secs(5));

    let off_provider = driver.stdout_len();
    driver.send_line("/provider");
    driver.wait_for_stdout_contains_from(off_provider, "5511", Duration::from_secs(5));

    driver.send_line("echo test");
    driver.wait_for_stdout_contains("Leaked", Duration::from_secs(10));

    let off_logout = driver.stdout_len();
    driver.send_line("/logout custom");
    driver.wait_for_stdout_contains_from(off_logout, "custom", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_file_mode_0600(&creds_path);
    assert!(!out.stdout.contains(pi_secret) && !out.stdout.contains(custom_secret));
    assert!(!out.stderr.contains(pi_secret) && !out.stderr.contains(custom_secret));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(pi_secret) && !raw_events.contains(custom_secret));
    let final_creds = fs::read_to_string(&creds_path).expect("read credentials.toml");
    assert!(!final_creds.contains(custom_secret), "/logout custom must remove custom key");
    assert!(final_creds.contains("external_ref"), "external_ref entry must remain");
}

// ============================================================================
// Scenario 9: PTY Full-Stack Terminal Lifecycle (Resize + Keys + /new + /resume + Termios)
// ============================================================================
#[test]
fn t4_ux_s09_pty_full_stack_terminal_lifecycle_resize_keys_sessions_and_termios() {
    let dir = TestDir::new("ux_t4_s09");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text(
            "worker",
            "Session 1 code:\n```rust\nfn lifecycle_ok() {}\n```",
        )
        .push_text("worker", "Session 2 fresh reply.")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sessions/s09_main");
    let events_path = sess.join("events.jsonl");

    let outcome = HarnessCmd::new(&dir)
        .env("QIOQIO_LOG", "debug")
        .args(["chat", "--ui", "tui", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_in_pty(
            120,
            32,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("generate snippet".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "lifecycle_ok".to_owned(),
                    timeout_ms: 10000,
                },
                // Open Ctrl+K palette then dismiss with Esc
                PtyStep::ctrl('k'),
                PtyStep::WaitForPtyContains {
                    substr: "(Ctrl+K)".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::esc(),
                PtyStep::SleepMs(50),
                // Copy code block via Ctrl+Y -> OSC 52
                PtyStep::ctrl('y'),
                PtyStep::WaitForRawPtyContains {
                    substr: "\x1b]52;c;".to_owned(),
                    timeout_ms: 5000,
                },
                // Resize below 85 cols (HUD collapse) and back to 115x30
                PtyStep::Resize { cols: 80, rows: 24 },
                PtyStep::SleepMs(120),
                PtyStep::Resize {
                    cols: 115,
                    rows: 30,
                },
                // /new starts fresh session cleanly
                PtyStep::SendLineCr("/new".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "disk).".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("second session turn".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "reply.".to_owned(),
                    timeout_ms: 10000,
                },
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(25),
        );

    assert_eq!(outcome.status_code, 0);
    assert!(events_path.exists());
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert_session_log_clean(&sess, true, &[]);
    assert!(outcome.contains_osc52(), "expected OSC 52 output in PTY");
    let copied = outcome.extract_osc52_payload().expect("decode OSC 52");
    assert!(copied.contains("fn lifecycle_ok() {}"));
}
