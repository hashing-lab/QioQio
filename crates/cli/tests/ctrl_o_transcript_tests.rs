//! Integration tests for fullscreen TranscriptPane scrolling, mouse selection,
//! and Claude Code / Codex-style `Ctrl+O` Detailed Transcript Mode.

use std::sync::Arc;

use iocraft::prelude::*;
use qioqio_cli::ui_core::{
    ComposerCore, NoticeLevel, SemanticBlock, ToolCallStatus, TurnPhase, UiViewSnapshot,
};
use qioqio_cli::ui_iocraft::blocks::{LiveStreamView, render_live_stream_element};
use qioqio_cli::ui_iocraft::render_fullscreen_chat_layout;
use qioqio_cli::ui_iocraft::theme::render_element_to_plain;
use qioqio_cli::ui_iocraft::transcript_view::{
    TranscriptBuffer, TranscriptMouseOutcome, handle_transcript_scroll_key, render_block_to_canvas,
};

fn key_press_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    let mut ev = KeyEvent::new(KeyEventKind::Press, code);
    ev.modifiers = modifiers;
    ev
}

#[test]
fn scrolling_transcript_keeps_bottom_composer_and_hud_immovable() {
    let width = 80usize;
    let term_rows = 24usize;
    let cw = TranscriptBuffer::content_width(width);
    let mut buf = TranscriptBuffer::new();
    for i in 1..=30 {
        let block = SemanticBlock::SystemNoticeBlock {
            level: NoticeLevel::Info,
            message: format!("HISTORY_MSG_{i:02}"),
        };
        let canvas = Arc::new(render_block_to_canvas(&block, cw));
        buf.push_rendered(block, canvas, width);
    }

    let live = LiveStreamView::default();
    let composer = ComposerCore::new();
    let snap = UiViewSnapshot {
        model_id: "claude-sonnet-4".to_owned(),
        context_usage_pct: Some(25.0),
        ..UiViewSnapshot::default()
    };

    let mut at_bottom = render_fullscreen_chat_layout(
        &buf, None, &live, None, None, None, None, &composer, &snap, None, width, term_rows,
    );
    let plain_bottom = render_element_to_plain(&mut at_bottom, width);
    let comp_row_bottom = plain_bottom.lines().position(|l| l.contains("❯ ")).expect("composer");
    let hud_row_bottom = plain_bottom
        .lines()
        .position(|l| l.contains("[claude-sonnet-4]"))
        .expect("hud");
    assert_eq!(plain_bottom.lines().count(), term_rows);
    assert!(plain_bottom.contains("HISTORY_MSG_30"), "{plain_bottom}");
    assert!(!plain_bottom.contains("HISTORY_MSG_01"), "{plain_bottom}");

    buf.scroll_up(30, 18);
    assert!(buf.is_scrolled_up());
    let mut scrolled = render_fullscreen_chat_layout(
        &buf, None, &live, None, None, None, None, &composer, &snap, None, width, term_rows,
    );
    let plain_scrolled = render_element_to_plain(&mut scrolled, width);
    let comp_row_scrolled = plain_scrolled.lines().position(|l| l.contains("❯ ")).expect("composer");
    let hud_row_scrolled = plain_scrolled
        .lines()
        .position(|l| l.contains("[claude-sonnet-4]"))
        .expect("hud");
    assert_eq!(plain_scrolled.lines().count(), term_rows);
    assert_eq!(comp_row_scrolled, comp_row_bottom, "composer must stay permanently docked!");
    assert_eq!(hud_row_scrolled, hud_row_bottom, "HUD must stay permanently docked!");
    assert!(
        plain_scrolled.contains("HISTORY_MSG_01") || !plain_scrolled.contains("HISTORY_MSG_30")
    );
    assert!(plain_scrolled.contains("lines · End"), "{plain_scrolled}");
}

#[test]
fn mouse_drag_and_double_click_select_and_copy_ascii_and_cjk_cleanly() {
    let width = 80usize;
    let cw = TranscriptBuffer::content_width(width);
    let mut buf = TranscriptBuffer::new();
    let block = SemanticBlock::SystemNoticeBlock {
        level: NoticeLevel::Info,
        message: "hello world\n中文测试 ok".to_owned(),
    };
    let canvas = Arc::new(render_block_to_canvas(&block, cw));
    buf.push_rendered(block, canvas, width);

    let mut copied = String::new();
    let down = FullscreenMouseEvent::new(MouseEventKind::Down(MouseButton::Left), 3, 0);
    let drag = FullscreenMouseEvent::new(MouseEventKind::Drag(MouseButton::Left), 18, 1);
    let up = FullscreenMouseEvent::new(MouseEventKind::Up(MouseButton::Left), 18, 1);

    assert_eq!(
        buf.handle_mouse(down, 16, width, |_| {}),
        TranscriptMouseOutcome::Redraw
    );
    assert_eq!(
        buf.handle_mouse(drag, 16, width, |_| {}),
        TranscriptMouseOutcome::Redraw
    );
    let outcome = buf.handle_mouse(up, 16, width, |txt| copied = txt.to_owned());
    assert!(matches!(outcome, TranscriptMouseOutcome::Copied(n) if n > 0));
    assert!(copied.contains("hello world"), "copied ASCII:\n{copied:?}");
    assert!(
        copied.contains("中文测试 ok"),
        "copied CJK without extra spaces:\n{copied:?}"
    );

    let click_down = FullscreenMouseEvent::new(MouseEventKind::Down(MouseButton::Left), 4, 0);
    let click_up = FullscreenMouseEvent::new(MouseEventKind::Up(MouseButton::Left), 4, 0);
    buf.handle_mouse(click_down.clone(), 16, width, |_| {});
    assert_eq!(
        buf.handle_mouse(click_up.clone(), 16, width, |_| {}),
        TranscriptMouseOutcome::Redraw
    );
    assert!(!buf.has_selection());

    let mut word_copied = String::new();
    buf.handle_mouse(click_down, 16, width, |_| {});
    let dbl = buf.handle_mouse(click_up, 16, width, |txt| word_copied = txt.to_owned());
    assert!(matches!(dbl, TranscriptMouseOutcome::Copied(n) if n > 0));
    assert_eq!(word_copied, "hello");
}

#[test]
fn ctrl_o_expands_thinking_and_full_tool_output_in_place_and_collapses_cleanly() {
    let width = 96usize;
    let term_rows = 36usize;
    let cw = TranscriptBuffer::content_width(width);
    let mut buf = TranscriptBuffer::new();

    let thinking = SemanticBlock::ThinkingBlock {
        content: "STEP_A: inspect harness config\nSTEP_B: verify tool output".to_owned(),
        elapsed_ms: Some(1_500),
        collapsed_by_default: true,
    };
    buf.push_rendered(thinking.clone(), Arc::new(render_block_to_canvas(&thinking, cw)), width);

    let full_output = (1..=20)
        .map(|i| format!("TOOL_FULL_LINE_{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    buf.record_full_tool_output("call-42", full_output);

    let tool = SemanticBlock::ToolCallBlock {
        call_id: "call-42".to_owned(),
        tool_name: "read".to_owned(),
        concise_title: "Read crates/cli/src/main.rs".to_owned(),
        status: ToolCallStatus::Success,
        elapsed_ms: Some(18),
        preview_lines: (1..=6).map(|i| format!("TOOL_FULL_LINE_{i:02}")).collect(),
        hidden_line_count: 14,
        is_error: false,
    };
    buf.push_rendered(tool.clone(), Arc::new(render_block_to_canvas(&tool, cw)), width);

    let composer = ComposerCore::new();
    let snap = UiViewSnapshot {
        model_id: "claude-sonnet-4".to_owned(),
        has_foldable_output: true,
        ..UiViewSnapshot::default()
    };

    // Compact mode: thinking collapsed with hint, tool truncated at 6 lines.
    let mut live = LiveStreamView {
        expandable_count: buf.expandable_block_count(),
        ..LiveStreamView::default()
    };
    let mut compact_el = render_fullscreen_chat_layout(
        &buf, None, &live, None, None, None, None, &composer, &snap, None, width, term_rows,
    );
    let compact_plain = render_element_to_plain(&mut compact_el, width);
    assert!(compact_plain.contains("Thought for 1.5s (ctrl+o to expand)"), "{compact_plain}");
    assert!(!compact_plain.contains("STEP_A: inspect harness config"), "{compact_plain}");
    assert!(compact_plain.contains("TOOL_FULL_LINE_06"), "{compact_plain}");
    assert!(!compact_plain.contains("TOOL_FULL_LINE_20"), "{compact_plain}");
    assert!(compact_plain.contains("+14 lines (Ctrl+O to expand)"), "{compact_plain}");
    assert!(compact_plain.contains("^O expand"), "{compact_plain}");

    // Toggle Ctrl+O -> Detailed Transcript Mode expands both blocks in-place.
    assert!(buf.toggle_expanded(width));
    live.detailed_transcript = true;
    let mut expanded_el = render_fullscreen_chat_layout(
        &buf, None, &live, None, None, None, None, &composer, &snap, None, width, term_rows,
    );
    let expanded_plain = render_element_to_plain(&mut expanded_el, width);
    assert_eq!(expanded_plain.lines().count(), term_rows);
    assert!(expanded_plain.contains("STEP_A: inspect harness config"), "{expanded_plain}");
    assert!(expanded_plain.contains("STEP_B: verify tool output"), "{expanded_plain}");
    assert!(expanded_plain.contains("· 20 lines"), "{expanded_plain}");
    assert!(expanded_plain.contains("TOOL_FULL_LINE_20"), "{expanded_plain}");
    assert!(expanded_plain.contains("Detailed transcript (2 expanded)"), "{expanded_plain}");
    assert!(expanded_plain.contains("^O close"), "{expanded_plain}");

    // Toggle Ctrl+O again -> collapses back cleanly with zero leftover expanded lines.
    assert!(!buf.toggle_expanded(width));
    live.detailed_transcript = false;
    let mut collapsed_el = render_fullscreen_chat_layout(
        &buf, None, &live, None, None, None, None, &composer, &snap, None, width, term_rows,
    );
    let collapsed_plain = render_element_to_plain(&mut collapsed_el, width);
    assert_eq!(collapsed_plain.lines().count(), term_rows);
    assert!(!collapsed_plain.contains("STEP_A: inspect harness config"), "{collapsed_plain}");
    assert!(!collapsed_plain.contains("TOOL_FULL_LINE_20"), "{collapsed_plain}");
    assert!(!collapsed_plain.contains("Detailed transcript"), "{collapsed_plain}");
}

#[test]
fn ctrl_o_live_thinking_expands_tail_and_alt_brackets_jump_expandable_blocks() {
    let mut live = LiveStreamView {
        turn_phase: TurnPhase::Thinking,
        thinking_elapsed_ms: 900,
        thinking_text: (1..=10)
            .map(|i| format!("LIVE_THOUGHT_{i:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
        detailed_transcript: false,
        ..LiveStreamView::default()
    };

    let mut compact_live = render_live_stream_element(&live, 80);
    let compact_str = render_element_to_plain(&mut compact_live, 80);
    assert!(compact_str.contains("LIVE_THOUGHT_10"));
    assert!(!compact_str.contains("LIVE_THOUGHT_05"), "{compact_str}");

    live.detailed_transcript = true;
    let mut detailed_live = render_live_stream_element(&live, 80);
    let detailed_str = render_element_to_plain(&mut detailed_live, 80);
    assert!(detailed_str.contains("LIVE_THOUGHT_05"), "{detailed_str}");
    assert!(detailed_str.contains("LIVE_THOUGHT_10"), "{detailed_str}");

    // Verify Alt+[ / Alt+] jumps across expandable blocks in a tall transcript.
    let width = 80usize;
    let cw = TranscriptBuffer::content_width(width);
    let mut buf = TranscriptBuffer::new();
    for i in 1..=6 {
        let th = SemanticBlock::ThinkingBlock {
            content: format!("THOUGHT_BLOCK_{i}\nline2\nline3\nline4"),
            elapsed_ms: Some(100),
            collapsed_by_default: true,
        };
        buf.push_rendered(th.clone(), Arc::new(render_block_to_canvas(&th, cw)), width);
        let msg = SemanticBlock::SystemNoticeBlock {
            level: NoticeLevel::Info,
            message: format!("FILLER_{i}\na\nb\nc"),
        };
        buf.push_rendered(msg.clone(), Arc::new(render_block_to_canvas(&msg, cw)), width);
    }
    assert!(buf.toggle_expanded(width));
    assert_eq!(buf.scroll_from_bottom(), 0);

    // Alt+[ jumps upward to an earlier expandable block; Alt+] jumps back down.
    let moved_up = handle_transcript_scroll_key(
        &mut buf,
        &key_press_mod(KeyCode::Char('['), KeyModifiers::ALT),
        12,
        true,
    );
    assert!(moved_up);
    let after_up = buf.scroll_from_bottom();
    assert!(after_up > 0);

    let moved_down = handle_transcript_scroll_key(
        &mut buf,
        &key_press_mod(KeyCode::Char(']'), KeyModifiers::ALT),
        12,
        true,
    );
    assert!(moved_down);
    assert!(buf.scroll_from_bottom() < after_up);
}

#[test]
fn ctrl_r_reverse_history_search_and_tab_busy_followup_queue_work() {
    use qioqio_cli::ui_iocraft::composer_view::{
        ComposerKeyOutcome, handle_composer_terminal_event, render_composer_element,
    };

    let mut composer = ComposerCore::new();
    composer.insert_str("cargo check --workspace");
    let _ = composer.expand_for_submit().unwrap();
    composer.insert_str("git diff main");
    let _ = composer.expand_for_submit().unwrap();
    composer.insert_str("cargo test -p qioqio-cli");
    let _ = composer.expand_for_submit().unwrap();
    composer.insert_str("draft in progress");

    // Ctrl+R opens reverse search, typing "cargo" matches newest first, Ctrl+R cycles, Enter accepts.
    assert_eq!(
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(key_press_mod(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            false,
        ),
        ComposerKeyOutcome::Handled
    );
    assert!(composer.is_reverse_searching());
    for ch in "cargo".chars() {
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(key_press_mod(KeyCode::Char(ch), KeyModifiers::NONE)),
            false,
        );
    }
    let mut search_el = render_composer_element(&composer, 100, None, false);
    let search_plain = render_element_to_plain(&mut search_el, 100);
    assert!(search_plain.contains("reverse-i-search 1/2"), "{search_plain}");
    assert!(search_plain.contains("cargo test -p qioqio-cli"), "{search_plain}");

    // Second Ctrl+R cycles to older match ("cargo check --workspace"), Enter accepts it.
    handle_composer_terminal_event(
        &mut composer,
        &TerminalEvent::Key(key_press_mod(KeyCode::Char('r'), KeyModifiers::CONTROL)),
        false,
    );
    handle_composer_terminal_event(
        &mut composer,
        &TerminalEvent::Key(key_press_mod(KeyCode::Enter, KeyModifiers::NONE)),
        false,
    );
    assert!(!composer.is_reverse_searching());
    assert_eq!(composer.text(), "cargo check --workspace");

    // While busy, Tab queues the typed message cleanly instead of dropping it, and Alt+Up recalls it.
    assert_eq!(
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(key_press_mod(KeyCode::Tab, KeyModifiers::NONE)),
            true,
        ),
        ComposerKeyOutcome::Handled
    );
    assert!(composer.text().is_empty());
    assert_eq!(composer.queued_followups().len(), 1);
    let mut q_el = render_composer_element(&composer, 100, None, true);
    let q_plain = render_element_to_plain(&mut q_el, 100);
    assert!(q_plain.contains("Queued (1): cargo check --workspace"), "{q_plain}");

    handle_composer_terminal_event(
        &mut composer,
        &TerminalEvent::Key(key_press_mod(KeyCode::Up, KeyModifiers::ALT)),
        true,
    );
    assert_eq!(composer.text(), "cargo check --workspace");
    assert!(composer.queued_followups().is_empty());
}
