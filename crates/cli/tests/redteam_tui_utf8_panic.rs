//! Red-team regression suite: hostile Unicode / extreme terminal geometry must never panic the
//! `ratatui` TUI renderer or the pure key-event state machine.
//!
//! Every test here is a *standing* regression: the vectors below were fuzzed against the
//! renderer and are currently defended. Any byte-index / arithmetic regression turns them red.
//! Overlay geometry (palette, NL diff, distill, HUD, banners) and text helpers live in
//! `redteam_cli_overlays_geometry.rs`; known-open defects in `redteam_confirmed_bugs.rs`.

use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerEvent, RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use qioqio_cli::interactive::hitl::{HitlUiRequest, PendingHitlModal};
use qioqio_cli::interactive::interception::InterceptionBanner;
use qioqio_cli::interactive::mode_switch::{InteractionMode, Turn05Banner};
use qioqio_cli::interactive::tui::{TuiAction, attach_hitl_request, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::{AgentId, SessionId, TokenUsage};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::oneshot;

// ---------------------------------------------------------------------------------------------
// Hostile corpus
// ---------------------------------------------------------------------------------------------

/// 4-byte family emoji joined by zero-width joiners (7 code points / 25 bytes).
const FAMILY: &str = "👨‍👩‍👧‍👦";
/// Wide CJK + full-width latin/digits.
const CJK: &str = "中文测试全角字符ＡＢＣ１２３，。！？";
/// Regional-indicator flags, variation selectors, combining marks, decomposed Hangul, Thai, Devanagari.
const GRAPHEME_CLUSTER: &str =
    "🇨🇳🇺🇸❤️e\u{301}\u{308}\u{1112}\u{1161}\u{11ab}ภาษาไทยक़्षि\u{200d}\u{fe0f}";
/// C0/C1 controls, NUL, BEL, ESC, DEL, NEL, line/paragraph separators, bidi overrides.
const CONTROL: &str = "a\0b\x07c\x1b[31md\x7fe\u{85}f\u{2028}g\u{2029}h\u{202e}i\tk";

fn hostile() -> String {
    format!("{FAMILY}|{CJK}|{GRAPHEME_CLUSTER}|{CONTROL}")
}

/// ~104 KiB of ASCII with no whitespace at all.
fn ascii_wall() -> String {
    "A".repeat(100 * 1024 + 7)
}

/// ~120 KiB of CJK with no whitespace at all.
fn cjk_wall() -> String {
    "漢".repeat(40_000)
}

/// Every terminal geometry thrown at the renderer (`1x1`, `5x2`, `15x4`, `84x10` fold point, ...).
const SIZES: &[(u16, u16)] = &[
    (1, 1),
    (1, 2),
    (2, 1),
    (5, 2),
    (3, 3),
    (15, 4),
    (10, 5),
    (12, 6),
    (20, 6),
    (20, 8),
    (40, 9),
    (84, 10),
    (80, 24),
    (120, 40),
];

// ---------------------------------------------------------------------------------------------
// Harness helpers (self-contained; the CLI crate has no dev-dependencies)
// ---------------------------------------------------------------------------------------------

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_tui_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

fn fresh_state() -> (ChatAppState, Scratch) {
    let mut state = ChatAppState::new(sample_metrics());
    let scratch = Scratch::new("composer");
    state.set_workdir(scratch.0.clone());
    (state, scratch)
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut rows = Vec::new();
    for y in 0..buf.area.height {
        let mut row = String::new();
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            if !sym.is_empty() {
                row.push_str(sym);
            }
        }
        rows.push(row);
    }
    rows.join("\n")
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_owned()
    }
}

/// Renders `state` into a fresh `TestBackend`, trapping any panic with its message.
fn draw(state: &mut ChatAppState, w: u16, h: u16) -> Result<String, String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal
            .draw(|f| tui_render::render(f, state))
            .expect("draw must not error");
    }));
    match result {
        Ok(()) => Ok(buffer_text(terminal.backend())),
        Err(payload) => Err(panic_message(payload)),
    }
}

fn assert_clean(rendered: &str, ctx: &str) {
    assert!(
        !rendered.contains('\u{FFFD}'),
        "{ctx}: renderer split a grapheme and emitted U+FFFD:\n{rendered}"
    );
}

/// Renders at every [`SIZES`] entry; any panic or split grapheme fails with the exact geometry.
fn sweep(ctx: &str, state: &mut ChatAppState) {
    for &(w, h) in SIZES {
        match draw(state, w, h) {
            Ok(text) => assert_clean(&text, &format!("{ctx} @ {w}x{h}")),
            Err(msg) => panic!("{ctx}: renderer panicked at {w}x{h}: {msg}"),
        }
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn char_key(ch: char) -> KeyEvent {
    key(KeyCode::Char(ch))
}

fn ask_user_request(options: &[&str], default: Option<&str>) -> AskUserRequest {
    AskUserRequest {
        high_risk: false,
        session_id: SessionId::new(),
        agent_id: AgentId::from_string("worker"),
        question: format!("继续 {FAMILY}{CJK}?"),
        options: options.iter().map(|s| (*s).to_owned()).collect(),
        default_option: default.map(str::to_owned),
    }
}

fn attach_ask(
    state: &mut ChatAppState,
    options: &[&str],
    default: Option<&str>,
) -> oneshot::Receiver<AskUserResponse> {
    let (tx, rx) = oneshot::channel();
    let request = ask_user_request(options, default);
    attach_hitl_request(state, HitlUiRequest::AskUser { request, reply: tx });
    rx
}

fn assert_cursor_on_boundary(state: &ChatAppState, ctx: &str) {
    assert!(
        state.input.is_char_boundary(state.cursor_byte),
        "{ctx}: cursor_byte {} is not a char boundary of {:?}",
        state.cursor_byte,
        state.input
    );
}

fn entry(kind: TranscriptKind, agent_id: &str, content: &str) -> TranscriptEntry {
    TranscriptEntry {
        event_id: None,
        timestamp: String::new(),
        agent_id: agent_id.to_owned(),
        kind,
        content: content.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// Composer editing: byte-index panic hunt
// ---------------------------------------------------------------------------------------------

#[test]
fn composer_typing_4byte_emoji_cjk_zwj_clusters_never_panic_and_keep_cursor_on_boundary() {
    let (mut state, _scratch) = fresh_state();
    let corpus = hostile();
    for ch in corpus.chars() {
        handle_key_event(&mut state, char_key(ch));
        assert_cursor_on_boundary(&state, "insert");
    }
    // `insert_char` folds CR into LF, so the typed buffer differs only there.
    assert_eq!(state.input, corpus.replace('\r', "\n"));

    // Walk the cursor to the start, then delete forward one char at a time.
    for _ in 0..corpus.chars().count() {
        handle_key_event(&mut state, key(KeyCode::Left));
        assert_cursor_on_boundary(&state, "left");
    }
    assert_eq!(state.cursor_byte, 0);
    for _ in 0..corpus.chars().count() {
        handle_key_event(&mut state, key(KeyCode::Delete));
        assert_cursor_on_boundary(&state, "delete");
    }
    assert!(state.input.is_empty(), "delete-at-start must consume everything");

    // Re-type and backspace from the end.
    for ch in corpus.chars() {
        state.insert_char(ch);
    }
    for _ in 0..corpus.chars().count() {
        handle_key_event(&mut state, key(KeyCode::Backspace));
        assert_cursor_on_boundary(&state, "backspace");
    }
    assert!(state.input.is_empty());
}

#[test]
fn composer_home_end_newline_navigation_is_boundary_safe_with_multibyte_text() {
    let (mut state, _scratch) = fresh_state();
    state.handle_bracketed_paste(&format!(
        "{FAMILY}第一行{CJK}\n第二行{GRAPHEME_CLUSTER}\n{CONTROL}"
    ));
    assert_cursor_on_boundary(&state, "paste");
    for _ in 0..8 {
        handle_key_event(&mut state, key(KeyCode::End));
        assert_cursor_on_boundary(&state, "end");
        handle_key_event(&mut state, key(KeyCode::Home));
        assert_cursor_on_boundary(&state, "home");
        handle_key_event(&mut state, key(KeyCode::Right));
        handle_key_event(&mut state, key(KeyCode::Right));
        assert_cursor_on_boundary(&state, "right");
    }
    // Ctrl+J inserts a newline at an interior cursor (right after the 7-code-point family emoji).
    // `Home` is line-scoped, so walk to the buffer start first.
    while state.cursor_byte > 0 {
        handle_key_event(&mut state, key(KeyCode::Left));
    }
    for _ in 0..FAMILY.chars().count() {
        handle_key_event(&mut state, key(KeyCode::Right));
    }
    handle_key_event(&mut state, ctrl(KeyCode::Char('j')));
    assert_cursor_on_boundary(&state, "ctrl+j");
    assert!(state.input.starts_with(&format!("{FAMILY}\n")));
}

#[test]
fn composer_at_mention_boundary_probe_slices_only_on_char_boundaries() {
    let (mut state, _scratch) = fresh_state();
    state.insert_char('甲');
    state.insert_char('乙');
    // Cursor between two 3-byte chars: `input[..cur]` is a valid slice without trailing space,
    // so the `@` must be inserted but the file picker must NOT open.
    handle_key_event(&mut state, key(KeyCode::Left));
    handle_key_event(&mut state, char_key('@'));
    assert_eq!(state.input, "甲@乙");
    assert_cursor_on_boundary(&state, "@ between CJK");
    assert!(state.palette.is_none(), "non-boundary '@' must not open the picker");

    // After whitespace the picker opens and stays boundary-safe under hostile typing.
    state.insert_char(' ');
    handle_key_event(&mut state, char_key('@'));
    assert!(state.palette.is_some(), "whitespace-delimited '@' opens the picker");
    for ch in format!("{FAMILY}{CJK}").chars() {
        handle_key_event(&mut state, char_key(ch));
        assert_cursor_on_boundary(&state, "picker query");
    }
    let text = draw(&mut state, 80, 24).expect("picker renders");
    assert_clean(&text, "file picker");
}

#[test]
fn paste_pill_collapse_expand_roundtrip_is_boundary_safe_for_emoji_flood() {
    let (mut state, _scratch) = fresh_state();
    let payload = FAMILY.repeat(200);
    state.handle_bracketed_paste(&payload);
    assert_eq!(state.paste_pills.len(), 1, ">= 300 chars must collapse to a pill");
    assert!(state.input.chars().count() < 60, "composer shows the pill label only");
    assert_cursor_on_boundary(&state, "pill insert");

    for _ in 0..4 {
        handle_key_event(&mut state, key(KeyCode::Left));
        assert_cursor_on_boundary(&state, "left inside pill");
    }
    handle_key_event(&mut state, key(KeyCode::Backspace));
    assert!(
        state.paste_pills.is_empty(),
        "backspace inside pill removes it atomically"
    );
    assert!(state.input.is_empty());

    state.handle_bracketed_paste(&payload);
    state.insert_str(CJK);
    let expanded = state.take_expanded_input();
    assert_eq!(expanded, format!("{payload}{CJK}"));
    assert_eq!(state.cursor_byte, 0);
    assert!(state.input.is_empty());
    assert!(state.paste_pills.is_empty());
}

#[test]
fn short_paste_with_crlf_and_multibyte_keeps_cursor_boundary() {
    let (mut state, _scratch) = fresh_state();
    state.handle_bracketed_paste(&format!("{FAMILY}\r\n{CJK}\r{GRAPHEME_CLUSTER}"));
    assert_cursor_on_boundary(&state, "short paste");
    assert!(!state.input.contains('\r'), "CR/CRLF must be normalized");
    assert_eq!(state.input, format!("{FAMILY}\n{CJK}\n{GRAPHEME_CLUSTER}"));
}

// ---------------------------------------------------------------------------------------------
// Renderer geometry sweep
// ---------------------------------------------------------------------------------------------

#[test]
fn base_render_sweep_survives_extreme_sizes_with_emoji_and_100kb_walls() {
    let (mut state, _scratch) = fresh_state();
    sweep("empty composer", &mut state);
    state.input = hostile();
    state.cursor_byte = state.input.len();
    sweep("hostile composer", &mut state);
    state.input = ascii_wall();
    state.cursor_byte = state.input.len();
    sweep("100KB ASCII wall", &mut state);
    state.input = cjk_wall();
    state.cursor_byte = 0;
    sweep("120KB CJK wall", &mut state);
    // `wrap_composer` only compares the cursor byte against `char_indices`, so a mid-char value
    // must be tolerated rather than sliced.
    state.input = FAMILY.repeat(2_000);
    state.cursor_byte = 11;
    sweep("emoji wall with mid-char cursor", &mut state);
}

#[test]
fn slash_hint_and_linked_palette_survive_hostile_queries_and_tiny_sizes() {
    let (mut state, _scratch) = fresh_state();
    for ch in format!("/{FAMILY}{CJK}").chars() {
        handle_key_event(&mut state, char_key(ch));
    }
    assert!(state.palette.is_some(), "'/' opens the composer-linked palette");
    sweep("linked palette", &mut state);
    for _ in 0..6 {
        handle_key_event(&mut state, key(KeyCode::Backspace));
    }
    assert_cursor_on_boundary(&state, "linked palette backspace");
    sweep("linked palette after backspace", &mut state);
    state.palette = None;
    state.input = "/settings set 模型 👨‍👩‍👧‍👦".to_owned();
    state.cursor_byte = state.input.len();
    sweep("slash hints", &mut state);
}

#[test]
fn transcript_of_every_kind_with_hostile_content_survives_all_sizes() {
    let (mut state, _scratch) = fresh_state();
    let h = hostile();
    let worker = "worker";
    let entries = vec![
        entry(TranscriptKind::User, worker, &h),
        entry(
            TranscriptKind::Assistant {
                model: FAMILY.to_owned(),
                reasoning: Some(CJK.to_owned()),
            },
            worker,
            &ascii_wall(),
        ),
        entry(
            TranscriptKind::Steering {
                source: GRAPHEME_CLUSTER.to_owned(),
            },
            worker,
            &cjk_wall(),
        ),
        entry(
            TranscriptKind::ToolCall {
                call_id: "c1".to_owned(),
                tool_name: FAMILY.to_owned(),
                arguments: CONTROL.to_owned(),
            },
            worker,
            &FAMILY.repeat(300),
        ),
        entry(
            TranscriptKind::ToolResult {
                call_id: "c1".to_owned(),
                tool_name: CJK.to_owned(),
                is_error: true,
                duration_ms: 7,
            },
            worker,
            &CONTROL.repeat(50),
        ),
        entry(
            TranscriptKind::Verification {
                verifier: "cargo".to_owned(),
                passed: false,
            },
            worker,
            &FAMILY.repeat(500),
        ),
        entry(
            TranscriptKind::HookDecision {
                stage: "pre".to_owned(),
                plugin_id: "m10".to_owned(),
                decision: "block".to_owned(),
            },
            worker,
            &h,
        ),
        entry(
            TranscriptKind::Blackboard {
                op: "write".to_owned(),
                key: CJK.to_owned(),
            },
            worker,
            &h,
        ),
        entry(
            TranscriptKind::Compaction { summary: h.clone() },
            worker,
            &[h.as_str(); 8].join("\n"),
        ),
        entry(
            TranscriptKind::ExternalOutput {
                executor_id: CJK.to_owned(),
                stream: "stderr".to_owned(),
            },
            FAMILY,
            &h,
        ),
        entry(TranscriptKind::System, "system", &h),
        entry(TranscriptKind::Error, "system", &h),
    ];
    for e in entries {
        state.apply_controller_event(ControllerEvent::TranscriptAdded(e));
    }
    sweep("hostile transcript (collapsed)", &mut state);
    // Expand the most recent collapsible entry (the long compaction summary).
    assert!(handle_key_event(&mut state, ctrl(KeyCode::Char('o'))) == TuiAction::Redraw);
    sweep("hostile transcript (expanded)", &mut state);
    state.apply_controller_event(ControllerEvent::StatusChanged(RunUiState::Running));
    for _ in 0..3 {
        handle_key_event(&mut state, key(KeyCode::PageUp));
    }
    sweep("hostile transcript scrolled", &mut state);
    handle_key_event(&mut state, ctrl(KeyCode::Home));
    sweep("hostile transcript scrolled to top", &mut state);
}

#[test]
fn overlay_stack_renders_at_every_size_without_underflow_or_oob() {
    let (mut state, _scratch) = fresh_state();
    state.input = hostile();
    state.cursor_byte = state.input.len();

    // Turn-0.5 banner + HUD + interception banner all visible at once, with extreme counters.
    state.turn05_banner = Some(Turn05Banner {
        from_scenario: "software-dev".to_owned(),
        to_scenario: CJK.to_owned(),
        previous_mode: InteractionMode::Normal,
    });
    state.hud.set_lane(&format!("Reviewer {FAMILY}"), &format!("running {CJK}"));
    state.hud.set_intent_lock(Some(&format!("worker{FAMILY}:{CJK}")));
    state
        .hud
        .push_agent_line(&format!("worker{FAMILY}"), format!("{CJK}{CONTROL}"));
    state
        .hud
        .set_budget_progress(usize::MAX, usize::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX);
    state.hud.set_context_window(0);
    state.metrics.usage.input_tokens = u64::MAX;
    state.metrics.usage.output_tokens = u64::MAX;
    state.metrics.usage.cached_tokens = u64::MAX;
    state.metrics.cache_hit_rate = f64::NAN;
    state.metrics.step_count = usize::MAX;
    state.apply_controller_event(ControllerEvent::StatusChanged(RunUiState::AwaitingApproval));
    state.pending_interception = Some(InterceptionBanner::from_net_event(
        &format!("[{FAMILY}]:443"),
        &format!("{CJK} {CONTROL}"),
    ));
    sweep("banner+HUD+interception+hostile numbers", &mut state);

    let lane = format!("worker{FAMILY}");
    state.hud.set_focus(Some(&lane));
    for locale in [Locale::ZhCn, Locale::EnUs] {
        state.locale = locale;
        sweep(&format!("focused lane stream ({locale:?})"), &mut state);
    }
}

#[test]
fn ask_user_modal_typing_rendering_and_cjk_options_survive_all_sizes() {
    let (mut state, _scratch) = fresh_state();
    let reply = attach_ask(
        &mut state,
        &[
            &format!("是{FAMILY}"),
            &format!("否{CJK}"),
            GRAPHEME_CLUSTER,
        ],
        Some(&format!("默认{FAMILY}")),
    );
    for ch in hostile().chars() {
        handle_key_event(&mut state, char_key(ch));
        let Some(PendingHitlModal::AskUser {
            answer, cursor_byte, ..
        }) = state.pending_hitl.as_ref()
        else {
            panic!("expected ask_user modal to stay open");
        };
        assert!(
            answer.is_char_boundary(*cursor_byte),
            "ask_user cursor left a char boundary"
        );
    }
    for _ in 0..40 {
        for code in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Backspace,
        ] {
            handle_key_event(&mut state, key(code));
        }
    }
    sweep("ask_user modal", &mut state);
    // Bracketed paste lands in the modal answer, never in the composer.
    if let Some(modal) = state.pending_hitl.as_mut() {
        modal.insert_str(&format!("{FAMILY}\n{CJK}\r"));
    }
    sweep("ask_user modal after paste", &mut state);
    handle_key_event(&mut state, key(KeyCode::Esc));
    let resp = reply.blocking_recv().expect("fail-closed reply");
    assert!(!resp.answered);
    assert!(state.pending_hitl.is_none());
}

#[test]
fn approve_modal_with_hostile_fields_renders_at_every_size() {
    let (mut state, _scratch) = fresh_state();
    let (tx, rx) = oneshot::channel::<ApprovalResponse>();
    attach_hitl_request(
        &mut state,
        HitlUiRequest::Approve {
            request: ApprovalRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string(format!("worker{FAMILY}")),
                tool_name: FAMILY.repeat(40),
                arguments: serde_json::json!({ "command": format!("echo '{CJK}' {CONTROL}") }),
                reason: hostile(),
            },
            reply: tx,
        },
    );
    sweep("approve modal", &mut state);
    handle_key_event(&mut state, char_key('n'));
    let resp = rx.blocking_recv().expect("reject reply");
    assert!(!resp.approved);
    assert!(state.pending_hitl.is_none());
}
