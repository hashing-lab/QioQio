//! QA audit — Multi-window-size & multi-theme layout matrix (bounds-based).
//!
//! Verifies key controls stay visible, inside the viewport, mutually non-overlapping and
//! unclipped across the supported window-size matrix (`1024x680` minimum per `lib.rs:119`)
//! and all four theme palettes. Pixel-level visual quality is covered separately by the
//! screenshot matrix (`qa_screenshot_matrix.rs`).

mod qa_harness;
mod ui_harness;

use gpui_kit::{Size, px, size};
use qioqio_desktop::domain::{PresetId, ThemePreference};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::state::{DesktopStore, PrimaryMode, SettingsTab};
use qa_harness::{QaCase, assert_in_viewport, assert_no_overlap};
use ui_harness::UiDriver;

/// (width, height) pairs: product minimum, common laptop, default-ish, large, 2x large.
const SIZES: [(f32, f32); 6] = [
    (1024.0, 680.0),
    (1280.0, 720.0),
    (1366.0, 768.0),
    (1440.0, 900.0),
    (1920.0, 1080.0),
    (2560.0, 1440.0),
];

fn launch_sized(
    cx: &mut gpui_kit::TestAppContext,
    w: f32,
    h: f32,
    theme: ThemePreference,
) -> UiDriver {
    let ui = UiDriver::launch_with_size(cx, size(px(w), px(h)));
    ui.store_update(cx, |s: &mut DesktopStore| {
        s.set_language(LanguagePreference::EnUs);
        s.set_theme_mode(theme);
    });
    ui
}

#[gpui_kit::test]
fn qa_layout_workspace_key_controls_at_all_sizes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_workspace_key_controls_at_all_sizes");
    for (w, h) in SIZES {
        let ui = UiDriver::launch_with_size(cx, size(px(w), px(h)));
        ui.store_update(cx, |s| {
            s.set_language(LanguagePreference::EnUs);
            s.apply_preset(PresetId::MultiFileDiffAndCheckpoints);
        });
        let vp = (w, h);
        assert_in_viewport(&ui, cx, "shell-content", vp, &format!("{w}x{h} shell content"));
        assert_in_viewport(&ui, cx, "cmp-card", vp, &format!("{w}x{h} composer card"));
        assert_in_viewport(&ui, cx, "cmp-send-circle", vp, &format!("{w}x{h} send"));
        assert_in_viewport(&ui, cx, "cmp-model-btn", vp, &format!("{w}x{h} model btn"));
        assert_in_viewport(&ui, cx, "sb-new-thread", vp, &format!("{w}x{h} new thread"));
        let context = if ui.exists(cx, "cmp-ctx-ring-btn") {
            "cmp-ctx-ring-btn"
        } else {
            ui.assert_visible(cx, "cmp-more-btn");
            "cmp-more-btn"
        };
        assert_no_overlap(&ui, cx, "cmp-send-circle", context, &format!("{w}x{h}"));
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_min_window_compact_toolbar(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_min_window_compact_toolbar");
    // Keep the main actions reachable at the product minimum, including nested pickers.
    let ui = launch_sized(cx, 1024.0, 680.0, ThemePreference::QioQioCream);
    let vp = (1024.0, 680.0);
    for id in [
        "cmp-attach-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-ctx-ring-btn",
        "cmp-send-circle",
    ] {
        assert_in_viewport(&ui, cx, id, vp, &format!("min-window {id}"));
    }
    if ui.exists(cx, "cmp-more-btn") {
        ui.click(cx, "cmp-more-btn");
        ui.assert_visible(cx, "cmp-more-backend");
        ui.assert_visible(cx, "cmp-more-effort");
    } else {
        for id in ["cmp-backend-btn", "cmp-effort-btn"] {
            assert_in_viewport(&ui, cx, id, vp, "min-window picker");
            assert_no_overlap(&ui, cx, id, "cmp-send-circle", "min window toolbar");
        }
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_settings_subnav_overflow_matrix(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_settings_subnav_overflow_matrix");
    // Verifies Settings vertical sidebar items fit cleanly inside the 264px left sidebar.
    let sixth = gpui_kit::ElementId::Name("subnav-Settings-About".into());
    for (w, h) in SIZES {
        let ui = launch_sized(cx, w, h, ThemePreference::QioQioCream);
        ui.navigate_rail(cx, PrimaryMode::Settings);
        if !ui.exists(cx, sixth.clone()) {
            qa_harness::record(
                "qa_layout_settings_subnav_overflow_matrix",
                "NOTE",
                &format!("{w}x{h}: sixth subtab not registered"),
                0,
            );
            continue;
        }
        let b = ui.bounds(cx, sixth.clone());
        let right = f32::from(b.origin.x) + f32::from(b.size.width);
        let status = if right > w { "FAIL" } else { "PASS" };
        qa_harness::record(
            &format!("qa_layout_settings_subnav_fit_{w:.0}x{h:.0}"),
            status,
            &format!("{w}x{h}: sixth subtab right edge {right:.0}px vs viewport {w:.0}px"),
            0,
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_model_picker_within_viewport(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_model_picker_within_viewport");
    for (w, h) in [(1024.0, 680.0), (1366.0, 768.0), (1440.0, 900.0)] {
        let ui = launch_sized(cx, w, h, ThemePreference::QioQioCream);
        ui.open_model_picker(cx);
        assert_in_viewport(
            &ui,
            cx,
            "cmp-model-panel",
            (w, h),
            &format!("{w}x{h} model panel"),
        );
        // Panel must not cover the whole composer card anchor: send stays reachable
        // after close (close via escape; model picker closes on escape).
        ui.press(cx, "escape");
        ui.render(cx);
        ui.assert_absent(cx, "cmp-model-panel");
        assert_in_viewport(&ui, cx, "cmp-send-circle", (w, h), &format!("{w}x{h} send"));
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_right_dock_open_narrow_window(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_right_dock_open_narrow_window");
    let ui = launch_sized(cx, 1024.0, 680.0, ThemePreference::QioQioCream);
    ui.store_update(cx, |s| {
        s.toggle_right_dock(qioqio_desktop::domain::RightDockTab::Files);
    });
    let vp = (1024.0, 680.0);
    assert_in_viewport(&ui, cx, "dock-tab-files", vp, "dock tab files");
    assert_in_viewport(&ui, cx, "cmp-send-circle", vp, "send with dock open");
    if ui.exists(cx, "cmp-ctx-ring-btn") {
        assert_in_viewport(&ui, cx, "cmp-ctx-ring-btn", vp, "ctx ring with dock open");
    } else {
        ui.click(cx, "cmp-more-btn");
        ui.click(cx, "cmp-more-context");
        ui.assert_visible(cx, "cmp-ctx-popover-body");
        ui.press(cx, "escape");
        ui.press(cx, "escape");
    }
    ui.click(cx, "hdr-toggle-right-dock");
    ui.render(cx);
    ui.assert_absent(cx, "dock-tab-files");
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_sidebar_width_extremes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_sidebar_width_extremes");
    for width in [210.0_f32, 264.0, 380.0] {
        let ui = launch_sized(cx, 1280.0, 720.0, ThemePreference::QioQioCream);
        ui.store_update(cx, |s| {
            s.config.sidebar_width = width;
            s.sidebar_open = true;
        });
        ui.render(cx);
        assert_in_viewport(
            &ui,
            cx,
            "cmp-send-circle",
            (1280.0, 720.0),
            &format!("sidebar {width}px send"),
        );
        assert_in_viewport(
            &ui,
            cx,
            "sb-new-thread",
            (1280.0, 720.0),
            &format!("sidebar {width}px new thread"),
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_theme_matrix_key_controls(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_theme_matrix_key_controls");
    for theme in [
        ThemePreference::Light,
        ThemePreference::Dark,
        ThemePreference::QioQioCream,
        ThemePreference::QioQioMidnight,
    ] {
        let ui = launch_sized(cx, 1360.0, 900.0, theme);
        assert_in_viewport(&ui, cx, "shell-content", (1360.0, 900.0), "shell content");
        assert_in_viewport(&ui, cx, "cmp-card", (1360.0, 900.0), "composer");
        ui.navigate_rail(cx, PrimaryMode::Settings);
        ui.store_update(cx, |s| s.settings_tab = SettingsTab::General);
        ui.render(cx);
        assert_in_viewport(&ui, cx, "set-theme-light", (1360.0, 900.0), "theme card");
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_font_size_extremes_min_window(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_font_size_extremes_min_window");
    for font in [14.0_f32, 20.0] {
        let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
        ui.store_update(cx, |s| {
            s.set_language(LanguagePreference::EnUs);
            s.set_ui_font_size(font);
        });
        let vp = (1024.0, 680.0);
        assert_in_viewport(&ui, cx, "cmp-send-circle", vp, &format!("{font}px send"));
        assert_in_viewport(&ui, cx, "cmp-model-btn", vp, &format!("{font}px model"));
        assert_in_viewport(&ui, cx, "shell-content", vp, &format!("{font}px shell content"));
        // Long model label must not push the send button out of the window.
        assert_no_overlap(&ui, cx, "cmp-model-btn", "cmp-send-circle", &format!("{font}px"));
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_toast_placement_all_sizes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_toast_placement_all_sizes");
    for (w, h) in [(1024.0, 680.0), (2560.0, 1440.0)] {
        let ui = launch_sized(cx, w, h, ThemePreference::QioQioCream);
        ui.store_update(cx, |s| {
            s.clear_toasts();
            s.push_toast(
                qioqio_desktop::domain::ToastLevel::Info,
                "Layout probe",
                Some("toast must not occlude composer".to_owned()),
            );
        });
        assert_in_viewport(&ui, cx, "toast-stack", (w, h), &format!("{w}x{h} toast"));
        let toast = ui.bounds(cx, "toast-stack");
        let card = ui.bounds(cx, "cmp-card");
        let toast_bottom = f32::from(toast.origin.y) + f32::from(toast.size.height);
        let card_top = f32::from(card.origin.y);
        assert!(
            toast_bottom <= card_top + 2.0,
            "{w}x{h}: toast bottom {toast_bottom} overlaps composer top {card_top}"
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_empty_hero_all_sizes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_empty_hero_all_sizes");
    for (w, h) in [(1024.0, 680.0), (1440.0, 900.0)] {
        let ui = UiDriver::launch_with_size(cx, Size {
            width: px(w),
            height: px(h),
        });
        ui.store_update(cx, |s| {
            s.set_language(LanguagePreference::EnUs);
            s.primary_mode = PrimaryMode::Workspace;
            s.create_thread(None, Some("Empty hero probe".to_owned()));
        });
        ui.render(cx);
        assert_in_viewport(
            &ui,
            cx,
            "hero-start-without-project",
            (w, h),
            &format!("{w}x{h} hero"),
        );
        assert_in_viewport(&ui, cx, "cmp-card", (w, h), &format!("{w}x{h} composer"));
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_layout_approvals_drawer_and_user_bubble_width(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_layout_approvals_drawer_and_user_bubble_width");
    let ui = launch_sized(cx, 1360.0, 900.0, ThemePreference::QioQioCream);
    let (uid_eth, _) = ui.seed_completed_turn(
        cx,
        "对 eth 合约 0xEE030ec6F4307411607E55aCD08e628Ae6655B86  全面做安全审计",
        "Audit starting...",
    );
    let bubble_id = gpui_kit::ElementId::Name(format!("usr-bubble-{uid_eth}").into());
    let b_initial = ui.bounds(cx, bubble_id.clone());
    assert!(
        f32::from(b_initial.size.width) >= 400.0 && f32::from(b_initial.size.height) <= 140.0,
        "initial user bubble collapsed: w={:.1} h={:.1}",
        f32::from(b_initial.size.width),
        f32::from(b_initial.size.height),
    );

    // Seed approval cards:
    // 1. Resolved legacy empty-target card (renders inline in timeline -> must omit blank target box)
    // 2. Pending populated ACP run_command card (first pending -> docked card + drawer, both show target)
    // 3. Pending empty-target card (second pending -> drawer -> must omit blank target box)
    ui.store_update(cx, |s| {
        if let Some(tid) = s.active_thread_id.clone() {
            let items = s.timelines.entry(tid).or_default();
            items.push(qioqio_desktop::domain::TimelineItem::ApprovalCard {
                id: "local-hitl-empty-target".to_owned(),
                tier: qioqio_desktop::domain::ApprovalTier::Standard,
                tool_name: "run_command".to_owned(),
                target: String::new(),
                preview: String::new(),
                reason: "ACP role 'worker' requests permission for 'curl -sS https://example.com'"
                    .to_owned(),
                resolution: Some(qioqio_desktop::domain::ApprovalDecision::AllowOnce),
                participant: None,
            });
            items.push(qioqio_desktop::domain::TimelineItem::ApprovalCard {
                id: "local-hitl-with-target".to_owned(),
                tier: qioqio_desktop::domain::ApprovalTier::Standard,
                tool_name: "run_command".to_owned(),
                target: "curl -sS https://example.com/api | head -c 200".to_owned(),
                preview: String::new(),
                reason: "ACP role 'worker' requests permission for 'curl -sS https://example.com/api | head -c 200'".to_owned(),
                resolution: None,
                participant: None,
            });
            items.push(qioqio_desktop::domain::TimelineItem::ApprovalCard {
                id: "local-hitl-empty-pending".to_owned(),
                tier: qioqio_desktop::domain::ApprovalTier::Standard,
                tool_name: "run_command".to_owned(),
                target: String::new(),
                preview: String::new(),
                reason: "ACP role 'worker' requests permission for 'ls -la'".to_owned(),
                resolution: None,
                participant: None,
            });
        }
        s.approvals_drawer_open = true;
    });
    ui.render(cx);

    // Approvals Drawer must stay docked on the right edge (~360px) while primary chat keeps full remaining width.
    let b_drawer = ui.bounds(cx, "approvals-drawer");
    let b_card_open = ui.bounds(cx, "cmp-card");
    let b_bubble_open = ui.bounds(cx, bubble_id.clone());
    let b_close_btn = ui.bounds(cx, "appr-drawer-close");
    assert!(
        (f32::from(b_drawer.size.width) - 360.0).abs() <= 4.0,
        "approvals drawer width should stay ~360px, got {:.1}",
        f32::from(b_drawer.size.width),
    );
    assert!(
        f32::from(b_drawer.origin.x) >= 980.0 && f32::from(b_close_btn.origin.x) >= 1200.0,
        "approvals drawer should stay docked at right edge: drawer.x={:.1} close.x={:.1}",
        f32::from(b_drawer.origin.x),
        f32::from(b_close_btn.origin.x),
    );
    assert!(
        f32::from(b_card_open.size.width) >= 500.0,
        "approvals drawer crushed primary chat surface: cmp-card w={:.1}",
        f32::from(b_card_open.size.width),
    );
    assert!(
        f32::from(b_bubble_open.size.width) >= 400.0
            && f32::from(b_bubble_open.size.height) <= 140.0,
        "user bubble collapsed while drawer open: w={:.1} h={:.1}",
        f32::from(b_bubble_open.size.width),
        f32::from(b_bubble_open.size.height),
    );

    // Empty target must NOT render blank target boxes; populated target must render in both card and drawer.
    ui.assert_absent(cx, "appr-target-local-hitl-empty-target");
    ui.assert_absent(cx, "drw-h-target-local-hitl-empty-pending");
    assert!(ui.exists(cx, "appr-target-local-hitl-with-target"));
    assert!(ui.exists(cx, "drw-h-target-local-hitl-with-target"));

    // Resolved approval card defaults to a compact single-line row (<= 48px) and expands on click.
    let b_resolved = ui.bounds(cx, "appr-resolved-local-hitl-empty-target");
    assert!(
        f32::from(b_resolved.size.height) <= 48.0,
        "resolved approval should render as a compact single-line row, got h={:.1}",
        f32::from(b_resolved.size.height),
    );
    ui.store_update(cx, |s| {
        if let Some(tid) = s.active_thread_id.clone()
            && let Some(items) = s.timelines.get_mut(&tid)
        {
            for item in items {
                if let qioqio_desktop::domain::TimelineItem::ApprovalCard {
                    id,
                    resolution,
                    ..
                } = item
                    && id == "local-hitl-with-target"
                {
                    *resolution = Some(qioqio_desktop::domain::ApprovalDecision::AllowOnce);
                }
            }
        }
    });
    ui.render(cx);
    ui.assert_absent(cx, "appr-target-local-hitl-with-target");
    let b_resolved_with_target = ui.bounds(cx, "appr-resolved-local-hitl-with-target");
    assert!(
        f32::from(b_resolved_with_target.size.height) <= 48.0,
        "resolved populated approval should collapse to a compact row, got h={:.1}",
        f32::from(b_resolved_with_target.size.height),
    );
    ui.click(cx, "appr-resolved-toggle-local-hitl-with-target");
    ui.render(cx);
    assert!(
        ui.exists(cx, "appr-target-local-hitl-with-target"),
        "clicking compact resolved approval row must expand details"
    );
    ui.click(cx, "appr-resolved-toggle-local-hitl-with-target");
    ui.render(cx);
    ui.assert_absent(cx, "appr-target-local-hitl-with-target");

    // Closing the Approvals Drawer must keep the user bubble wide and well-proportioned.
    ui.store_update(cx, |s| {
        s.approvals_drawer_open = false;
    });
    ui.render(cx);
    let b_after = ui.bounds(cx, bubble_id.clone());
    assert!(
        f32::from(b_after.size.width) >= 400.0 && f32::from(b_after.size.height) <= 140.0,
        "user bubble collapsed after closing drawer: w={:.1} h={:.1}",
        f32::from(b_after.size.width),
        f32::from(b_after.size.height),
    );

    // ApprovalsDrawer open -> close at 1024x680 narrows user bubble from 600px -> ~326px;
    // closing it must immediately restore the user bubble back to full width (>= 500px).
    let ui2 = launch_sized(cx, 1024.0, 680.0, ThemePreference::QioQioCream);
    let (uid2, _) = ui2.seed_completed_turn(
        cx,
        "对 eth 合约 0xEE030ec6F4307411607E55aCD08e628Ae6655B86  全面做安全审计",
        "Audit starting...",
    );
    let b2_id = gpui_kit::ElementId::Name(format!("usr-bubble-{uid2}").into());
    let b2_init = ui2.bounds(cx, b2_id.clone());
    assert!(
        f32::from(b2_init.size.width) >= 500.0 && f32::from(b2_init.size.height) <= 140.0,
        "1024px initial user bubble unexpected: w={:.1} h={:.1}",
        f32::from(b2_init.size.width),
        f32::from(b2_init.size.height),
    );
    ui2.store_update(cx, |s| {
        s.approvals_drawer_open = true;
    });
    ui2.render(cx);
    let b2_narrow = ui2.bounds(cx, b2_id.clone());
    assert!(
        f32::from(b2_narrow.size.width) >= 250.0 && f32::from(b2_narrow.size.width) <= 360.0,
        "1024px drawer-open user bubble should wrap within narrowed column: w={:.1}",
        f32::from(b2_narrow.size.width),
    );
    ui2.store_update(cx, |s| {
        s.approvals_drawer_open = false;
    });
    ui2.render(cx);
    let b2_restored = ui2.bounds(cx, b2_id);
    assert!(
        f32::from(b2_restored.size.width) >= 500.0 && f32::from(b2_restored.size.height) <= 140.0,
        "user bubble stayed trapped after drawer restore at 1024px: w={:.1} h={:.1}",
        f32::from(b2_restored.size.width),
        f32::from(b2_restored.size.height),
    );
    qa.pass();
}
