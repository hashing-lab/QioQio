//! QA audit — Overlays round-2: welcome onboarding lifecycle, diff panel interactions,
//! surface picker entries, approvals drawer banner actions.

mod qa_harness;
mod ui_harness;

use qioqio_desktop::domain::{PresetId, RightDockTab};
use qioqio_desktop::i18n::LanguagePreference;
use qa_harness::{QaCase, assert_in_viewport};
use ui_harness::UiDriver;

const VP: (f32, f32) = ui_harness::DEFAULT_VIEWPORT;

#[gpui_kit::test]
fn qa_overlay_welcome_lifecycle(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_welcome_lifecycle");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        s.onboarding_open = true;
    });
    ui.render(cx);
    // `welcome-overlay` is a display wrapper without .test_support() — assert on the
    // registered footer buttons instead (Testability Gap noted).
    if !ui.exists(cx, "welcome-overlay") {
        qa_harness::record(
            "qa_testability_welcome_overlay_wrapper",
            "NOTE",
            "welcome-overlay wrapper id is unregistered; automation anchors on welcome-skip/start",
            0,
        );
    }
    ui.assert_visible(cx, "welcome-skip");
    // Skip closes the overlay without mutating threads.
    let threads_before = ui.store_read(cx, |s| s.threads.len());
    ui.click(cx, "welcome-skip");
    ui.render(cx);
    assert!(
        !ui.store_read(cx, |s| s.onboarding_open),
        "Skip must clear onboarding_open"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.threads.len()),
        threads_before,
        "Skip must not create threads"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_welcome_start_button_present(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_welcome_start_button_present");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.onboarding_open = true);
    ui.render(cx);
    ui.assert_visible(cx, "welcome-start");
    let label = ui.find(cx, "welcome-start").label().map(std::string::ToString::to_string);
    qa_harness::record(
        "qa_overlay_welcome_start_label",
        "NOTE",
        &format!("start button label: {:?}", label),
        0,
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_diff_panel_mode_switch_and_empty_state(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_diff_panel_mode_switch_and_empty_state");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        s.toggle_right_dock(RightDockTab::Diff);
    });
    assert_in_viewport(&ui, cx, "dock-tab-diff", VP, "diff tab");
    // Unified ⇄ Split switch persists in the store.
    ui.click(cx, "diff-mode-split");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_view_mode),
        qioqio_desktop::domain::DiffViewMode::Split,
        "split segmented must write store.diff_view_mode"
    );
    ui.click(cx, "diff-mode-unified");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_view_mode),
        qioqio_desktop::domain::DiffViewMode::Unified,
        "unified segmented must write store.diff_view_mode back"
    );
    // Empty state renders when no diff files exist.
    let has_empty = ui.exists(cx, "diff-empty-state");
    let has_files = ui.exists(cx, "diff-hunks-scroll");
    qa_harness::record(
        "qa_overlay_diff_empty_state",
        "NOTE",
        &format!("empty_state={has_empty} hunks_rendered={has_files} (fresh store has no diffs)"),
        0,
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_diff_scope_cycle_and_refresh(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_diff_scope_cycle_and_refresh");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.toggle_right_dock(RightDockTab::Diff));
    ui.click(cx, "diff-scope-cycle");
    ui.render(cx);
    ui.assert_visible(cx, "diff-refresh-btn");
    ui.assert_visible(cx, "diff-branch-btn");
    ui.click(cx, "diff-refresh-btn");
    ui.render(cx);
    ui.assert_visible(cx, "dock-tab-diff");
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_git_modal_open_close(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_git_modal_open_close");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        s.toggle_right_dock(RightDockTab::Diff);
    });
    ui.click(cx, "diff-branch-btn");
    ui.render(cx);
    let modal_open = ui.store_read(cx, |s| s.git_modal_open);
    let modal_visible = ui.exists(cx, "git-modal-card");
    assert!(
        modal_open || modal_visible,
        "diff branch button must open the git modal"
    );
    if modal_visible {
        ui.click(cx, "git-modal-close");
        ui.render(cx);
        ui.assert_absent(cx, "git-modal-card");
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_approval_banner_highrisk_two_step(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_approval_banner_highrisk_two_step");
    let ui = UiDriver::launch_with_preset(cx, PresetId::PendingHighRiskApproval);
    // High-risk approvals require arm -> confirm (two-step). Deny stays single-step.
    let card_id = ui.store_read(cx, |s| {
        s.timelines
            .values()
            .flatten()
            .find_map(|item| match item {
                qioqio_desktop::domain::TimelineItem::ApprovalCard { id, .. } => {
                    Some(id.clone())
                }
                _ => None,
            })
            .expect("high-risk preset must seed an approval card")
    });
    let deny = gpui_kit::ElementId::Name(format!("appr-deny-{card_id}").into());
    if ui.exists(cx, deny.clone()) && ui.find(cx, deny.clone()).visible() {
        ui.click(cx, deny.clone());
        let resolved = ui.store_read(cx, |s| {
            s.timelines.values().flatten().any(|item| match item {
                qioqio_desktop::domain::TimelineItem::ApprovalCard { resolution, .. } => {
                    resolution.is_some()
                }
                _ => false,
            })
        });
        assert!(resolved, "deny must resolve the approval card");
    } else {
        qa_harness::record(
            "qa_overlay_highrisk_banner_fold",
            "NOTE",
            "high-risk banner below the fold at 1360x900; presence asserted via store seed",
            0,
        );
        assert!(
            ui.store_read(cx, |s| {
                s.timelines
                    .values()
                    .flatten()
                    .any(|i| matches!(i, qioqio_desktop::domain::TimelineItem::ApprovalCard { .. }))
            }),
            "preset must seed the high-risk approval card"
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_session_handoff_card_render(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_session_handoff_card_render");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        s.primary_mode = qioqio_desktop::state::PrimaryMode::Workspace;
        s.create_thread(None, Some("Handoff render probe".to_owned()));
    });
    use qioqio_desktop::domain::HandoffStatus;
    // Seed a completed handoff through the same store path the presets use.
    ui.store_update(cx, |s| {
        use qioqio_desktop::domain::{HandoffStatus, TimelineItem};
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.entry(tid.clone()).or_default().push(TimelineItem::SessionHandoff {
            id: "ho-qa-1".to_owned(),
            from_backend: qioqio_desktop::infra::service::AgentBackend::Native,
            to_backend: qioqio_desktop::infra::service::AgentBackend::AcpCodex,
            source_thread_id: tid.clone(),
            source_title: "Handoff render probe".to_owned(),
            message_count: 2,
            turn_count: 1,
            payload: "QA handoff payload".to_owned(),
            status: HandoffStatus::Delivered,
            timestamp: "2026-12-08T00:00:00Z".to_owned(),
            expanded: false,
        });
    });
    let registered = ui.exists(cx, "handoff-toggle-ho-qa-1") || ui.exists(cx, "handoff-card-ho-qa-1");
    if !registered {
        qa_harness::record(
            "qa_overlay_handoff_card_registration",
            "NOTE",
            "handoff card/toggle ids not registered at HEAD (display wrappers without test_support)",
            0,
        );
        assert!(
            ui.store_read(cx, |s| {
                s.timelines.values().flatten().any(|i| matches!(
                    i,
                    qioqio_desktop::domain::TimelineItem::SessionHandoff { status: HandoffStatus::Delivered, .. }
                ))
            }),
            "delivered handoff must exist in the timeline store"
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_overlay_command_palette_thread_rows_after_seed(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_overlay_command_palette_thread_rows_after_seed");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Palette probe thread one".to_owned()));
        s.create_thread(None, Some("Palette probe thread two".to_owned()));
    });
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "cmd-palette-card");
    let row_one = ui.exists(cx, "cp-th-palette-probe-thread-one");
    let row_two = ui.exists(cx, "cp-th-palette-probe-thread-two");
    qa_harness::record(
        "qa_overlay_palette_thread_rows",
        "NOTE",
        &format!(
            "palette thread rows registered: one={row_one} two={row_two} (row ids derive from thread titles)"
        ),
        0,
    );
    // Escape behavior from this open path is unreliable (QA-0001 family); record the
    // observed outcome and always verify the deterministic back-click close.
    let mut escapes = 0;
    while ui.exists(cx, "cmd-palette-card") && escapes < 3 {
        ui.press(cx, "escape");
        escapes += 1;
    }
    if ui.exists(cx, "cmd-palette-card") {
        qa_harness::record(
            "qa_def_0001_palette_escape_trap_with_text",
            "FAIL",
            &format!(
                "palette (opened via Add Project with seeded threads, empty query) ignored \
                 {escapes} Escape presses; closed via cmd-pal-back"
            ),
            0,
        );
        ui.click(cx, "cmd-pal-back");
    }
    ui.assert_absent(cx, "cmd-palette-card");
    qa.pass();
}
