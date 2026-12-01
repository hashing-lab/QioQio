use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::TokenUsage;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics};
use crate::interactive::palette::PaletteMode;
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::rewind::{RewindMode, parse_rewind_args};
use crate::interactive::slash::{SlashOutcome, execute_slash_command, parse_slash_command};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;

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

fn render_tui(state: &mut ChatAppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("init test terminal");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("draw frame");
    buffer_text(terminal.backend())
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

fn mock_text_turn(content: &str, input_tokens: u64, output_tokens: u64, cached_tokens: u64) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": content,
            "tool_calls": [],
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "cached_tokens": cached_tokens,
                "cache_creation_tokens": 0,
                "reasoning_tokens": 0
            },
            "finish_reason": "stop"
        }
    })
}

fn mock_write_turn(call_id: &str, path: &str, content: &str) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": "",
            "tool_calls": [
                { "call_id": call_id, "name": "write", "arguments": { "path": path, "content": content } }
            ],
            "usage": { "input_tokens": 100, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
            "finish_reason": "tool_calls"
        }
    })
}

fn init_git_repo(dir: &Path) {
    std::fs::write(dir.join(".gitignore"), ".qioqio/\ntarget/\n").expect("write gitignore");
    std::fs::write(dir.join("README.md"), "# repo\n").expect("write readme");
    for args in [
        ["init", "-b", "main"].as_slice(),
        ["config", "user.email", "test@qioqio.local"].as_slice(),
        ["config", "user.name", "QioQio Test"].as_slice(),
        ["add", "."].as_slice(),
        ["commit", "-m", "init"].as_slice(),
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }
}

struct ScriptedReader(VecDeque<rustyline::Result<String>>, Arc<Mutex<Vec<String>>>);

impl PlainLineReader for ScriptedReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.1.lock().expect("lock").push(prompt.to_owned());
        self.0.pop_front().unwrap_or(Err(rustyline::error::ReadlineError::Eof))
    }
    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[test]
fn m4_hud_renders_lanes_bb_lock_budget_and_collapses_below_85_cols() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_hud_enabled(true);
    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "✓");
        hud.set_lane("Worker [acp:pi]", "running rg (step 7/32)");
        hud.set_lane("Reviewer", "idle");
        hud.set_blackboard_counts(4, 2);
        hud.set_intent_lock(Some("worker:edit_auth"));
        hud.set_budget_progress(7, 32, 12, 120, 4200, 100_000);
        hud.set_context_window(128_000);
    });

    let frame_120 = render_tui(&mut state, 120, 32);
    assert!(frame_120.contains("Planner"));
    assert!(frame_120.contains("acp:pi"));
    assert!(frame_120.contains("Reviewer"));
    assert!(frame_120.contains("worker:edit_auth"));
    assert!(frame_120.contains("7/32"));

    let frame_85 = render_tui(&mut state, 85, 24);
    assert!(frame_85.contains("Planner"), "HUD should render at 85 cols:\n{frame_85}");

    let frame_84 = render_tui(&mut state, 84, 24);
    assert!(
        !frame_84.contains("Planner ✓ -> Worker"),
        "HUD must auto-collapse at 84 cols:\n{frame_84}"
    );

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));
    let toggled_off = render_tui(&mut state, 120, 32);
    assert!(!toggled_off.contains("Planner ✓ -> Worker"));

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT));
    state.update_swarm_hud_sample(
        "Planner ✓ -> Worker [acp:pi] running -> Reviewer idle",
        3,
        1,
        Some("lock:main"),
    );
    let sample_frame = render_tui(&mut state, 120, 32);
    assert!(sample_frame.contains("lock:main"));
}

#[test]
fn m4_footer_ctx_cache_gauges_zero_clamp_and_f2_hint_preserved() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_locale(Locale::EnUs);
    let en = render_tui(&mut state, 100, 30);
    assert!(en.contains("Ctx") && en.contains("Cache 80%") && en.contains("saved ~0.8k"), "{en}");
    assert!(en.contains("F2: Toggle Mouse Copy (ON)"), "F2 hint truncated:\n{en}");

    state.set_locale(Locale::ZhCn);
    let zh = render_tui(&mut state, 100, 30);
    assert!(zh.contains("Ctx") && zh.contains("Cache 80%") && zh.contains("省 ~0.8k"), "{zh}");

    let mut zero_m = sample_metrics();
    zero_m.usage = TokenUsage::default();
    zero_m.cache_hit_rate = 0.0;
    let mut zero_state = ChatAppState::new(zero_m);
    zero_state.set_context_window(0);
    let zero_frame = render_tui(&mut zero_state, 80, 24);
    assert!(!zero_frame.contains("NaN") && !zero_frame.contains("inf"));
    assert!(zero_frame.contains("Ctx 0%"), "{zero_frame}");

    let mut over_m = sample_metrics();
    over_m.usage.input_tokens = 500_000;
    let mut over_state = ChatAppState::new(over_m);
    over_state.set_context_window(100_000);
    let over_frame = render_tui(&mut over_state, 120, 30);
    assert!(over_frame.contains("Ctx 100%"), "{over_frame}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_controller_live_hud_telemetry_bb_write_and_slash_hud() {
    let ws = TempDirGuard::new("m4_hud_ctrl");
    let sess = ws.path().join("sess");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_text_turn("hud turn ok", 1200, 80, 600)
            ]
        }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(sess),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("home")),
    };
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");
    ctrl.submit_input("hello").await.expect("submit");
    let events = collect_until_idle(&mut ev_rx, 10).await;
    assert!(events.iter().any(|e| matches!(e, ControllerEvent::HudUpdated(h) if h.last_input_tokens == 1200)));

    let cmd_bb = parse_slash_command("/bb write note_a ok").expect("parse").expect("cmd");
    let out_bb = execute_slash_command(cmd_bb, &ctrl).await.expect("bb write");
    assert!(matches!(out_bb, SlashOutcome::Output(ref s) if s.contains("note_a")));

    let cmd_hud = parse_slash_command("/hud status").expect("parse").expect("cmd");
    let out_hud = execute_slash_command(cmd_hud, &ctrl).await.expect("hud status");
    match out_hud {
        SlashOutcome::Output(text) => {
            assert!(text.contains("note_a") && text.contains("1 entries"), "{text}");
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn m4_rewind_arg_parser_supports_all_syntaxes_and_rejects_invalid() {
    assert_eq!(parse_rewind_args(&[], Locale::EnUs), Ok((None, None, false)));
    assert_eq!(
        parse_rewind_args(&["1"], Locale::EnUs),
        Ok((Some("1".to_owned()), None, false))
    );
    assert_eq!(
        parse_rewind_args(&["1", "1"], Locale::EnUs),
        Ok((Some("1".to_owned()), Some(RewindMode::MemoryOnly), false))
    );
    assert_eq!(
        parse_rewind_args(&["1", "2"], Locale::EnUs),
        Ok((Some("1".to_owned()), Some(RewindMode::MemoryAndWorkspace), false))
    );
    assert_eq!(
        parse_rewind_args(&["ev_abc", "--mode", "2"], Locale::EnUs),
        Ok((Some("ev_abc".to_owned()), Some(RewindMode::MemoryAndWorkspace), false))
    );
    assert_eq!(
        parse_rewind_args(&["2", "--mode=1"], Locale::EnUs),
        Ok((Some("2".to_owned()), Some(RewindMode::MemoryOnly), false))
    );
    assert_eq!(
        parse_rewind_args(&["ev_abc", "--mode", "2", "--force"], Locale::EnUs),
        Ok((Some("ev_abc".to_owned()), Some(RewindMode::MemoryAndWorkspace), true))
    );
    assert!(parse_rewind_args(&["1", "3"], Locale::EnUs).is_err());
    assert!(parse_rewind_args(&["--mode"], Locale::EnUs).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_rewind_mode1_memory_only_and_mode2_workspace_restore_with_git_repo() {
    let ws = TempDirGuard::new("m4_rewind_git");
    init_git_repo(ws.path());
    std::fs::write(ws.path().join("dirty_user.txt"), "keep me\n").expect("write dirty");
    let sess = ws.path().join("sess");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_write_turn("w1", "app.txt", "v1\n"),
                mock_text_turn("t1 done", 100, 20, 0),
                mock_write_turn("w2", "app.txt", "v2\n"),
                mock_text_turn("t2 done", 100, 20, 0),
                mock_write_turn("w3", "app.txt", "v2_bad\n"),
                mock_text_turn("t2b done", 100, 20, 0),
                mock_text_turn("t3 branched", 100, 20, 0)
            ]
        }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(sess.clone()),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("home")),
    };
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");

    ctrl.submit_input("make t1").await.expect("t1");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    ctrl.submit_input("make t2").await.expect("t2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(std::fs::read_to_string(ws.path().join("app.txt")).expect("read"), "v2\n");

    // Mode 1: memory rollback only, workspace stays at v2 and dirty_user.txt preserved
    let cmd1 = parse_slash_command("/rewind 1 --mode 1").expect("parse").expect("cmd");
    let out1 = execute_slash_command(cmd1, &ctrl).await.expect("rewind mode 1");
    assert!(matches!(out1, SlashOutcome::HistorySynced { ref notice, .. } if notice.contains("Rewound")));
    assert_eq!(std::fs::read_to_string(ws.path().join("app.txt")).expect("read"), "v2\n");
    assert_eq!(std::fs::read_to_string(ws.path().join("dirty_user.txt")).expect("read"), "keep me\n");

    // Turn 2b modifies app.txt to v2_bad; Mode 2 restores workspace back to v1
    ctrl.submit_input("make t2b").await.expect("t2b");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(std::fs::read_to_string(ws.path().join("app.txt")).expect("read"), "v2_bad\n");

    let cmd2 = parse_slash_command("/rewind 1 2").expect("parse").expect("cmd");
    let out2 = execute_slash_command(cmd2, &ctrl).await.expect("rewind mode 2");
    assert!(matches!(out2, SlashOutcome::HistorySynced { ref notice, .. } if notice.contains("Rewound")));
    assert_eq!(std::fs::read_to_string(ws.path().join("app.txt")).expect("read"), "v1\n");

    // Next turn branches cleanly, events.jsonl remains lossless append-only
    ctrl.submit_input("branch t3").await.expect("t3");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    let head = ctrl.event_log().head().await.expect("head").expect("some head");
    let lineage = ctrl.event_log().lineage(&head).await.expect("lineage");
    let lineage_blob = serde_json::to_string(&lineage).expect("json");
    assert!(!lineage_blob.contains("make t2b"));
    assert!(lineage_blob.contains("branch t3"));
    let all_blob = std::fs::read_to_string(sess.join("events.jsonl")).expect("read log");
    assert!(all_blob.contains("make t2b"));

    // Out-of-range & invalid ID fail closed without modifying head
    assert!(execute_slash_command(parse_slash_command("/rewind 999 1").unwrap().unwrap(), &ctrl).await.is_err());
    assert!(execute_slash_command(parse_slash_command("/rewind bogus_id 1").unwrap().unwrap(), &ctrl).await.is_err());
    assert_eq!(ctrl.event_log().head().await.expect("head").as_ref(), Some(&head));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_rewind_mode2_non_git_fails_closed_without_mutating_head() {
    let ws = TempDirGuard::new("m4_rewind_nongit");
    let sess = ws.path().join("sess");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_text_turn("t1", 100, 20, 0),
                mock_text_turn("t2", 100, 20, 0)
            ]
        }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(sess),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("home")),
    };
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");
    ctrl.submit_input("p1").await.expect("p1");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    ctrl.submit_input("p2").await.expect("p2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    let head_before = ctrl.event_log().head().await.expect("head");

    let cmd = parse_slash_command("/rewind 1 --mode 2").unwrap().unwrap();
    let err = execute_slash_command(cmd, &ctrl).await.expect_err("non-git mode 2 must fail closed");
    assert!(err.to_string().contains("NoopSnapshotProvider") || err.to_string().contains("non-git"));
    assert_eq!(ctrl.event_log().head().await.expect("head"), head_before);
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_rewind_tui_ctrl_k_palette_two_step_and_plain_cancel() {
    let mut state = ChatAppState::new(sample_metrics());
    state.set_rewind_nodes_sample(vec![("ev_1", "first turn", 2, 1)]);
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    for ch in ['r', 'e', 'w', 'i', 'n', 'd'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::RewindTimeline));
    let frame = render_tui(&mut state, 120, 32);
    assert!(frame.contains("first turn"), "{frame}");

    // Step 1 -> Step 2 mode selector -> SubmitCommand("/rewind ev_1 --mode 1")
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mode_frame = render_tui(&mut state, 120, 32);
    assert!(mode_frame.contains("Memory Only"), "{mode_frame}");
    let act = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(act, TuiAction::SubmitInput("/rewind ev_1 --mode 1".to_owned()));

    // Plain mode /rewind cancel on non-empty and empty session
    let ws = TempDirGuard::new("m4_rewind_plain");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({ "schema_version": 1, "turns": [mock_text_turn("hi", 100, 20, 0)] }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("home")),
    };
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let driver = PlainInputDriver::from_reader(Box::new(ScriptedReader(
        VecDeque::from(vec![
            Ok("/rewind".to_owned()),
            Ok("hello plain".to_owned()),
            Ok("/rewind".to_owned()),
            Ok("cancel".to_owned()),
            Ok("/quit".to_owned()),
        ]),
        Arc::clone(&prompts),
    )));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("plain rewind cancel");
    let recorded = prompts.lock().expect("lock");
    assert!(recorded.iter().any(|p| p == tr(Locale::EnUs, TextKey::RewindSelectTurnPrompt)));
}
