//! CONFIRMED-BUG reproductions for `qioqio-cli` (unconditional regression gates).
//!
//! Every test below asserts the **correct** behaviour. While the defect is still present the
//! assertion fails. These gates now run unconditionally under `cargo test --workspace` so any
//! regression stays red. Root-cause analysis and minimal fix diffs: `REDTEAM_AUDIT_REPORT.md`
//! (IDs `RT-CLI-xx`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::interactive::controller::SessionMetrics;
use qioqio_cli::interactive::file_picker::{complete_at_file_token, expand_at_file_references};
use qioqio_cli::interactive::hitl::HitlUiRequest;
use qioqio_cli::interactive::settings::PendingSettingsDiff;
use qioqio_cli::interactive::tui::{attach_hitl_request, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::{AgentId, SessionId, TokenUsage};
use qioqio_plugins::m10_safety_guard::{AskUserRequest, AskUserResponse};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::oneshot;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_cli_bugs_{tag}_{}_{}",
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
        step_count: 1,
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.0,
        head_event_id: None,
    }
}

fn fresh_state() -> (ChatAppState, Scratch) {
    let mut state = ChatAppState::new(sample_metrics());
    let scratch = Scratch::new("state");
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

/// Renders through the real `tui_render::render`, trapping any panic with its message.
fn draw(state: &mut ChatAppState, w: u16, h: u16) -> Result<String, String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal
            .draw(|f| tui_render::render(f, state))
            .expect("draw must not error");
    }));
    match result {
        Ok(()) => Ok(buffer_text(terminal.backend())),
        Err(payload) => Err(
            payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".to_owned()),
        ),
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-01: `/settings` NL diff modal panics on 6..9 row terminals
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_01_nl_diff_modal_panics_on_6_to_9_row_terminals() {
    let (mut state, _scratch) = fresh_state();
    state.pending_nl_diff = Some(PendingSettingsDiff {
        instruction: "set reasoning effort high".to_owned(),
        changes: Vec::new(),
    });
    let mut panics = Vec::new();
    for h in 6u16..=9 {
        for w in [20u16, 40, 80, 120] {
            if let Err(msg) = draw(&mut state, w, h) {
                panics.push(format!("{w}x{h}: {msg}"));
            }
        }
    }
    assert!(
        panics.is_empty(),
        "CONFIRMED BUG RT-CLI-01 (palette_render.rs render_nl_diff_modal): the NL settings diff \
         modal crashes the whole TUI on terminals that are >= 20 cols and 6..9 rows tall \
         (e.g. a tmux split pane). Panicking geometries:\n{}",
        panics.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-02: `@file` completion panics after any multi-byte whitespace
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_02_file_token_completion_panics_after_multibyte_whitespace() {
    let scratch = Scratch::new("completion");
    std::fs::write(scratch.0.join("src.rs"), "fn main() {}\n").expect("seed file");
    // NBSP (2 bytes), ideographic space (3 bytes), U+2028 (3 bytes) are all `char::is_whitespace`.
    let lines = [
        "note\u{00a0}@src".to_owned(),
        "note\u{3000}@src".to_owned(),
        "note\u{2028}@src".to_owned(),
    ];
    let mut panics = Vec::new();
    for line in &lines {
        let owned = line.clone();
        let dir = scratch.0.clone();
        let res = std::panic::catch_unwind(move || {
            complete_at_file_token(&dir, &owned, owned.len())
        });
        match res {
            Ok(Some((_start, matches))) => assert!(
                matches.iter().any(|(rel, _)| rel == "src.rs"),
                "completion must offer src.rs for {line:?}"
            ),
            Ok(None) => panics.push(format!("{line:?}: token not recognised")),
            Err(payload) => panics.push(format!(
                "{line:?}: {}",
                payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_default()
            )),
        }
    }
    assert!(
        panics.is_empty(),
        "CONFIRMED BUG RT-CLI-02 (file_picker.rs complete_at_file_token): `rfind(char::is_whitespace) \
         + 1` lands inside a 2/3-byte whitespace char, so plain-REPL Tab completion of `@file` after \
         NBSP / ideographic space / U+2028 (typical when pasting from web/Office text) panics:\n{}",
        panics.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-03: ask_user default silently overrides the highlighted option
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_03_ask_user_default_option_overrides_highlighted_selection() {
    let (mut state, _scratch) = fresh_state();
    let (tx, rx) = oneshot::channel::<AskUserResponse>();
    attach_hitl_request(
        &mut state,
        HitlUiRequest::AskUser {
            request: AskUserRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string("worker"),
                question: "Deploy to production now?".to_owned(),
                options: vec!["yes".to_owned(), "no".to_owned()],
                default_option: Some("yes".to_owned()),
                    high_risk: false,
    },
            reply: tx,
        },
    );
    // The operator highlights `[2:no]` (rendered with the selection style) and confirms.
    handle_key_event(&mut state, key(KeyCode::Down));
    handle_key_event(&mut state, key(KeyCode::Enter));
    let resp = rx.blocking_recv().expect("modal answered");
    assert_eq!(
        resp.answer, "no",
        "CONFIRMED BUG RT-CLI-03 (hitl.rs submit_ask_user): with empty free-text answer the \
         `default_option` outranks the option the operator explicitly highlighted with Up/Down, so \
         selecting `no` and pressing Enter submits `yes`. In a HITL confirmation dialog this silently \
         inverts the human's decision."
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-04: paste-pill expansion re-anchors on the first textual occurrence
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_04_paste_pill_expansion_mis_anchors_when_payload_contains_a_pill_label() {
    let (mut state, _scratch) = fresh_state();
    let label = qioqio_cli::interactive::paste_pill::format_pill_label(5, state.locale);
    // Pill A: a >=5-line paste whose *content* happens to contain pill B's future label text
    // (e.g. a terminal capture of an earlier qioqio session pasted back in).
    let b_label = format!("{label} #2");
    let a_raw = format!("alpha\nbeta\ngamma\ndelta\n{b_label} tail");
    state.handle_bracketed_paste(&a_raw);
    // Pill B: ordinary 5-line paste; its label becomes "<base> #2" because A already holds the base.
    let b_raw = vec!["B".repeat(79); 5].join("\n");
    state.handle_bracketed_paste(&b_raw);
    assert_eq!(state.paste_pills.len(), 2);
    assert_eq!(
        state.paste_pills.iter().map(|p| p.display.as_str()).collect::<Vec<_>>(),
        vec![label.as_str(), format!("{label} #2").as_str()],
        "precondition: A holds the base label, B holds the suffixed one"
    );

    let expanded = state.take_expanded_input();
    assert_eq!(
        expanded, format!("{a_raw}{b_raw}"),
        "CONFIRMED BUG RT-CLI-04 (paste_pill.rs take_expanded_text): expansion resolves each pill by \
         `text.find(display)` over the whole buffer, so B's label found *inside A's expanded raw \
         text* is replaced there; B's real placeholder stays literal and B's payload lands in the \
         wrong place. The submitted prompt is corrupted."
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-05: `@file` silently drops non-ASCII files larger than 32 KiB
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_05_expand_at_file_references_drops_non_ascii_files_over_32kib() {
    let scratch = Scratch::new("attach");
    // 32768 % 3 == 2, so the hard 32768-byte cut always lands inside a 3-byte CJK char.
    std::fs::write(scratch.0.join("big_zh.md"), "汉".repeat(14_000)).expect("seed CJK file");
    std::fs::write(scratch.0.join("small_zh.md"), "你好，世界".repeat(10)).expect("seed small CJK");
    std::fs::write(scratch.0.join("big_ascii.md"), "A".repeat(40_000)).expect("seed ASCII file");

    let small = expand_at_file_references(&scratch.0, "see @small_zh.md");
    assert!(small.contains("[Attached Workspace Files]"), "control: small CJK attaches");
    let ascii = expand_at_file_references(&scratch.0, "see @big_ascii.md");
    assert!(
        ascii.contains("...[truncated]"),
        "control: >32KiB ASCII file attaches truncated"
    );

    let big = expand_at_file_references(&scratch.0, "see @big_zh.md");
    assert!(
        big.contains("[Attached Workspace Files]") && big.contains("汉"),
        "CONFIRMED BUG RT-CLI-05 (file_picker.rs expand_at_file_references): the 32 KiB cut is a raw \
         byte slice; for a >32KiB CJK/emoji file the cut lands mid-char, `from_utf8` fails and the \
         `continue` drops the attachment with no marker or warning. The model never sees the file \
         the user referenced. Got: {big:?}"
    );
}
