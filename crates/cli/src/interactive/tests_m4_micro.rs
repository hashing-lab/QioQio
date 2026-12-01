use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rustyline::Context as RustyContext;
use rustyline::completion::Completer;
use rustyline::history::DefaultHistory;
use serde_json::json;

use super::tests::{TempDirGuard, load_local_test_profile, write_mock_script};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::clipboard_notify::{
    extract_last_fenced_code_block, format_osc9_and_bell, should_notify_idle,
};
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics,
    TranscriptEntry, TranscriptKind,
};
use crate::interactive::file_picker::expand_at_file_references;
use crate::interactive::palette::PaletteMode;
use crate::interactive::plain::{
    PlainInputDriver, PlainLineReader, SlashHelper, run_plain_with_driver,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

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
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("init terminal");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("draw");
    buffer_text(terminal.backend())
}

fn mock_text_turn(content: &str) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": content,
            "tool_calls": [],
            "usage": { "input_tokens": 100, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
            "finish_reason": "stop"
        }
    })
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
fn m4_at_file_picker_respects_gitignore_excludes_git_and_expands_refs() {
    let ws = TempDirGuard::new("m4_at_picker");
    // Deliberately non-git dir with .gitignore + dummy .git/config
    std::fs::write(ws.path().join(".gitignore"), "ignored.log\nbuild/\n").expect("gitignore");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::create_dir_all(ws.path().join("build")).expect("mkdir build");
    std::fs::create_dir_all(ws.path().join(".git")).expect("mkdir .git");
    std::fs::write(ws.path().join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(ws.path().join("ignored.log"), "secret\n").expect("write ignored");
    std::fs::write(ws.path().join("build/out.bin"), "bin\n").expect("write build");
    std::fs::write(ws.path().join(".git/config"), "[core]\n").expect("write git");

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_workdir(ws.path());
    let cands = state.file_picker_candidates();
    assert!(cands.iter().any(|p| p == "src/main.rs"), "{cands:?}");
    assert!(!cands.iter().any(|p| p.contains("ignored.log")));
    assert!(!cands.iter().any(|p| p.contains("build/out.bin")));
    assert!(!cands.iter().any(|p| p.contains(".git/")));

    for ch in ['@', 'm', 'a', 'i', 'n'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::FilePicker));
    let frame = render_tui(&mut state, 120, 30);
    assert!(frame.contains("src/main.rs"), "{frame}");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(state.active_palette_mode(), None);
    assert_eq!(state.input, "@src/main.rs ");

    // Plain completion via SlashHelper
    let helper = SlashHelper::with_workdir(ws.path().to_path_buf());
    let hist = DefaultHistory::new();
    let ctx = RustyContext::new(&hist);
    let (_, pairs) = helper.complete("inspect @main", 13, &ctx).expect("complete");
    assert!(pairs.iter().any(|p| p.replacement == "@src/main.rs"));

    // Confined context expansion blocks traversal outside workdir
    let expanded = expand_at_file_references(ws.path(), "check @src/main.rs and @../etc/passwd");
    assert!(expanded.contains("[Attached Workspace Files]"));
    assert!(expanded.contains("fn main() {}"));
    assert!(!expanded.contains("root:"));
}

#[test]
fn m4_paste_pill_thresholds_atomic_backspace_and_expand_on_submit() {
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_locale(Locale::EnUs);

    // 4 lines < 300 chars stays inline
    state.apply_bracketed_paste("a\nb\nc\nd");
    let f4 = render_tui(&mut state, 100, 25);
    assert!(!f4.contains("Pasted"), "{f4}");
    assert_eq!(state.take_expanded_input(), "a\nb\nc\nd");

    // 299 chars stays inline
    let c299 = "x".repeat(299);
    state.apply_bracketed_paste(&c299);
    assert!(!render_tui(&mut state, 100, 25).contains("Pasted"));
    assert_eq!(state.take_expanded_input(), c299);

    // 5 lines collapses -> atomic Backspace deletes whole pill
    state.handle_bracketed_paste("1\n2\n3\n4\n5");
    let f5 = render_tui(&mut state, 100, 25);
    assert!(f5.contains("Pasted 5 lines") && f5.contains("Backspace"), "{f5}");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.take_expanded_input(), "");

    // 300 chars in ZH collapses and expands cleanly
    state.set_locale(Locale::ZhCn);
    let c300 = "y".repeat(300);
    state.handle_bracketed_paste(&c300);
    let f300 = render_tui(&mut state, 100, 25);
    assert!(f300.contains("已粘贴 1 行") && f300.contains("Backspace"), "{f300}");
    assert_eq!(state.take_expanded_input(), c300);
}

#[test]
fn m4_at_file_reference_backspace_deletes_whole_block() {
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_locale(Locale::EnUs);

    // Cursor at the end of the @token: Backspace removes the whole reference block.
    state.input = "look @src/main.rs done".to_owned();
    state.cursor_byte = "look @src/main.rs".len();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.cursor_byte, "look ".len());
    assert_eq!(state.take_expanded_input(), "look  done");

    // Cursor inside the block: same whole-block deletion.
    state.input = "look @src/main.rs done".to_owned();
    state.cursor_byte = "look @src/m".len();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.take_expanded_input(), "look  done");

    // Cursor after the trailing whitespace only removes the space first; with the separator
    // gone the following word merges into the token, so the next Backspace takes both.
    state.input = "look @src/main.rs done".to_owned();
    state.cursor_byte = "look @src/main.rs ".len();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.input, "look @src/main.rsdone");
    assert_eq!(state.cursor_byte, "look @src/main.rs".len());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.input, "look ");
    assert_eq!(state.cursor_byte, "look ".len());

    // A bare '@' (cursor directly after it) still deletes one plain character.
    state.input = "@".to_owned();
    state.cursor_byte = 1;
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.take_expanded_input(), "");

    // 'foo@bar' is not a reference block (the '@' does not open a token).
    state.input = "foo@bar".to_owned();
    state.cursor_byte = "foo@bar".len();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.take_expanded_input(), "foo@ba");

    // Multi-byte (CJK) token drains on char boundaries; '@' at line start is a block too.
    state.input = "看看\n@路径/文件.md 后续".to_owned();
    state.cursor_byte = "看看\n@路径/文件.md".len();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(state.cursor_byte, "看看\n".len());
    assert_eq!(state.take_expanded_input(), "看看\n 后续");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_bang_vs_double_bang_sandbox_context_injection_and_zero_pollution() {
    let ws = TempDirGuard::new("m4_bang");
    let sess = ws.path().join("sess");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_text_turn("saw bang output")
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
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let driver = PlainInputDriver::from_reader(Box::new(ScriptedReader(
        VecDeque::from(vec![
            Ok("!!echo LOCAL_ONLY_888".to_owned()),
            Ok("!echo BANG_CTX_777".to_owned()),
            Ok("follow up".to_owned()),
            Ok("/quit".to_owned()),
        ]),
        Arc::clone(&prompts),
    )));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run plain");

    let raw_events = std::fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains("LOCAL_ONLY_888"), "!! must not pollute events.jsonl");
    assert!(raw_events.contains("BANG_CTX_777"), "! output must be injected into next turn");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_new_and_resume_session_lifecycle_and_picker() {
    let ws = TempDirGuard::new("m4_new_resume");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_text_turn("sess1 reply"),
                mock_text_turn("sess2 reply")
            ]
        }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: None,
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
            Ok("first session prompt".to_owned()),
            Ok("/new".to_owned()),
            Ok("second session prompt".to_owned()),
            Ok("/resume missing-session-999".to_owned()),
            Ok("/resume".to_owned()),
            Ok("1".to_owned()),
            Ok("/quit".to_owned()),
        ]),
        Arc::clone(&prompts),
    )));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run plain new+resume");

    let recorded = prompts.lock().expect("lock");
    assert!(recorded.iter().any(|p| p == tr(Locale::EnUs, TextKey::ResumeSelectPrompt)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_ctrl_o_collapses_nonempty_tool_result_and_ctrl_y_slash_copy_osc52() {
    let mut state = ChatAppState::new(SessionMetrics::default());
    assert_eq!(state.copy_last_code_or_reply_osc52(), None);

    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:00:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            is_error: false,
            duration_ms: 5,
        },
        content: "first line\nSECOND_TOOL_LINE_HIDDEN".to_owned(),
    }));
    let folded = render_tui(&mut state, 110, 28);
    assert!(!folded.contains("SECOND_TOOL_LINE_HIDDEN"), "{folded}");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let expanded = render_tui(&mut state, 110, 28);
    assert!(expanded.contains("SECOND_TOOL_LINE_HIDDEN"), "{expanded}");

    // Fallback to prose when no code block
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:00:01Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "m".to_owned(),
            reasoning: None,
        },
        content: "Plain prose fallback.".to_owned(),
    }));
    let seq_prose = state.copy_last_code_or_reply_osc52().expect("osc52 prose");
    assert!(seq_prose.starts_with("\x1b]52;c;") && seq_prose.ends_with('\x07'));

    // Prefers last fenced code block over prose
    state.apply_controller_event(ControllerEvent::TranscriptAdded(TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T08:00:02Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "m".to_owned(),
            reasoning: None,
        },
        content: "Code:\n```rust\nfn hello_osc52() {}\n```\nDone.".to_owned(),
    }));
    assert_eq!(
        extract_last_fenced_code_block("Code:\n```rust\nfn hello_osc52() {}\n```\nDone.").as_deref(),
        Some("fn hello_osc52() {}")
    );
    let act = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert!(matches!(act, TuiAction::EmitTerminalSeq(ref s) if s.starts_with("\x1b]52;c;")));

    // Controller /copy slash command
    let ws = TempDirGuard::new("m4_copy_slash");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({ "schema_version": 1, "turns": [mock_text_turn("```py\nprint(42)\n```")] }),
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
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(cfg).await.expect("spawn");
    ctrl.submit_input("show py").await.expect("submit");
    let _ = super::tests::collect_until_idle(&mut ev_rx, 10).await;
    let out = execute_slash_command(parse_slash_command("/copy").unwrap().unwrap(), &ctrl)
        .await
        .expect("/copy");
    assert!(matches!(out, SlashOutcome::Osc52Copy { ref seq, .. } if seq.starts_with("\x1b]52;c;")));
    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn m4_mouse_drag_selection_osc52_copy_with_success_notice() {
    use base64::Engine as _;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let mut state = ChatAppState::new(SessionMetrics::default());

    // A plain click that never dragged cancels silently.
    state.begin_mouse_selection(3, 1);
    assert_eq!(state.release_mouse_selection_osc52(), None);
    assert!(state.transient_notice.is_none());
    assert!(state.mouse_selection.is_none());

    state.snapshot_screen(&Buffer::with_lines(["hello world", "rust ratatui", ""]));
    state.begin_mouse_selection(0, 0);
    state.drag_mouse_selection(4, 1);
    assert_eq!(
        state.mouse_selection_rect(),
        Some(Rect::new(0, 0, 5, 2))
    );

    let seq = state.release_mouse_selection_osc52().expect("mouse copy");
    assert!(seq.starts_with("\x1b]52;c;") && seq.ends_with('\x07'));
    let b64 = seq
        .trim_start_matches("\x1b]52;c;")
        .trim_end_matches('\x07');
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .expect("base64");
    assert_eq!(String::from_utf8(decoded).as_deref(), Ok("hello\nrust"));
    assert!(state.transient_notice.is_some());
    assert!(state.mouse_selection.is_none());

    // Reversed drag direction normalizes to the same rect.
    state.begin_mouse_selection(4, 1);
    state.drag_mouse_selection(0, 0);
    assert_eq!(
        state.mouse_selection_rect(),
        Some(Rect::new(0, 0, 5, 2))
    );
    let seq_rev = state.release_mouse_selection_osc52().expect("mouse copy rev");
    assert_eq!(seq_rev, seq);

    // Selecting only blank cells reports nothing-to-copy.
    state.snapshot_screen(&Buffer::with_lines(["   ", "   "]));
    state.begin_mouse_selection(0, 0);
    state.drag_mouse_selection(2, 1);
    assert_eq!(state.release_mouse_selection_osc52(), None);
    assert_eq!(
        state.transient_notice.as_deref(),
        Some(tr(Locale::EnUs, TextKey::Osc52NothingToCopy))
    );
}

#[test]
fn m4_bell_on_idle_threshold_osc9_and_i18n_keys() {
    assert!(!should_notify_idle(Duration::from_millis(14_999), true));
    assert!(!should_notify_idle(Duration::from_secs(60), false));
    assert!(should_notify_idle(Duration::from_secs(15), true));

    let seq = format_osc9_and_bell("qioqio-harness", "Ready\x07\x1bfor review");
    assert!(seq.starts_with('\x07') && seq.contains("\x1b]9;qioqio-harness: Readyfor review\x07"));

    for key in [
        TextKey::CmdHud,
        TextKey::CmdBbWrite,
        TextKey::HudEnabledNotice,
        TextKey::HudDisabledNotice,
        TextKey::RewindEmpty,
        TextKey::RewindMode1Label,
        TextKey::RewindMode2Label,
        TextKey::RewindNoSnapshotProviderWarn,
        TextKey::PastePillLabelFmt,
        TextKey::Osc52CopiedFmt,
        TextKey::Osc52NothingToCopy,
        TextKey::NewSessionStarted,
        TextKey::ResumeNoSessions,
        TextKey::BangEmptyRejected,
        TextKey::NotifyTurnDone,
        TextKey::NotifyHitlNeeded,
    ] {
        assert!(!tr(Locale::EnUs, key).is_empty());
        assert!(!tr(Locale::ZhCn, key).is_empty());
    }
    assert_eq!(parse_slash_command("/new"), Ok(Some(SlashCommand::New)));
}
