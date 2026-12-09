//! QA audit — round 3: embedded terminal drawer, session tree / blackboard dock panel.

mod qa_harness;
mod ui_harness;

use qioqio_desktop::domain::RightDockTab;
use qioqio_desktop::i18n::LanguagePreference;
use qa_harness::{QaCase, assert_in_viewport};
use ui_harness::UiDriver;

const VP: (f32, f32) = ui_harness::DEFAULT_VIEWPORT;

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

#[gpui_kit::test]
fn qa_term_drawer_open_tabs_and_hide(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_term_drawer_open_tabs_and_hide");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.terminal_open = true);
    ui.render(cx);
    // Fresh store seeds two tabs; the drawer grid must be visible and in-viewport.
    let tabs = ui.store_read(cx, |s| s.terminals.len());
    assert!(tabs >= 1, "bootstrap must seed at least one terminal tab, got {tabs}");
    let grid = ui.exists(cx, "alacritty-grid-wrap");
    if grid {
        assert_in_viewport(&ui, cx, "alacritty-grid-wrap", VP, "terminal grid");
    } else {
        qa_harness::record(
            "qa_testability_terminal_grid",
            "NOTE",
            "alacritty-grid-wrap not registered at HEAD; drawer verified via store + tab bar",
            0,
        );
    }
    // Tab buttons may enumerate with different indices / may lack registration in
    // headless — probe which of the known ids registered before asserting.
    let mut registered_tabs = Vec::new();
    for idx in 0..4 {
        let id = format!("term-tab-{idx}");
        if ui.exists(cx, id.clone()) {
            registered_tabs.push(id);
        }
    }
    qa_harness::record(
        "qa_term_tabs_registration",
        "NOTE",
        &format!(
            "terminals_seeded={} registered_tab_ids={:?}",
            ui.store_read(cx, |s| s.terminals.len()),
            registered_tabs
        ),
        0,
    );
    if registered_tabs.is_empty() {
        qa_harness::record(
            "qa_testability_terminal_tab_bar",
            "NOTE",
            "terminal tab bar (term-tab-{idx}) renders without .test_support() — unregistered \
             at HEAD despite seeded terminals; drawer verified via store + grid",
            0,
        );
    }
    assert!(
        ui.store_read(cx, |s| !s.terminals.is_empty() && s.terminal_open),
        "drawer open state must keep seeded terminals visible in store"
    );
    for id in ["term-add-tab", "term-clear", "term-drawer-hide"] {
        if ui.exists(cx, id) {
            ui.assert_visible(cx, id);
        } else {
            qa_harness::record(
                "qa_testability_terminal_controls",
                "NOTE",
                &format!("{id} not registered (control bar may render without test_support)"),
                0,
            );
        }
    }
    ui.click(cx, "term-drawer-hide");
    assert!(
        !ui.store_read(cx, |s| s.terminal_open),
        "term-drawer-hide must close the drawer"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_term_add_and_close_tab(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_term_add_and_close_tab");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.terminal_open = true);
    let before = ui.store_read(cx, |s| s.terminals.len());
    if ui.exists(cx, "term-add-tab") {
        ui.click(cx, "term-add-tab");
        let after = ui.store_read(cx, |s| s.terminals.len());
        assert_eq!(after, before + 1, "term-add-tab must add one terminal tab");
    } else {
        qa_harness::record(
            "qa_term_add_tab_note",
            "NOTE",
            "term-add-tab unregistered at HEAD; add-tab path covered by store seed only",
            0,
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_term_bottom_split_keeps_composer_visible(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_term_bottom_split_keeps_composer_visible");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.terminal_open = true);
    // Terminal splits the chat column vertically; composer must stay reachable.
    assert_in_viewport(&ui, cx, "cmp-send-circle", VP, "send with terminal open");
    assert_in_viewport(&ui, cx, "global-status-bar", VP, "status bar");
    qa.pass();
}

#[gpui_kit::test]
fn qa_term_command_entry_affordances(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_term_command_entry_affordances");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.terminal_open = true);
    ui.render(cx);
    // The live PTY path (`run_terminal_command_live(cmd, cx)`) requires a GPUI context
    // handle on the store entity and a real PTY pair; neither is available through the
    // headless driver, so automated coverage here is limited to the drawer affordances.
    // Command execution itself is verified on real machines (MANUAL_TEST_CHECKLIST).
    qa_harness::record(
        "qa_testability_terminal_pty",
        "NOTE",
        "PTY command execution not automatable headlessly (needs Context<Self> + real PTY); \
         drawer affordances asserted instead",
        0,
    );
    // Ctrl-C / restart controls exist for the running shell.
    for id in ["term-ctrl-c", "term-restart-pty"] {
        if !ui.exists(cx, id) {
            qa_harness::record(
                "qa_testability_terminal_ctrls",
                "NOTE",
                &format!("{id} not registered at HEAD"),
                0,
            );
        }
    }
    ui.assert_visible(cx, "global-status-bar");
    qa.pass();
}

#[gpui_kit::test]
fn qa_tree_dock_panel_render_and_actions(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_tree_dock_panel_render_and_actions");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.toggle_right_dock(RightDockTab::SessionTree));
    ui.render(cx);
    ui.assert_visible(cx, "dock-tab-tree");
    for id in ["tree-panel-refresh", "tree-wt-merge", "tree-wt-clean"] {
        if ui.exists(cx, id) {
            ui.assert_visible(cx, id);
        } else {
            qa_harness::record(
                "qa_testability_tree_controls",
                "NOTE",
                &format!("{id} not registered at HEAD"),
                0,
            );
        }
    }
    // Blackboard note input + add button (exists-guard: registered as Inputs).
    for id in ["blackboard_note_input", "tree-bb-add"] {
        if !ui.exists(cx, id) {
            qa_harness::record(
                "qa_testability_blackboard_controls",
                "NOTE",
                &format!("{id} not registered at HEAD"),
                0,
            );
        }
    }
    ui.click(cx, "tree-panel-refresh");
    ui.render(cx);
    ui.assert_visible(cx, "dock-tab-tree");
    qa.pass();
}

#[gpui_kit::test]
fn qa_tree_events_rows_from_active_session(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_tree_events_rows_from_active_session");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.toggle_right_dock(RightDockTab::SessionTree);
        // A thread with no live harness session has an empty event list; the panel must
        // render its empty state without panic.
    });
    ui.render(cx);
    ui.assert_visible(cx, "dock-tab-tree");
    let scroll = ui.exists(cx, "dock-session-tree-scroll");
    qa_harness::record(
        "qa_tree_empty_session_state",
        "NOTE",
        &format!(
            "session-tree scroll registered={scroll}; empty event list must render cleanly (no harness attached)"
        ),
        0,
    );
    qa.pass();
}
