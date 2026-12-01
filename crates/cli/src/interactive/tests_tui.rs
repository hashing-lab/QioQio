use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{AgentId, SessionId, TokenUsage};
use qioqio_plugins::m10_safety_guard::{ApprovalRequest, AskUserRequest};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use crate::interactive::controller::{
    ControllerEvent, RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::tui::{TuiAction, attach_hitl_request, handle_key_event};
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

fn make_entry(kind: TranscriptKind, content: &str) -> TranscriptEntry {
    TranscriptEntry {
        event_id: None,
        timestamp: "2026-11-28T05:00:00Z".to_owned(),
        agent_id: "worker".to_owned(),
        kind,
        content: content.to_owned(),
    }
}

#[test]
fn tui_renders_three_panes_status_transcript_and_slash_hints() {
    let mut state = ChatAppState::new(sample_metrics());
    state.apply_controller_event(ControllerEvent::StatusChanged(RunUiState::Running));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::User,
        "Inspect Cargo.toml",
    )));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::Steering {
            source: "user".to_owned(),
        },
        "Focus on dependencies",
    )));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::ToolResult {
            call_id: "c1".to_owned(),
            tool_name: "read".to_owned(),
            is_error: false,
            duration_ms: 12,
        },
        "ok",
    )));
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::Assistant {
            model: "claude-sonnet-4".to_owned(),
            reasoning: None,
        },
        "Dependencies look clean.",
    )));

    // Type "/st" to verify slash hints render in the bottom pane.
    for ch in ['/', 's', 't'] {
        assert_eq!(
            handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            TuiAction::Redraw
        );
    }

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("init test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw 3-pane layout");

    let text = buffer_text(terminal.backend());
    assert!(text.contains("software-dev"), "top bar missing profile: {text}");
    assert!(text.contains("worker/claude-sonnet-4"), "top bar missing model: {text}");
    assert!(text.contains("Running"), "top bar missing run state: {text}");
    assert!(text.contains("Steps:3"), "top bar missing steps: {text}");
    assert!(text.contains("Tok:1000/250"), "top bar missing tokens: {text}");
    assert!(text.contains("Cache:80.0%"), "top bar missing cache hit rate: {text}");

    assert!(text.contains("[You] Inspect Cargo.toml"), "missing user entry: {text}");
    assert!(text.contains("[Steering:user] Focus on dependencies"), "missing steering: {text}");
    assert!(text.contains("[Tool <- read ok 12ms]"), "missing tool result: {text}");
    assert!(
        text.contains("[Assistant (claude-sonnet-4)] Dependencies look clean."),
        "missing assistant reply: {text}"
    );
    assert!(text.contains("/stats"), "missing slash hint /stats: {text}");
    assert!(
        text.contains("F2: Toggle Mouse Copy (ON)"),
        "missing footer F2 hint: {text}"
    );
}

#[test]
fn tui_composer_supports_multiline_and_submission() {
    let mut state = ChatAppState::new(sample_metrics());
    for ch in ['h', 'i'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    for ch in ['b', 'y', 'e'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(state.input, "hi\nbye");

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    assert_eq!(state.input, "hi\nbye\n\n");

    let action = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, TuiAction::SubmitInput("hi\nbye\n\n".to_owned()));
    assert!(state.input.is_empty());
}

#[test]
fn tui_collapses_long_tool_output_and_toggles_with_ctrl_o() {
    let mut state = ChatAppState::new(sample_metrics());
    let long_body = (1..=20)
        .map(|i| format!("output line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::ToolResult {
            call_id: "c_long".to_owned(),
            tool_name: "bash_pty".to_owned(),
            is_error: false,
            duration_ms: 45,
        },
        &long_body,
    )));

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("init test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw collapsed");
    let collapsed_text = buffer_text(terminal.backend());
    assert!(
        collapsed_text.contains("[Ctrl+O to expand (20 lines)]"),
        "expected collapsed summary: {collapsed_text}"
    );
    assert!(
        !collapsed_text.contains("output line 18"),
        "collapsed item must hide tail lines"
    );

    let action = handle_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
    );
    assert_eq!(action, TuiAction::Redraw);

    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw expanded");
    let expanded_text = buffer_text(terminal.backend());
    assert!(
        expanded_text.contains("output line 18"),
        "Ctrl+O must expand full tool output: {expanded_text}"
    );
}

#[test]
fn tui_hitl_modals_render_and_handle_approve_reject_ask_and_ctrl_c() {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("init test terminal");
    let mut state = ChatAppState::new(sample_metrics());

    // 1. Approve modal -> [Y]
    let (tx1, rx1) = oneshot::channel();
    attach_hitl_request(
        &mut state,
        HitlUiRequest::Approve {
            request: ApprovalRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string("worker"),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "rm -rf target/tmp"}),
                reason: "high risk delete".to_owned(),
            },
            reply: tx1,
        },
    );
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw approve modal");
    let rendered = buffer_text(terminal.backend());
    assert!(rendered.contains("Approval Required"), "{rendered}");
    assert!(rendered.contains("bash_pty"), "{rendered}");
    assert!(rendered.contains("[Y] Approve"), "{rendered}");
    assert!(rendered.contains("Awaiting Approval"), "{rendered}");

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    let resp1 = rx1.blocking_recv().expect("approval response");
    assert!(resp1.approved);
    assert!(state.pending_hitl.is_none());

    // 2. Approve modal -> Ctrl+C unblocks fail-closed and cancels turn
    let (tx2, rx2) = oneshot::channel();
    attach_hitl_request(
        &mut state,
        HitlUiRequest::Approve {
            request: ApprovalRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string("worker"),
                tool_name: "write".to_owned(),
                arguments: json!({"path": "secret.txt"}),
                reason: "sensitive path".to_owned(),
            },
            reply: tx2,
        },
    );
    let act = handle_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    assert_eq!(act, TuiAction::CancelTurn);
    let resp2 = rx2.blocking_recv().expect("fail-closed cancel response");
    assert!(!resp2.approved);

    // 3. AskUser modal -> render + text input + Enter submit
    let (tx3, rx3) = oneshot::channel();
    attach_hitl_request(
        &mut state,
        HitlUiRequest::AskUser {
            request: AskUserRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string("worker"),
                question: "Which target environment?".to_owned(),
                options: vec!["staging".to_owned(), "prod".to_owned()],
                default_option: Some("staging".to_owned()),
                        high_risk: false,
        },
            reply: tx3,
        },
    );
    for ch in ['s', 't', 'a', 'g', 'e'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw ask_user modal");
    let ask_text = buffer_text(terminal.backend());
    assert!(ask_text.contains("Agent Question"), "{ask_text}");
    assert!(ask_text.contains("Which target environment?"), "{ask_text}");
    assert!(ask_text.contains("Answer: stage"), "{ask_text}");

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let resp3 = rx3.blocking_recv().expect("ask_user response");
    assert!(resp3.answered);
    assert_eq!(resp3.answer, "stage");
}

#[test]
fn tui_resize_refreshes_unicode_cjk_wrap_cache_and_strips_ansi() {
    let mut state = ChatAppState::new(sample_metrics());
    state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
        TranscriptKind::Assistant {
            model: "m".to_owned(),
            reasoning: None,
        },
        "\x1b[31m中文测试宽度\x1b[0m 🚀 abcdefghijklmnopqrstuvwxyz 1234567890",
    )));

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("init 100x30");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw wide");
    assert_eq!(state.cached_width(), 98);
    let wide_rows = state.items[0].wrapped_lines().len();
    assert!(
        state.items[0]
            .wrapped_lines()
            .iter()
            .all(|l| UnicodeWidthStr::width(l.to_string().as_str()) <= 98)
    );
    let rendered_wide = buffer_text(terminal.backend());
    assert!(!rendered_wide.contains('\x1b'));
    assert!(rendered_wide.contains("中文测试宽度"));

    // Resize to narrow width (40x20 -> inner width 38)
    terminal.backend_mut().resize(40, 20);
    state.on_resize(40, 20);
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw narrow");

    assert_eq!(state.cached_width(), 38);
    let narrow_rows = state.items[0].wrapped_lines().len();
    assert!(
        narrow_rows > wide_rows,
        "narrow resize must wrap into more visual lines ({narrow_rows} vs {wide_rows})"
    );
    for line in state.items[0].wrapped_lines() {
        let w = UnicodeWidthStr::width(line.to_string().as_str());
        assert!(w <= 38, "wrapped CJK line exceeded width 38: width={w} line={line:?}");
    }
}

#[test]
fn tui_virtual_scroll_renders_12000_lines_within_33ms_without_rewrapping() {
    let mut state = ChatAppState::new(sample_metrics());
    for i in 0..2_000usize {
        let body = format!(
            "性能测试虚拟滚动行：第 {i} 条 — line 1\nline 2 alpha\nline 3 beta\nline 4 gamma\nline 5 delta\nline 6 epsilon"
        );
        state.apply_controller_event(ControllerEvent::TranscriptAdded(make_entry(
            TranscriptKind::Assistant {
                model: "mock".to_owned(),
                reasoning: None,
            },
            &body,
        )));
    }

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("init test terminal");
    // Initial warm layout pass.
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("warm layout");
    assert!(
        state.total_rows() >= 12_000,
        "expected >= 12,000 visual rows, got {}",
        state.total_rows()
    );

    // Scroll into the middle of the 12,000-line history.
    state.scroll_up(5_000);
    assert!(!state.auto_follow);
    let wraps_before = state.wrap_recompute_count();

    // Measure a single virtual-sliced frame render in debug build.
    let start = Instant::now();
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("virtual scroll frame");
    let elapsed = start.elapsed();
    eprintln!(
        "[perf] tui_virtual_scroll_12000_lines single-frame render took {:?} ({} us) for {} total rows",
        elapsed,
        elapsed.as_micros(),
        state.total_rows()
    );

    assert_eq!(
        state.wrap_recompute_count(),
        wraps_before,
        "render must NOT re-wrap history when width is unchanged"
    );
    assert!(
        elapsed <= Duration::from_millis(33),
        "single-frame virtual scroll render exceeded 33ms budget: {elapsed:?}"
    );
}
