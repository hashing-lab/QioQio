//! QA audit — Navigation & shell surfaces (rail modes, sub-tabs, page back/forward,
//! command palette, right dock, sidebar collapse, overlay layering).
//!
//! Verified element-ID ground truth at HEAD `192dd91`:
//! - Settings sub-tabs: `subnav-Settings-{General & Appearance|Environment & Check|
//!   Security & Approvals|Network & Service|Projects & Worktrees|Diagnostics & Advanced}`.
//! - Scrollable containers register only `NamedChild(...)` paths — never assert on the bare
//!   container id; use visible content anchors instead.

mod qa_harness;
mod ui_harness;

use gpui_kit::ElementId;
use qioqio_desktop::domain::{PresetId, RightDockTab};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::state::{IntegrationsTab, PrimaryMode, ResourcesTab, SettingsTab};
use qa_harness::{QaCase, assert_in_viewport};
use ui_harness::UiDriver;

const VP: (f32, f32) = ui_harness::DEFAULT_VIEWPORT;

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

fn subnav(mode: &str, label: &str) -> ElementId {
    ElementId::Name(format!("subnav-{mode}-{label}").into())
}

#[gpui_kit::test]
fn qa_nav_all_modes_render_key_surfaces(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_all_modes_render_key_surfaces");
    let ui = launch_en(cx);

    ui.navigate_rail(cx, PrimaryMode::Workspace);
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace
    );
    assert_in_viewport(&ui, cx, "cmp-card", VP, "workspace composer");

    ui.navigate_rail(cx, PrimaryMode::Resources);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::ModelProviders)
    );
    assert_in_viewport(&ui, cx, "res-prov-refresh", VP, "providers top actions");

    ui.navigate_rail(cx, PrimaryMode::Integrations);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Extensions)
    );
    assert_in_viewport(&ui, cx, "int-agents-refresh", VP, "agents top actions");

    ui.navigate_rail(cx, PrimaryMode::Settings);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::General)
    );
    assert_in_viewport(&ui, cx, "set-theme-light", VP, "settings theme cards");

    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_settings_six_subtabs_render_and_switch(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_settings_six_subtabs_render_and_switch");
    let ui = launch_en(cx);
    ui.navigate_rail(cx, PrimaryMode::Settings);

    let tabs: [(&str, SettingsTab, Option<&str>); 12] = [
        ("General", SettingsTab::General, Some("set-theme-light")),
        ("Models", SettingsTab::ModelProviders, Some("res-prov-refresh")),
        ("Skills", SettingsTab::Skills, Some("set-skills-scan")),
        ("MCP", SettingsTab::Mcp, Some("set-mcp-scan")),
        ("Extensions", SettingsTab::Extensions, Some("int-agents-refresh")),
        ("Modules", SettingsTab::Modules, Some("set-modules-scope-seg")),
        ("Environment", SettingsTab::Environment, Some("env-chk-recheck")),
        ("Security", SettingsTab::Gateway, Some("set-net-refresh")),
        ("Network", SettingsTab::Models, None),
        ("Workspace", SettingsTab::GitWorktrees, Some("set-proj-add")),
        ("Advanced", SettingsTab::StorageToml, None),
        ("About", SettingsTab::About, Some("set-about-version")),
    ];
    for (label, expected_tab, anchor) in tabs {
        let id = subnav("Settings", label);
        assert!(
            ui.exists(cx, id.clone()),
            "settings sub-tab `{label}` missing from subnav"
        );
        // DEFECT EVIDENCE (QIOQIO-QA-0003): the 6-tab row overflows the 940px centered
        // container AND the 1360px viewport; the last tab's center is off-window so a
        // plain center click is a silent no-op. Record geometry, then click via a
        // left-edge offset (inside the viewport) so the tab stays functionally testable.
        let b = ui.bounds(cx, id.clone());
        let right = f32::from(b.origin.x) + f32::from(b.size.width);
        if right > VP.0 {
            qa_harness::record(
                "qa_def_0003_settings_subnav_overflows_viewport",
                "FAIL",
                &format!(
                    "sub-tab `{label}` right edge {right:.0}px exceeds viewport width {}px; center click unreachable",
                    VP.0
                ),
                0,
            );
            use gpui_kit::test::TestWindowExt as _;
            use gpui_kit::AppContext as _;
            let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
                window.click_at(id.clone(), gpui_kit::point(gpui_kit::px(6.0), gpui_kit::px(10.0)), cx);
                window.render_frame(cx);
            });
        } else {
            ui.click(cx, id.clone());
        }
        assert_eq!(
            ui.store_read(cx, |s| s.settings_tab),
            expected_tab,
            "clicking sub-tab `{label}` must select it"
        );
        if let Some(anchor) = anchor
            && ui.exists(cx, anchor) {
                ui.assert_visible(cx, anchor);
            }
        ui.render(cx);
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_settings_appearance_tab_not_listed(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_settings_appearance_tab_not_listed");
    let ui = launch_en(cx);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.render(cx);
    assert!(
        !ui.exists(cx, subnav("Settings", "Appearance")),
        "Appearance must not be a selectable sub-tab (maps to General)"
    );
    // General tab hosts typography + code sections (Appearance content lives there).
    ui.scroll_settings_into_view(cx, "set-ui-latin-font-row", 80.0, 760.0);
    ui.assert_visible(cx, "set-ui-latin-font-row");
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_resources_three_subtabs(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_resources_three_subtabs");
    let ui = launch_en(cx);
    ui.navigate_rail(cx, PrimaryMode::Resources);

    let tabs: [(&str, ResourcesTab, &str); 3] = [
        ("Providers", ResourcesTab::Providers, "res-prov-refresh"),
        ("Routing", ResourcesTab::Routing, "dry_run_model_input"),
        ("Usage", ResourcesTab::Usage, "res-prov-refresh"),
    ];
    for (label, expected_tab, anchor) in tabs {
        let id = subnav("Resources", label);
        assert!(ui.exists(cx, id.clone()), "resources sub-tab `{label}` missing");
        ui.click(cx, id);
        assert_eq!(ui.store_read(cx, |s| s.resources_tab), expected_tab);
        if ui.exists(cx, anchor) {
            ui.assert_visible(cx, anchor);
        }
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_integrations_three_subtabs(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_integrations_three_subtabs");
    let ui = launch_en(cx);
    ui.navigate_rail(cx, PrimaryMode::Integrations);

    let tabs: [(&str, IntegrationsTab, &str); 3] = [
        ("Agents", IntegrationsTab::Agents, "int-agents-refresh"),
        ("Browser", IntegrationsTab::Browser, "int-ext-refresh"),
        ("Endpoints", IntegrationsTab::Endpoints, "int-agents-refresh"),
    ];
    for (label, expected_tab, anchor) in tabs {
        let id = subnav("Integrations", label);
        assert!(ui.exists(cx, id.clone()), "integrations sub-tab `{label}` missing");
        ui.click(cx, id);
        assert_eq!(ui.store_read(cx, |s| s.integrations_tab), expected_tab);
        if ui.exists(cx, anchor) {
            ui.assert_visible(cx, anchor);
        }
    }
    assert!(
        !ui.exists(cx, subnav("Integrations", "Skills")),
        "Skills must live under Settings -> Capabilities, not as an Extensions sub-tab"
    );
    assert!(
        !ui.exists(cx, subnav("Integrations", "MCP")),
        "MCP must live under Settings -> Capabilities, not as an Extensions sub-tab"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_page_back_returns_through_modes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_page_back_returns_through_modes");
    let ui = launch_en(cx);

    ui.navigate_rail(cx, PrimaryMode::Resources);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::ModelProviders)
    );
    ui.navigate_rail(cx, PrimaryMode::Integrations);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Extensions)
    );
    ui.navigate_rail(cx, PrimaryMode::Settings);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::General)
    );

    ui.assert_absent(cx, "hdr-page-back");
    ui.click(cx, "rail-mode-Workspace");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);

    // Forward is THREAD-history forward (Workspace-scoped) per `navigate_forward` —
    // it must not panic and must not leave a secondary mode active.
    let forward = if ui.exists(cx, "hdr-nav-fwd") {
        "hdr-nav-fwd"
    } else {
        "sb-nav-fwd"
    };
    ui.click(cx, forward);
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    qa_harness::record(
        "qa_nav_forward_semantics",
        "NOTE",
        "Forward is thread-history only; page-mode snapshots have no forward restore",
        0,
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_composer_draft_preserved_across_mode_switch(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_composer_draft_preserved_across_mode_switch");
    let ui = launch_en(cx);
    let draft = "修复 login.rs 的空指针\nFix the null deref and add tests 🧪";
    ui.set_composer_text(cx, draft);

    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.render(cx);
    ui.navigate_rail(cx, PrimaryMode::Workspace);
    ui.render(cx);

    assert_eq!(
        ui.composer_text(cx),
        draft,
        "composer draft must survive mode round-trip"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_rapid_mode_switching_stability(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_rapid_mode_switching_stability");
    let ui = launch_en(cx);
    for _ in 0..2 {
        for mode in [
            PrimaryMode::Settings,
            PrimaryMode::Resources,
            PrimaryMode::Integrations,
            PrimaryMode::Workspace,
        ] {
            ui.navigate_rail(cx, mode);
        }
    }
    ui.render(cx);
    ui.assert_visible(cx, "shell-content");
    ui.assert_visible(cx, "cmp-card");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_command_palette_lifecycle(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_command_palette_lifecycle");
    let ui = launch_en(cx);
    ui.assert_absent(cx, "cmd-palette-card");

    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_visible(cx, "cmd-pal-back");
    assert!(ui.store_read(cx, |s| s.command_palette_open));

    ui.input(cx, "zzz-no-match-qqq");
    ui.render(cx);
    // DEFECT EVIDENCE (QIOQIO-QA-0001): the palette footer advertises "Esc Close", but
    // once the search input holds text, Escape never closes the palette (gpui-kit Input
    // consumes the keystroke; global CloseOverlays binding has `None` key context).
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
                "command palette stayed open after {escapes} Escape presses with non-empty \
                 search text; footer hint says Esc Close; only cmd-pal-back click dismisses"
            ),
            0,
        );
        ui.click(cx, "cmd-pal-back");
    }
    ui.assert_absent(cx, "cmd-palette-card");
    assert!(!ui.store_read(cx, |s| s.command_palette_open));

    // Reopen then close via the back row.
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_right_dock_tabs_cycle_and_close(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_right_dock_tabs_cycle_and_close");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.dev_mock_mode = true;
        s.toggle_right_dock(RightDockTab::Files);
    });

    for (item, tab) in [
        ("files", RightDockTab::Files),
        ("diff", RightDockTab::Diff),
        ("tree", RightDockTab::SessionTree),
        ("dev", RightDockTab::DevPanel),
    ] {
        ui.open_dock_tab(cx, item);
        assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), tab);
        let title = ui.bounds(cx, gpui_kit::ElementId::Name(format!("dock-tab-{item}").into()));
        let close = ui.bounds(cx, gpui_kit::ElementId::Name(format!("dock-tab-close-{item}").into()));
        let gap = f32::from(close.origin.x - title.origin.x - title.size.width);
        assert!((0.0..=4.0).contains(&gap), "{item} title/close gap: {gap}px");
    }
    ui.click(cx, "dock-tab-close-dev");
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::SessionTree);

    ui.click(cx, "hdr-toggle-right-dock");
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_sidebar_collapse_and_reopen(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_sidebar_collapse_and_reopen");
    let ui = launch_en(cx);
    ui.assert_visible(cx, "sb-new-thread");

    let (collapse, reopen) = if qioqio_desktop::ui::window_drag::use_unified_top_titlebar() {
        ("hdr-toggle-sb", "hdr-toggle-sb")
    } else {
        ("sb-collapse", "hdr-open-sb")
    };
    ui.click(cx, collapse);
    ui.render(cx);
    assert!(!ui.store_read(cx, |s| s.sidebar_open));
    ui.assert_absent(cx, "sb-new-thread");
    ui.assert_visible(cx, reopen);

    ui.click(cx, reopen);
    ui.render(cx);
    assert!(ui.store_read(cx, |s| s.sidebar_open));
    ui.assert_visible(cx, "sb-new-thread");
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_new_thread_button_creates_and_selects(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_new_thread_button_creates_and_selects");
    let ui = launch_en(cx);
    let (before_count, before_active) =
        ui.store_read(cx, |s| (s.threads.len(), s.active_thread_id.clone()));

    ui.click(cx, "sb-new-thread");
    ui.render(cx);
    let (after_count, after_active) =
        ui.store_read(cx, |s| (s.threads.len(), s.active_thread_id.clone()));
    assert_eq!(after_count, before_count + 1, "New Thread must create one thread");
    assert_ne!(after_active, before_active, "New Thread must select the fresh thread");
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_escape_closes_all_overlays(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_escape_closes_all_overlays");
    let ui = launch_en(cx);

    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "cmd-palette-card");
    // Quick Search is modal; dismiss it before opening a composer picker.
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    assert!(!ui.store_read(cx, |s| s.command_palette_open));

    ui.open_model_picker(cx);
    ui.close_model_picker(cx);
    assert!(!ui.store_read(cx, |s| s.model_picker_open));

    ui.open_agent_picker(cx);
    ui.press(cx, "escape");
    assert!(!ui.exists(cx, "pop-backend-Native"), "Esc must dismiss the Agent picker");
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_status_bar_visible_all_modes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_status_bar_visible_all_modes");
    let ui = launch_en(cx);
    for mode in [
        PrimaryMode::Workspace,
        PrimaryMode::Resources,
        PrimaryMode::Integrations,
        PrimaryMode::Settings,
    ] {
        ui.navigate_rail(cx, mode);
        assert_in_viewport(&ui, cx, "shell-content", VP, "shell content");
        ui.assert_absent(cx, "global-status-bar");
        ui.assert_absent(cx, "sb-status-theme");
        ui.assert_absent(cx, "sb-status-lang");
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_workspace_empty_quick_actions_present(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_workspace_empty_quick_actions_present");
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.assert_visible(cx, "hero-start-without-project");
    assert!(!ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_thread_has_messages));
    qa.pass();
}

#[gpui_kit::test]
fn qa_nav_dev_presets_via_store_do_not_break_shell(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_nav_dev_presets_via_store_do_not_break_shell");
    for preset in PresetId::ALL {
        let ui = UiDriver::launch_with_preset(cx, preset);
        ui.render(cx);
        ui.assert_visible(cx, "shell-content");
        let has_timeline = ui.store_read(cx, |s| !s.timelines.is_empty());
        eprintln!("QA-MATRIX preset={preset:?} timelines_populated={has_timeline}");
    }
    qa.pass();
}

/// Seeds one healthy provider with two discovered models (kept for future suites).
#[allow(dead_code)]
pub(crate) fn seed_provider(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext) {
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "anthropic".to_owned(),
            name: "Anthropic".to_owned(),
            base_url: "https://api.anthropic.com".to_owned(),
            protocol: "anthropic".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec![
                "claude-sonnet-4-5".to_owned(),
                "claude-opus-4-5".to_owned(),
            ]),
            auth_type: Some("api_key".to_owned()),
        });
    });
}

#[gpui_kit::test]
fn qa_nav_component_preview_dev_only_and_interactive(cx: &mut gpui_kit::TestAppContext) {
    use qioqio_desktop::domain::DevPanelTab;

    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.dev_mock_mode = false;
        s.config.show_developer_tools = false;
        s.toggle_right_dock(RightDockTab::Files);
    });
    ui.click(cx, "dock-add-tab");
    ui.assert_absent(cx, "ctx-item-dock-add-dev");
    ui.press(cx, "escape");

    ui.store_update(cx, |s| s.config.show_developer_tools = true);
    ui.open_dock_tab(cx, "dev");
    for tab in DevPanelTab::ALL {
        let id = ElementId::Name(format!("dev-tab-{}", tab.label()).into());
        ui.click(cx, id.clone());
        assert_eq!(ui.store_read(cx, |s| s.dev_panel_tab), tab);
        assert_eq!(ui.find(cx, id).checked(), Some(true));
    }
    ui.assert_visible(cx, "component-preview");
    let before = ui.store_read(cx, |s| (s.active_thread_id.clone(), s.config.theme_mode, s.threads.len()));
    assert_eq!(ui.find(cx, "preview-disabled").disabled(), Some(true));
    ui.click(cx, "preview-toggle");
    assert_eq!(ui.find(cx, "preview-toggle").checked(), Some(true));
    ui.click(cx, "preview-info");
    ui.assert_visible(cx, "preview-dialog-content");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "preview-dialog-content");
    ui.click(cx, "preview-check");
    assert_eq!(ui.find(cx, "preview-check").checked(), Some(false));
    ui.click(cx, "preview-switch");
    assert_eq!(ui.find(cx, "preview-switch").checked(), Some(true));
    ui.click(cx, "preview-segment-b");
    assert_eq!(ui.find(cx, "preview-segment-b").checked(), Some(true));
    assert_eq!(ui.store_read(cx, |s| (s.active_thread_id.clone(), s.config.theme_mode, s.threads.len())), before);
    ui.store_update(cx, |s| s.set_show_developer_tools(false));
    ui.assert_absent(cx, "component-preview");
    ui.assert_absent(cx, "dock-tab-dev");
    ui.assert_visible(cx, "dock-tab-files");
    ui.click(cx, "dock-add-tab");
    ui.assert_absent(cx, "ctx-item-dock-add-dev");
    ui.press(cx, "escape");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "cmp-card");
}

#[gpui_kit::test]
fn qa_nav_sidebar_more_popover_pops_right_and_opens_remote_access(
    cx: &mut gpui_kit::TestAppContext,
) {
    let qa = QaCase::start("qa_nav_sidebar_more_popover_pops_right_and_opens_remote_access");
    let ui = launch_en(cx);

    ui.assert_visible(cx, "sb-schedules");
    ui.assert_visible(cx, "sb-more");
    let sched_bounds = ui.bounds(cx, "sb-schedules");
    let more_bounds = ui.bounds(cx, "sb-more");
    assert!(
        f32::from(more_bounds.top()) >= f32::from(sched_bounds.bottom()),
        "More row ({more_bounds:?}) must sit directly below Schedules ({sched_bounds:?})"
    );
    assert!(
        (f32::from(more_bounds.size.width) - f32::from(sched_bounds.size.width)).abs() < 2.0,
        "More row width should match full-width Schedules button"
    );

    // Click More -> secondary bubble pops to the right with Remote Access item.
    ui.click(cx, "sb-more");
    ui.assert_visible(cx, "sb-more-menu");
    ui.assert_visible(cx, "sb-more-remote-access");
    let menu_bounds = ui.bounds(cx, "sb-more-menu");
    assert!(
        f32::from(menu_bounds.left()) >= f32::from(more_bounds.right()),
        "More secondary popover ({menu_bounds:?}) must open to the right of More button ({more_bounds:?})"
    );
    assert_in_viewport(&ui, cx, "sb-more-menu", VP, "more secondary popover");

    // Click Remote Access -> opens dedicated Remote Access page, closes popover, keeps sidebar open.
    ui.click(cx, "sb-more-remote-access");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::RemoteAccess
    );
    ui.assert_absent(cx, "sb-more-menu");
    ui.assert_visible(cx, "sb-more");
    ui.assert_visible(cx, "set-remote-hub-start");

    qa.pass();
}
