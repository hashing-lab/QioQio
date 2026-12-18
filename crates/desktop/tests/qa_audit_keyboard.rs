//! QA audit — Keyboard navigation & shortcuts (global keybindings, Enter send path,
//! Escape ladder, work-mode cycle).

mod qa_harness;
mod ui_harness;

use qioqio_desktop::domain::PresetId;
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::state::PrimaryMode;
use qa_harness::QaCase;
use ui_harness::UiDriver;

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

#[gpui_kit::test]
fn qa_kb_enter_sends_from_composer(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_enter_sends_from_composer");
    let ui = launch_en(cx);
    ui.focus_composer(cx);
    ui.input(cx, "ship the parser fix");
    ui.press(cx, "enter");
    ui.render(cx);
    assert!(
        ui.composer_text(cx).is_empty(),
        "Enter in the composer must send and clear the draft"
    );
    let sent = ui.store_read(cx, |s| {
        s.timelines.values().flatten().any(|item| {
            matches!(item, qioqio_desktop::domain::TimelineItem::UserMessage { text, .. }
                if text.contains("ship the parser fix"))
        })
    });
    assert!(sent, "Enter must create a user message");
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_shift_enter_inserts_newline(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_shift_enter_inserts_newline");
    let ui = launch_en(cx);
    ui.focus_composer(cx);
    ui.input(cx, "line one");
    ui.press(cx, "shift-enter");
    ui.input(cx, "line two");
    let text = ui.composer_text(cx);
    assert!(
        text.contains("line one") && text.contains("line two"),
        "Shift+Enter must not send; both lines must remain in the draft, got {text:?}"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.threads.iter().filter(|t| t.id == s.active_thread_id.clone().unwrap_or_default() && t.title.contains("line one")).count()),
        0,
        "Shift+Enter must not create a message"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_ctrl_n_new_thread_shortcut(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_ctrl_n_new_thread_shortcut");
    let ui = launch_en(cx);
    // `DesktopStore::create_thread` intentionally reuses an existing empty draft thread;
    // seed a user message on each new thread so a second Ctrl+N is expected to allocate
    // another thread rather than reusing the empty one just created.
    let before = ui.store_read(cx, |s| s.threads.len());
    ui.focus_composer(cx);
    ui.press(cx, "ctrl-n");
    let after_composer = ui.store_read(cx, |s| s.threads.len());
    let created_in_composer = after_composer > before;

    ui.seed_completed_turn(cx, "populate draft thread", "done");
    ui.focus_shell(cx);
    ui.press(cx, "ctrl-n");
    let after_shell = ui.store_read(cx, |s| s.threads.len());
    let created_from_shell = after_shell > after_composer;

    qa_harness::record(
        "qa_kb_ctrl_n_focus_context_matrix",
        "NOTE",
        &format!(
            "ctrl-n created thread: composer_focus={created_in_composer} shell_focus={created_from_shell}"
        ),
        0,
    );
    assert!(
        created_in_composer && created_from_shell,
        "Ctrl+N must create a thread from both composer focus ({created_in_composer}) and shell focus ({created_from_shell})"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_shift_tab_cycles_work_mode(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_shift_tab_cycles_work_mode");
    let ui = launch_en(cx);
    // Outside the composer: full 3-cycle round trip.
    ui.focus_shell(cx);
    let first = ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode));
    ui.press(cx, "shift-tab");
    ui.render(cx);
    let second = ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode));
    assert_ne!(first, second, "Shift+Tab must cycle the work mode");
    ui.press(cx, "shift-tab");
    ui.press(cx, "shift-tab");
    let back = ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode));
    assert_eq!(first, back, "three cycles must return to the original work mode");
    // Inside the composer the cycle must keep working (live typing must not dead-end it).
    ui.focus_composer(cx);
    let before_in = ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode));
    ui.press(cx, "shift-tab");
    let after_in = ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode));
    assert_ne!(before_in, after_in, "Shift+Tab must also cycle while the composer is focused");
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_alt_left_page_back(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_alt_left_page_back");
    let ui = launch_en(cx);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    ui.press(cx, "alt-left");
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace,
        "Alt+Left must navigate page back to Workspace"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_ctrl_b_toggles_sidebar(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_ctrl_b_toggles_sidebar");
    let ui = launch_en(cx);
    ui.focus_shell(cx);
    let open_before = ui.store_read(cx, |s| s.sidebar_open);
    ui.press(cx, "ctrl-b");
    ui.render(cx);
    let open_after = ui.store_read(cx, |s| s.sidebar_open);
    assert_ne!(open_before, open_after, "Ctrl+B must toggle the sidebar (unfocused composer)");
    ui.press(cx, "ctrl-b");
    assert_eq!(ui.store_read(cx, |s| s.sidebar_open), open_before);
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_ctrl_comma_opens_settings(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_ctrl_comma_opens_settings");
    let ui = launch_en(cx);
    ui.focus_shell(cx);
    ui.press(cx, "ctrl-,");
    ui.render(cx);
    // Ctrl+, opens the settings surface (page mode or legacy modal — assert the store).
    let (mode, modal) = ui.store_read(cx, |s| (s.primary_mode, s.settings_open));
    assert!(
        mode == PrimaryMode::Settings || modal,
        "Ctrl+, must open Settings (mode={mode:?}, modal={modal})"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_escape_closes_model_picker(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_escape_closes_model_picker");
    let ui = launch_en(cx);
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("notes.txt");
    std::fs::write(&file, "Synthetic attachment").unwrap();
    ui.store_update(cx, |s| { assert_eq!(s.add_composer_files(&[file]), 1); });
    let attachments = ui.store_read(cx, |s| s.composer_chips.clone());
    ui.set_composer_text(cx, "保留草稿🙂");
    ui.focus_composer(cx);
    ui.open_model_picker(cx);
    ui.input(cx, "qq-no-matches");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_query.clone()), "qq-no-matches");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-model-panel");
    assert!(!ui.store_read(cx, |s| s.model_picker_open));
    assert_eq!(ui.composer_text(cx), "保留草稿🙂");
    ui.press(cx, if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
    ui.input(cx, "继续输入🙂");
    assert_eq!(ui.composer_text(cx), "继续输入🙂");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.clone()), attachments);
    qa.pass();
}

#[gpui_kit::test]
fn qa_kb_typing_while_streaming_does_not_lose_draft(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_kb_typing_while_streaming_does_not_lose_draft");
    let ui = UiDriver::launch_with_preset(cx, PresetId::ActiveStreamingTurn);
    ui.set_composer_text(cx, "follow-up question while streaming");
    ui.render(cx);
    // Streaming is active: composer edits must survive a few frames.
    for _ in 0..3 {
        ui.render(cx);
    }
    assert_eq!(
        ui.composer_text(cx),
        "follow-up question while streaming",
        "draft must survive renders during an active stream"
    );
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::stop_active_stream);
    assert_eq!(ui.composer_text(cx), "follow-up question while streaming");
    qa.pass();
}
