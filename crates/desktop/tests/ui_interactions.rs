//! Headless GPUI UI interaction & layout regression tests for `qioqio-desktop`.
//!
//! Run with:
//! ```bash
//! cargo test -p qioqio-desktop --test ui_interactions
//! ```

mod ui_harness;

use gpui_kit::{ElementId, TestAppContext, px, size};

use qioqio_desktop::domain::{
    PresetId, ReasoningEffort, RightDockTab, TimelineItem, ToastLevel, WorkMode,
};
use qioqio_desktop::i18n::{LanguagePreference, Locale};
use qioqio_desktop::infra::config::{CODE_FONT_SIZE_DEFAULT, UI_FONT_SIZE_DEFAULT};
use qioqio_desktop::infra::env_check::{DetectedCredentialKind, DetectedLocalCredential};
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::infra::service::AgentBackend;
use qioqio_desktop::state::{LiveTurnEvent, PrimaryMode, ResourcesTab, SettingsTab};
use qioqio_desktop::theme::CodeThemePreference;
use qioqio_desktop::ui::controls::format_font_reset_tooltip;

use ui_harness::UiDriver;

/// Verifies the 2-column Model Switch, independent Thinking Effort popover, and Native Routing toggle:
/// - Clicking Provider rail icon filters list and keeps popover open without mutating active model
/// - Clicking star favorite button bookmarks model and populates `Favorites` category
/// - Clicking a Model row commits immediately and closes popover (no Done button)
/// - Independent Thinking Effort (`cmp-effort-btn`) & Native Routing (`cmp-mode-btn`) update state cleanly
#[gpui_kit::test]
fn ui_model_picker_browses_commits_on_select_and_independent_effort_routing(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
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

    ui.open_model_picker(cx);
    ui.assert_visible(cx, "mdl-rail-all");
    ui.assert_visible(cx, "mdl-rail-favorites");
    ui.assert_visible(cx, "mdl-rail-claude");

    // 1. Browse Anthropic / Claude on left brand rail -> keeps popover open without mutating model
    let initial_model = ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone());
    ui.click(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| s.model_picker_provider.clone()).as_deref(),
        Some("claude")
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        initial_model
    );

    // 2. Favorite `claude-opus-4-5` -> check persisted favorites -> browse Favorites rail
    ui.click(cx, "mdl-fav-pop-cat-mdl-1");
    assert!(ui.store_read(cx, |s| s.is_favorite_model("claude-opus-4-5")));

    // 3. Click Claude Opus 4.5 -> commits selection AND closes popover immediately
    ui.click(cx, "pop-cat-mdl-1");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "claude-opus-4-5"
    );

    // 4. Independent Thinking Effort selector outside Model Switch
    ui.click(cx, "cmp-effort-btn");
    ui.assert_visible(cx, "pop-eff-Max");
    ui.click(cx, "pop-eff-Max");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().reasoning_effort),
        ReasoningEffort::Max
    );

    // 5. M6 Adaptive Routing inside Permission Mode popover on Native runtime
    ui.open_permission_picker(cx);
    ui.assert_visible(cx, "mdl-route-adaptive");
    ui.click(cx, "mdl-route-adaptive");
    assert!(ui.store_read(cx, |s| s.config.adaptive_plugin_routing));
}

/// Verifies single-agent session isolation and secondary confirmation modal:
/// - Empty thread switches agents directly with zero confirmation modal
/// - Active thread with messages opens `agent-switch-dialog` without mutating active agent
/// - Cancel keeps current agent & thread untouched
/// - Confirm creates a new thread bound to target agent and auto-sends compressed handoff context
#[gpui_kit::test]
fn ui_agent_switch_direct_when_empty_and_handoff_modal_when_active(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Empty thread -> direct switch to Claude Code without modal
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpClaudeCode");
    ui.assert_absent(cx, "agent-switch-dialog");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpClaudeCode
    );

    // 2. Add a real conversation turn so session is now locked to Claude Code
    let orig_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.seed_completed_turn(
        cx,
        "Inspect the rate limiter middleware",
        "Found sliding window bug in rate_limit.rs.",
    );

    // 3. Attempt to switch to Codex -> must open secondary confirmation dialog, NOT mutate agent
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpCodex");
    ui.assert_visible(cx, "agent-switch-dialog");
    ui.assert_visible(cx, "agent-switch-confirm");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpClaudeCode
    );

    // 4. Click Cancel -> dialog closes, original agent preserved
    ui.click(cx, "agent-switch-cancel");
    ui.assert_absent(cx, "agent-switch-dialog");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpClaudeCode
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone().unwrap()),
        orig_tid
    );

    // 5. Trigger switch again and Confirm -> opens brand-new Codex session with structured SessionHandoff event
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpCodex");
    ui.assert_visible(cx, "agent-switch-dialog");
    ui.click(cx, "agent-switch-confirm");

    ui.assert_absent(cx, "agent-switch-dialog");
    let new_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(new_tid, orig_tid, "confirming must create a new session");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpCodex
    );

    // Must be recorded as TimelineItem::SessionHandoff (NOT UserMessage) and must NOT pollute prompt_history.
    let (handoff_id, handoff_payload, has_user_msg, turn_backend, turn_model) =
        ui.store_read(cx, |s| {
            let items = s.active_timeline();
            let handoff = items.iter().find_map(|item| match item {
                TimelineItem::SessionHandoff {
                    id,
                    from_backend,
                    to_backend,
                    payload,
                    expanded,
                    ..
                } => {
                    assert_eq!(*from_backend, AgentBackend::AcpClaudeCode);
                    assert_eq!(*to_backend, AgentBackend::AcpCodex);
                    assert!(!*expanded, "handoff internal payload must be collapsed by default");
                    Some((id.clone(), payload.clone()))
                }
                _ => None,
            });
            let (hid, hpayload) = handoff.expect("expected TimelineItem::SessionHandoff");
            let has_user = items
                .iter()
                .any(|item| matches!(item, TimelineItem::UserMessage { .. }));
            let turn = items.iter().find_map(|item| match item {
                TimelineItem::AssistantTurn {
                    agent_backend,
                    model_id,
                    ..
                } => Some((*agent_backend, model_id.clone())),
                _ => None,
            });
            let (tb, tm) = turn.expect("expected AssistantTurn");
            (hid, hpayload, has_user, tb, tm)
        });
    assert!(
        !has_user_msg,
        "system handoff must NOT be stored/rendered as a UserMessage"
    );
    assert_eq!(turn_backend, Some(AgentBackend::AcpCodex));
    assert_ne!(
        turn_model, "claude-sonnet-4-5",
        "Codex ACP session without probed Codex models must not inherit Native's default Claude model"
    );
    assert!(handoff_payload.contains("Claude Code → Codex"));
    assert!(handoff_payload.contains("Inspect the rate limiter middleware"));
    assert!(
        ui.store_read(cx, |s| !s.prompt_history.iter().any(|p| p.contains("[Session Handoff"))),
        "internal handoff payload must not enter user composer prompt_history"
    );

    // Handoff header & status badge are visible while internal summary stays collapsed by default;
    // clicking the toggle expands and re-collapses the detail body.
    let toggle_id = ElementId::Name(format!("handoff-toggle-{handoff_id}").into());
    let body_id = ElementId::Name(format!("handoff-body-{handoff_id}").into());
    ui.assert_visible(cx, toggle_id.clone());
    ui.assert_visible(cx, ElementId::Name(format!("handoff-status-{handoff_id}").into()));
    ui.assert_absent(cx, body_id.clone());

    ui.click(cx, toggle_id.clone());
    ui.assert_visible(cx, body_id.clone());
    ui.click(cx, toggle_id);
    ui.assert_absent(cx, body_id);
}

/// Verifies Codex-style permission switcher beside `+` on the composer action row.
#[gpui_kit::test]
fn ui_permission_mode_picker_switches_modes_cleanly(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // `+` attach button and permission mode pill sit on the same horizontal row as Send
    ui.assert_visible(cx, "cmp-attach-btn");
    ui.assert_visible(cx, "cmp-mode-btn");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_horizontally_aligned(cx, "cmp-attach-btn", "cmp-mode-btn", 4.0);
    ui.assert_horizontally_aligned(cx, "cmp-mode-btn", "cmp-send-circle", 4.0);

    // Switch Supervised -> Plan
    ui.open_permission_picker(cx);
    ui.click(cx, "pop-mode-Plan");
    ui.assert_absent(cx, "pop-mode-Plan");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().work_mode),
        WorkMode::Plan
    );

    // Switch Plan -> Full access (Auto)
    ui.open_permission_picker(cx);
    ui.click(cx, "pop-mode-Auto");
    ui.assert_absent(cx, "pop-mode-Auto");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().work_mode),
        WorkMode::Auto
    );
}

/// Verifies message action bars:
/// - Assistant `[Fork]` button creates a real branched thread truncated to that reply
/// - User `[Revert]` button opens `Confirm Undo` modal (`undo-confirm-modal`), allows toggling
///   `Revert file changes`, cancels cleanly without mutating, and on confirm truncates timeline
///   before that message AND restores both prompt text and sent attachments (`composer_chips`)
#[gpui_kit::test]
fn ui_message_actions_fork_and_revert_restore_composer(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{ContextChipKind, DiffFile, FileChangeStatus};

    let ui = UiDriver::launch_empty_thread(cx);
    let orig_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    let (_u1, t1) = ui.seed_completed_turn(cx, "Step one prompt", "Step one response");

    // Seed pre-turn checkpoint + attachments on turn 2 + changed file diff on thread
    ui.store_update(cx, |s| {
        s.add_composer_chip(ContextChipKind::File, "sidebar.rs", "crates/desktop/src/ui/sidebar.rs");
        s.add_composer_chip(ContextChipKind::Skill, "$audit", "skills/audit/SKILL.md");
    });
    let (u2, _t2) = ui.seed_completed_turn(cx, "Step two editable prompt", "Step two response");
    ui.store_update(cx, |s| {
        if let Some(items) = s.timelines.get_mut(&orig_tid)
            && let Some(pos) = items
                .iter()
                .position(|i| matches!(i, TimelineItem::UserMessage { id, .. } if id == &u2))
        {
            items.insert(
                pos,
                TimelineItem::CheckpointMarker {
                    id: "cp-before-u2".into(),
                    turn_index: 2,
                    git_ref: "abc1234deadb".into(),
                    files_changed: 1,
                    added: 20,
                    removed: 5,
                    summary: "Pre-turn checkpoint".into(),
                },
            );
        }
        s.diffs.insert(
            orig_tid.clone(),
            vec![DiffFile {
                id: "diff-sidebar".into(),
                path: "crates/desktop/src/ui/sidebar.rs".into(),
                status: FileChangeStatus::Modified,
                staged: false,
                language: "rust".into(),
                added: 20,
                removed: 67,
                hunks: Vec::new(),
                checkpoint_turn: Some(2),
            }],
        );
    });

    // 1. Click Fork on the first assistant turn
    let fork_id = ElementId::Name(format!("fork-turn-{t1}").into());
    ui.assert_visible(cx, fork_id.clone());
    ui.click(cx, fork_id);

    let forked_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(forked_tid, orig_tid);
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 2);

    // 2. Return to original thread and click Undo on second user message -> opens Confirm Undo modal
    ui.store_update(cx, |s| s.select_thread(&orig_tid));
    let revert_id = ElementId::Name(format!("usr-revert-btn-{u2}").into());
    ui.assert_visible(cx, revert_id.clone());
    ui.click(cx, revert_id.clone());
    ui.assert_visible(cx, "undo-confirm-modal");
    ui.assert_visible(cx, "undo-revert-files-checkbox");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 5);

    // 3. Cancel keeps modal closed and timeline intact
    ui.click(cx, "undo-confirm-cancel");
    ui.assert_absent(cx, "undo-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 5);

    // 4. Re-open, toggle Revert file changes checkbox twice (leave unchecked), then confirm
    ui.click(cx, revert_id);
    ui.assert_visible(cx, "undo-confirm-modal");
    ui.click(cx, "undo-revert-files-checkbox");
    assert!(ui.store_read(cx, |s| {
        s.pending_undo_confirm
            .as_ref()
            .is_some_and(|p| p.revert_files)
    }));
    ui.click(cx, "undo-revert-files-checkbox");
    assert!(!ui.store_read(cx, |s| {
        s.pending_undo_confirm
            .as_ref()
            .is_some_and(|p| p.revert_files)
    }));
    ui.click(cx, "undo-confirm-ok");
    ui.assert_absent(cx, "undo-confirm-modal");

    // Timeline is truncated before u2 (plus pre-u2 checkpoint) and BOTH text + attachments return
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 3);
    assert_eq!(ui.composer_text(cx), "Step two editable prompt");
    let restored_chips: Vec<(ContextChipKind, String)> = ui.store_read(cx, |s| {
        s.composer_chips
            .iter()
            .map(|c| (c.kind.clone(), c.label.clone()))
            .collect()
    });
    assert_eq!(
        restored_chips,
        vec![
            (ContextChipKind::File, "sidebar.rs".to_owned()),
            (ContextChipKind::Skill, "$audit".to_owned()),
        ]
    );
}

/// Verifies auth error banner displays real actionable buttons (`Add API Key`, `Self-Check`, `Retry`, `Dismiss`)
/// instead of legacy mock failover buttons.
#[gpui_kit::test]
fn ui_error_banner_auth_actions_navigate_to_providers_and_self_check(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let (_uid, turn_id) = ui.seed_completed_turn(cx, "Hello QioQio", "");
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::TurnError {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            message: "fail-closed: no API key found for provider 'codex-cli'".to_owned(),
        });
    });

    let err_id = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .rev()
            .find_map(|item| match item {
                TimelineItem::ErrorBanner { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("error banner in timeline")
    });

    let retry_btn = ElementId::Name(format!("err-retry-{err_id}").into());
    let providers_btn = ElementId::Name(format!("err-providers-{err_id}").into());
    let selfcheck_btn = ElementId::Name(format!("err-selfcheck-{err_id}").into());
    let legacy_mock_btn = ElementId::Name(format!("err-failover-{err_id}").into());

    ui.assert_visible(cx, retry_btn);
    ui.assert_visible(cx, providers_btn.clone());
    ui.assert_visible(cx, selfcheck_btn.clone());
    ui.assert_absent(cx, legacy_mock_btn);

    // Click Self-Check -> lands on Settings -> Environment & Check
    ui.click(cx, selfcheck_btn);
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Environment)
    );

    // Return to Workspace and click Add API Key -> lands on Resources -> Providers with Add form open
    ui.navigate_rail(cx, PrimaryMode::Workspace);
    ui.click(cx, providers_btn);
    assert_eq!(
        ui.store_read(cx, |s| (
            s.primary_mode,
            s.resources_tab,
            s.add_provider_open
        )),
        (PrimaryMode::Resources, ResourcesTab::Providers, true)
    );
}

/// Enforces the anti-abuse redline in Desktop UI: abuse-blocked proxy templates (e.g. Antigravity
/// reverse proxy) remain rendered in disabled state and clicking them cannot select/enable them.
#[gpui_kit::test]
fn ui_anti_abuse_provider_entry_stays_disabled(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);
    ui.navigate_rail(cx, PrimaryMode::Resources);
    ui.store_update(cx, |s| {
        s.resources_tab = ResourcesTab::Providers;
        s.add_provider_open = true;
        s.add_provider_template = 0;
    });

    ui.assert_visible(cx, "add-prov-tpl-antigravity-reverse-proxy");
    let before_tpl = ui.store_read(cx, |s| s.add_provider_template);
    ui.click(cx, "add-prov-tpl-antigravity-reverse-proxy");
    let after_tpl = ui.store_read(cx, |s| s.add_provider_template);
    assert_eq!(
        before_tpl, after_tpl,
        "clicking abuse-blocked Antigravity reverse proxy entry must not select or enable it"
    );
    // Dedicated Unsupported Proxy Channels section keeps ONLY Antigravity strictly disabled
    assert_eq!(
        ui.find(cx, "res-blocked-btn-antigravity-reverse-proxy")
            .disabled(),
        Some(true)
    );
    ui.assert_absent(cx, "res-blocked-btn-claude-subscription-proxy");
    ui.assert_absent(cx, "res-blocked-btn-local-client-credential-proxy");
    // When qioqiod is not connected, Providers header offers one-click Start qioqiod button
    ui.assert_visible(cx, "res-prov-start-daemon");
}

/// Verifies Orca/Visual-Reference layout, bottom status bar alignment, theme menu, silent EN/ZH toggle & typography invariants:
/// 1. 29px StatusBar controls (`sb-status-gw`, `sb-status-theme`, `sb-status-lang`, `sb-status-dev`) align horizontally
///    and `rail-mode-Settings` lives in the persistent Sidebar footer
/// 2. Bottom bar quick toggles switch locale & 4 palettes silently (without spamming toasts) and unlock Dev Drawer
/// 3. Sidebar search toggle reveals search input and unified font size presets (`14 / 16 / 18 / 20`) apply cleanly
#[gpui_kit::test]
fn ui_layout_alignment_and_unified_font_size_presets(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ThemePreference;
    use qioqio_desktop::i18n::Locale;

    let ui = UiDriver::launch_with_preset(cx, PresetId::MultiFileDiffAndCheckpoints);
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::clear_toasts);

    // 1. 29px Global Bottom Status Bar + Sidebar footer Settings (Dev control hidden by default)
    ui.assert_visible(cx, "global-status-bar");
    ui.assert_visible(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "sb-status-gw");
    ui.assert_visible(cx, "sb-status-theme");
    ui.assert_visible(cx, "sb-status-lang");
    ui.assert_absent(cx, "sb-status-dev");
    ui.assert_horizontally_aligned(cx, "sb-status-gw", "sb-status-theme", 3.0);
    ui.assert_horizontally_aligned(cx, "sb-status-gw", "sb-status-lang", 3.0);

    // 2. Quick Language & 4-Palette Theme Popover toggles stay silent (zero repetitive toasts)
    let before_loc = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    ui.click(cx, "sb-status-lang");
    let after_loc = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(before_loc, after_loc, "sb-status-lang must toggle EN <-> ZH live");
    assert!(
        ui.store_read(cx, |s| s.toasts.is_empty()),
        "toggling language must not emit repetitive desktop.toml toasts"
    );
    ui.click(cx, "sb-status-lang");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale), before_loc);

    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioCream
    );
    ui.click(cx, "sb-status-theme");
    ui.assert_visible(cx, "theme-menu-light");
    ui.assert_visible(cx, "theme-menu-night");
    ui.assert_visible(cx, "theme-menu-cream");
    ui.assert_visible(cx, "theme-menu-midnight");
    ui.assert_visible(cx, "theme-menu-system");
    let bar_top = ui.bounds(cx, "global-status-bar").origin.y;
    let menu_bottom = ui.bounds(cx, "theme-menu").bottom();
    assert!(
        menu_bottom <= bar_top + gpui_kit::px(2.0),
        "theme menu ({menu_bottom:?}) must open upward above status bar ({bar_top:?})"
    );
    ui.click(cx, "theme-menu-midnight");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioMidnight
    );
    ui.click(cx, "sb-status-theme");
    ui.click(cx, "theme-menu-light");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Light
    );
    ui.click(cx, "sb-status-theme");
    ui.click(cx, "theme-menu-cream");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioCream
    );
    assert!(
        ui.store_read(cx, |s| s.toasts.is_empty()),
        "switching themes must not emit repetitive toasts"
    );
    let _ = Locale::EnUs;

    // 3. Production hides Dev control until developer tools/shortcut is enabled; once enabled it opens DevPanel
    ui.store_update(cx, |s| s.set_show_developer_tools(true));
    ui.assert_visible(cx, "sb-status-dev");
    ui.assert_horizontally_aligned(cx, "sb-status-gw", "sb-status-dev", 3.0);
    ui.click(cx, "sb-status-dev");
    assert_eq!(
        ui.store_read(cx, |s| (s.right_dock_open, s.right_dock_tab, s.dev_mock_mode)),
        (true, RightDockTab::DevPanel, true)
    );
    ui.assert_visible(cx, "dock-tab-files");

    // 4. Sidebar search toggle opens filter input cleanly
    ui.assert_visible(cx, "sb-search-toggle");
    ui.click(cx, "sb-search-toggle");
    assert!(ui.store_read(cx, |s| s.sidebar_search_open));

    // 5. Navigate to Settings -> General via Sidebar footer and test UI & Code font size steppers
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.store_update(cx, |s| {
        s.settings_tab = SettingsTab::General;
        s.set_ui_font_size(16.0);
        s.set_code_font_size(13.0);
    });

    ui.assert_visible(cx, "set-font-stepper");
    ui.assert_visible(cx, "set-font-dec");
    ui.assert_visible(cx, "set-font-inc");
    ui.assert_horizontally_aligned(cx, "set-font-dec", "set-font-inc", 3.0);

    // 16 -> 14 via 2 dec clicks
    for _ in 0..2 {
        ui.click(cx, "set-font-dec");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 14.0).abs() < 0.01);

    // 14 -> 20 via 6 inc clicks
    for _ in 0..6 {
        ui.click(cx, "set-font-inc");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 20.0).abs() < 0.01);

    // 20 -> 16 via 4 dec clicks
    for _ in 0..4 {
        ui.click(cx, "set-font-dec");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 16.0).abs() < 0.01);

    // Scroll down to Code Font Size stepper and test 13 -> 12 -> 13
    {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.scroll(
                ElementId::Name("set-code-theme-btn".into()),
                gpui_kit::ScrollDelta::Pixels(gpui_kit::Point::new(
                    gpui_kit::px(0.0),
                    gpui_kit::px(-500.0),
                )),
                cx,
            );
            window.render_frame(cx);
        })
        .expect("scroll settings down");
    }
    ui.assert_visible(cx, "set-code-size-stepper");
    ui.assert_horizontally_aligned(cx, "set-code-size-dec", "set-code-size-inc", 3.0);
    ui.click(cx, "set-code-size-dec");
    assert!((ui.store_read(cx, |s| s.config.font_size_code) - 12.0).abs() < 0.01);
    ui.click(cx, "set-code-size-inc");
    assert!((ui.store_read(cx, |s| s.config.font_size_code) - 13.0).abs() < 0.01);
}

/// Verifies Command Palette opens via Sidebar `Add Project` button and dismisses cleanly via back button.
#[gpui_kit::test]
fn ui_command_palette_opens_and_closes_cleanly(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);
    ui.assert_absent(cx, "cmd-palette-card");

    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_visible(cx, "cmd-pal-back");

    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");
}

/// Verifies Sidebar Project Filter dropdown (`All Projects` / per-project) and `New Thread` button.
#[gpui_kit::test]
fn ui_sidebar_view_switcher_and_new_thread_flow(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::MultiFileDiffAndCheckpoints);

    let first_proj_id = ui.store_read(cx, |s| s.projects.first().map(|p| p.id.clone()).unwrap());
    ui.click(cx, "sb-project-filter");
    ui.assert_visible(cx, "sb-proj-opt-all");
    ui.click(
        cx,
        ElementId::Name(format!("sb-proj-opt-{first_proj_id}").into()),
    );
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_project_filter.clone()),
        Some(first_proj_id)
    );

    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-all");
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_project_filter.clone()),
        None
    );

    let prev_tid = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "sb-new-thread");
    let next_tid = ui.store_read(cx, |s| s.active_thread_id.clone());
    assert_ne!(next_tid, prev_tid, "New Thread button must switch to a fresh draft thread");
}

/// Verifies redesigned 1-step Add Provider form (single primary CTA, protocol toggles, cancel)
/// and Detected Local Credentials one-click import strip.
#[gpui_kit::test]
fn ui_add_provider_form_protocol_and_detected_local_credentials(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(cx, gpui_kit::size(gpui_kit::px(1280.0), gpui_kit::px(980.0)));
    ui.navigate_rail(cx, PrimaryMode::Resources);
    ui.store_update(cx, |s| {
        s.resources_tab = ResourcesTab::Providers;
        s.detected_local_credentials = vec![
            DetectedLocalCredential {
                kind: DetectedCredentialKind::OAuthSubscription,
                provider_id: "codex-chatgpt-oauth".to_owned(),
                display_name: "Codex / ChatGPT OAuth (pro)".to_owned(),
                base_url: "https://chatgpt.com/backend-api/codex".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "Codex CLI · ~/.codex/auth.json".to_owned(),
                masked_key: "user@example.com".to_owned(),
                api_key: Some("oauth-access-token".to_owned()),
                refresh_token: Some("oauth-refresh-token".to_owned()),
                adapter_id: Some("openai_chatgpt".to_owned()),
                account_identity: Some("user@example.com".to_owned()),
                plan_type: Some("pro".to_owned()),
                models: vec!["gpt-5.3-codex".to_owned()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "zcode-deepseek".to_owned(),
                display_name: "DeepSeek (ZCode)".to_owned(),
                base_url: "https://api.deepseek.com/v1".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".to_owned(),
                masked_key: "sk-ds-…1234".to_owned(),
                api_key: Some("sk-ds-test-key".to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["deepseek-chat".to_owned()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::LocalServer,
                provider_id: "local-ollama".to_owned(),
                display_name: "Local Ollama".to_owned(),
                base_url: "http://127.0.0.1:11434/v1".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: true,
                source_label: "Local · 127.0.0.1:11434".to_owned(),
                masked_key: "No key required".to_owned(),
                api_key: None,
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: Vec::new(),
            },
        ];
    });

    // 1. Compact detected-credentials notice bar -> clicking Review & Import opens CredentialScanModal
    ui.assert_visible(cx, "res-prov-scan-creds");
    ui.assert_visible(cx, "res-open-scan-modal");
    ui.click(cx, "res-open-scan-modal-btn");
    ui.assert_visible(cx, "cred-scan-modal");
    ui.assert_visible(cx, "res-detected-creds-section");
    ui.assert_visible(cx, "res-import-all-creds");
    ui.assert_visible(cx, "res-import-cred-codex-chatgpt-oauth");
    ui.assert_visible(cx, "res-import-cred-zcode-deepseek");
    ui.assert_visible(cx, "res-import-cred-local-ollama");

    // 1a. Strict layout containment guard: Import All and every row button must stay strictly inside modal bounds
    let modal_bounds = ui.find(cx, "cred-scan-modal").bounds();
    for btn_id in [
        "res-import-all-creds",
        "res-import-cred-codex-chatgpt-oauth",
        "res-import-cred-zcode-deepseek",
        "res-import-cred-local-ollama",
    ] {
        let b = ui.find(cx, btn_id).bounds();
        assert!(
            b.left() >= modal_bounds.left() && b.right() <= modal_bounds.right(),
            "button '{btn_id}' ({b:?}) overflowed Credential Scan modal bounds ({modal_bounds:?})"
        );
    }
    ui.click(cx, "cred-modal-close");
    ui.assert_absent(cx, "cred-scan-modal");

    // 1b. Subscription Accounts OAuth buttons & CLIProxyAPI Local Proxy card visible
    ui.assert_visible(cx, "res-subscriptions-section");
    ui.assert_visible(cx, "res-oauth-codex-device");
    ui.assert_visible(cx, "res-oauth-codex-pkce");
    ui.assert_visible(cx, "res-oauth-claude-pkce");
    ui.assert_visible(cx, "res-local-proxy-panel");
    ui.assert_visible(cx, "res-proxy-copy-openai");
    ui.assert_visible(cx, "res-proxy-copy-anthropic");
    let proxy_bounds = ui.find(cx, "res-local-proxy-panel").bounds();
    for btn_id in ["res-proxy-copy-openai", "res-proxy-copy-anthropic"] {
        let b = ui.find(cx, btn_id).bounds();
        assert!(
            b.left() >= proxy_bounds.left() && b.right() <= proxy_bounds.right(),
            "button '{btn_id}' ({b:?}) overflowed Local Proxy card bounds ({proxy_bounds:?})"
        );
    }

    // 2. Open Add Provider centered modal -> header Add button remains visible, 3 tabs switch cleanly
    ui.click(cx, "res-prov-add-toggle");
    ui.assert_visible(cx, "add-prov-panel");
    ui.assert_visible(cx, "res-prov-add-toggle");
    ui.assert_visible(cx, "add-prov-submit");
    ui.assert_visible(cx, "add-prov-cancel");

    ui.click(cx, "add-prov-tab-local");
    ui.assert_visible(cx, "add-prov-local-local-ollama");
    ui.click(cx, "add-prov-tab-oauth");
    ui.assert_visible(cx, "modal-oauth-codex-device");
    ui.click(cx, "add-prov-tab-apikey");

    // 3. Clicking OpenRouter template updates protocol to openai-compat; manual Gemini toggle overrides it
    ui.click(cx, "add-prov-tpl-openrouter");
    assert_eq!(
        ui.store_read(cx, |s| s.add_provider_protocol.clone()),
        "openai-compat"
    );
    ui.click(cx, "add-prov-proto-gemini");
    assert_eq!(
        ui.store_read(cx, |s| s.add_provider_protocol.clone()),
        "gemini"
    );

    // 4. Cancel closes modal cleanly
    ui.click(cx, "add-prov-cancel");
    ui.assert_absent(cx, "add-prov-panel");
    ui.assert_visible(cx, "res-prov-add-toggle");
}

/// Real end-to-end GPUI UI + live `qioqiod` test using the production platform Keychain
/// (`test_keychain: false` -> `FileVaultKeychain` 0600 vault on Linux):
/// Verifies clicking `Import OAuth` and `Import All (N)` in the actual Desktop UI genuinely
/// persists both OAuth subscriptions and API keys into `qioqiod`, transitions buttons to
/// `Imported`, and produces zero error toasts.
#[gpui_kit::test]
fn ui_detected_credentials_import_and_import_all_succeed_against_live_qioqiod(
    cx: &mut TestAppContext,
) {
    use std::time::{Duration, Instant};

    use qioqio_desktop::domain::ToastLevel;
    use qioqio_desktop::infra::http_client::GatewayEndpointConfig;
    use qioqio_gateway_daemon::ServeOptions;
    use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};

    let ui = UiDriver::launch(cx);
    let tmp = tempfile::tempdir().expect("tempdir");
    let gw_home = tmp.path().join("gw-home");
    std::fs::create_dir_all(&gw_home).expect("mkdir gw-home");

    let rt = ui.store_read(cx, |s| s.runtime.clone());
    let (daemon, control_port, token) = rt.block_on(async {
        let daemon = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
            mode: SubsystemMode::Unified,
            gateway: ServeOptions {
                ephemeral_ports: true,
                // Exercise the REAL platform Keychain backend (Linux 0600 FileVaultKeychain),
                // NOT the in-memory FakeKeychain!
                test_keychain: false,
                home_override: Some(gw_home.clone()),
                ..ServeOptions::default()
            },
            session_registry_path: None,
        })
        .await
        .expect("start real qioqiod with platform keychain");
        let ports = daemon.gateway_ports().expect("gateway ports");
        let token_path = daemon
            .gateway_runtime()
            .expect("gw runtime")
            .paths
            .control_token_file();
        let token = std::fs::read_to_string(&token_path)
            .expect("read token")
            .trim()
            .to_owned();
        (daemon, ports.control, token)
    });

    ui.navigate_rail(cx, PrimaryMode::Resources);
    ui.store_update(cx, |s| {
        s.resources_tab = ResourcesTab::Providers;
        s.http_client
            .configure_gateway(Some(GatewayEndpointConfig::loopback(
                control_port,
                Some(token.clone()),
            )));
        s.toasts.clear();
        s.detected_local_credentials = vec![
            DetectedLocalCredential {
                kind: DetectedCredentialKind::OAuthSubscription,
                provider_id: "codex-chatgpt-oauth".to_owned(),
                display_name: "Codex / ChatGPT OAuth (plus)".to_owned(),
                base_url: "https://chatgpt.com/backend-api/codex".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "Codex CLI · ~/.codex/auth.json".to_owned(),
                masked_key: "user@privaterelay.example.com".to_owned(),
                api_key: Some("oauth-live-access-token".to_owned()),
                refresh_token: Some("oauth-live-refresh-token".to_owned()),
                adapter_id: Some("openai_chatgpt".to_owned()),
                account_identity: Some("user@privaterelay.example.com".to_owned()),
                plan_type: Some("plus".to_owned()),
                models: vec!["gpt-5.3-codex".to_owned()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "claude-code-settings".to_owned(),
                display_name: "Claude Code (settings.json)".to_owned(),
                base_url: "https://open.bigmodel.cn/api/anthropic".to_owned(),
                protocol: "anthropic".to_owned(),
                local: false,
                source_label: "Claude Code · ~/.claude/settings.json".to_owned(),
                masked_key: "sk-ant…R7Jz".to_owned(),
                api_key: Some("sk-ant-test-key-123456".to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["glm-5".to_owned()],
            },
            DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "zcode-deepseek".to_owned(),
                display_name: "DeepSeek (ZCode)".to_owned(),
                base_url: "https://api.deepseek.com/v1".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".to_owned(),
                masked_key: "sk-ds-…38f7".to_owned(),
                api_key: Some("sk-ds-test-key-987654".to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: vec!["deepseek-chat".to_owned()],
            },
        ];
    });

    // 1. Open Credential Scan Modal from the detected notice bar, then click single-row `Import OAuth`
    ui.click(cx, "res-open-scan-modal-btn");
    ui.assert_visible(cx, "cred-scan-modal");
    ui.click(cx, "res-import-cred-codex-chatgpt-oauth");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        cx.run_until_parked();
        let imported = ui.store_read(cx, |s| {
            s.live_subscriptions
                .iter()
                .any(|sub| sub.id == "codex-chatgpt-oauth" && sub.token_stored)
        });
        if imported {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        ui.store_read(cx, |s| s
            .live_subscriptions
            .iter()
            .any(|sub| sub.id == "codex-chatgpt-oauth" && sub.token_stored)),
        "expected codex-chatgpt-oauth to be imported with token_stored=true; toasts={:?}",
        ui.store_read(cx, |s| s.toasts.clone())
    );
    ui.assert_absent(cx, "res-import-cred-codex-chatgpt-oauth");

    // 2. Click `Import All (2)` -> must sequentially import both remaining API-key providers
    ui.click(cx, "res-import-all-creds");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        cx.run_until_parked();
        let both_ready = ui.store_read(cx, |s| {
            s.live_providers
                .iter()
                .any(|p| p.id == "claude-code-settings" && p.key_stored)
                && s.live_providers
                    .iter()
                    .any(|p| p.id == "zcode-deepseek" && p.key_stored)
        });
        if both_ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let (providers_ready, error_toasts) = ui.store_read(cx, |s| {
        let ready: Vec<String> = s
            .live_providers
            .iter()
            .filter(|p| p.key_stored)
            .map(|p| p.id.clone())
            .collect();
        let errs: Vec<String> = s
            .toasts
            .iter()
            .filter(|t| t.level == ToastLevel::Error)
            .map(|t| format!("{}: {:?}", t.title, t.detail))
            .collect();
        (ready, errs)
    });
    assert!(
        error_toasts.is_empty(),
        "expected zero error toasts during live Import/Import All, got: {error_toasts:?}"
    );
    assert!(
        providers_ready.contains(&"claude-code-settings".to_owned()),
        "missing claude-code-settings in ready providers: {providers_ready:?}"
    );
    assert!(
        providers_ready.contains(&"zcode-deepseek".to_owned()),
        "missing zcode-deepseek in ready providers: {providers_ready:?}"
    );
    // All 3 rows are now marked Imported -> Import All button must disappear
    ui.assert_absent(cx, "res-import-all-creds");
    ui.assert_absent(cx, "res-import-cred-claude-code-settings");
    ui.assert_absent(cx, "res-import-cred-zcode-deepseek");

    // 3. Close scan modal, create a new provider via AddProviderModal, verify live persistence & delete confirm modal
    ui.click(cx, "cred-modal-close");
    ui.assert_absent(cx, "cred-scan-modal");

    ui.click(cx, "res-prov-add-toggle");
    ui.assert_visible(cx, "add-prov-panel");
    ui.click(cx, "add-prov-tpl-deepseek");
    ui.click(cx, "add-prov-submit");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        cx.run_until_parked();
        let created = ui.store_read(cx, |s| {
            !s.add_provider_open && s.live_providers.iter().any(|p| p.id == "deepseek")
        });
        if created {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    ui.assert_absent(cx, "add-prov-panel");
    ui.assert_visible(cx, "res-prov-edit-deepseek");
    ui.assert_visible(cx, "res-prov-del-deepseek");
    ui.click(cx, "res-prov-del-deepseek");
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-cancel");
    ui.assert_absent(cx, "delete-confirm-modal");

    rt.block_on(async {
        let _ = daemon.shutdown().await;
    });
}

/// Verifies live bilingual language switching (`Follow System` / `English` / `简体中文`)
/// in `Settings -> General`: live store update, TOML persistence, and zero button overflow.
#[gpui_kit::test]
fn ui_language_switcher_toggles_between_en_zh_and_system_and_persists(cx: &mut TestAppContext) {
    use qioqio_desktop::i18n::{LanguagePreference, Locale};

    let ui = UiDriver::launch(cx);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.store_update(cx, |s| s.settings_tab = SettingsTab::General);

    ui.assert_visible(cx, "set-language-row");
    ui.assert_visible(cx, "set-lang-btn");

    let row_bounds = ui.find(cx, "set-language-row").bounds();
    let btn_bounds = ui.find(cx, "set-lang-btn").bounds();
    assert!(
        btn_bounds.left() >= row_bounds.left() && btn_bounds.right() <= row_bounds.right(),
        "language select '{btn_bounds:?}' overflowed language row ({row_bounds:?})"
    );
    assert!(
        f32::from(btn_bounds.size.height) >= 29.0,
        "set-lang-btn height must match ControlSize::Default (>= 29px), got {:?}",
        btn_bounds.size.height
    );

    // Switch to Simplified Chinese via Select dropdown
    ui.click(cx, "set-lang-btn");
    ui.assert_visible(cx, "set-lang-zh");
    ui.click(cx, "set-lang-zh");
    assert_eq!(
        ui.store_read(cx, |s| (s.config.language, s.active_locale())),
        (LanguagePreference::ZhCn, Locale::ZhCn)
    );
    let cfg_path = ui.store_read(cx, |s| s.config_path.clone());
    let toml_zh = std::fs::read_to_string(&cfg_path).expect("read persisted desktop.toml");
    assert!(
        toml_zh.contains("language = \"zh-CN\""),
        "expected persisted zh-CN in desktop.toml, got:\n{toml_zh}"
    );

    // Switch to English via Select dropdown
    ui.click(cx, "set-lang-btn");
    ui.assert_visible(cx, "set-lang-en");
    ui.click(cx, "set-lang-en");
    assert_eq!(
        ui.store_read(cx, |s| (s.config.language, s.active_locale())),
        (LanguagePreference::EnUs, Locale::EnUs)
    );
    let toml_en = std::fs::read_to_string(&cfg_path).expect("read persisted desktop.toml");
    assert!(
        toml_en.contains("language = \"en\""),
        "expected persisted en in desktop.toml, got:\n{toml_en}"
    );

    // Switch back to Follow System via Select dropdown
    ui.click(cx, "set-lang-btn");
    ui.assert_visible(cx, "set-lang-system");
    ui.click(cx, "set-lang-system");
    assert_eq!(
        ui.store_read(cx, |s| s.config.language),
        LanguagePreference::System
    );
    let toml_sys = std::fs::read_to_string(&cfg_path).expect("read persisted desktop.toml");
    assert!(
        toml_sys.contains("language = \"system\""),
        "expected persisted system in desktop.toml, got:\n{toml_sys}"
    );
}

/// Verifies ACP model picker isolation:
/// - Switching to an ACP backend (e.g. Codex) hides the Native Gateway provider rail and NEVER
///   leaks static built-in catalog models (like stale `gpt-5-3-codex`) into the ACP picker.
/// - Populating live ACP `configOptions` auto-syncs the thread model to the adapter's `currentValue`
///   and lets the user pick exclusively among the real live ACP models.
#[gpui_kit::test]
fn ui_acp_model_picker_shows_only_live_acp_models_never_static_catalog(cx: &mut TestAppContext) {
    use qioqio_desktop::state::{AcpConfigChoice, AcpDynamicConfigOption};

    let ui = UiDriver::launch_empty_thread(cx);

    // Switch empty thread to Codex ACP
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpCodex");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpCodex
    );

    // Before live ACP probe finishes: NO Native provider rail & NO static built-in catalog rows
    ui.open_model_picker(cx);
    ui.assert_absent(cx, "mdl-rail-openai");
    ui.assert_absent(cx, "pop-cat-mdl-0");
    ui.assert_visible(cx, "mdl-acp-refresh");
    ui.assert_visible(cx, "mdl-acp-empty-retry");

    // Feed live Codex ACP `session/new` models -> thread auto-syncs to `currentValue` (`gpt-6-luna`)
    ui.store_update(cx, |s| {
        s.record_acp_capabilities(
            "acp:codex",
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some("gpt-6-luna".to_owned()),
                choices: vec![
                    AcpConfigChoice {
                        value: "gpt-6.2-sol".to_owned(),
                        label: "6.2 Sol".to_owned(),
                        group: None,
                        description: Some("Fast coding model".to_owned()),
                    },
                    AcpConfigChoice {
                        value: "gpt-6-luna".to_owned(),
                        label: "6 Luna".to_owned(),
                        group: None,
                        description: Some("Fast affordable model".to_owned()),
                    },
                ],
            }],
        );
    });
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "gpt-6-luna"
    );

    // Only live ACP models are rendered; static catalog remains absent
    ui.assert_visible(cx, "pop-acp-mdl-0");
    ui.assert_visible(cx, "pop-acp-mdl-1");
    ui.assert_absent(cx, "pop-cat-mdl-0");

    // Clicking first live ACP model selects `gpt-6.2-sol`
    ui.click(cx, "pop-acp-mdl-0");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "gpt-6.2-sol"
    );
    ui.close_model_picker(cx);
}

/// Verifies Phase 2 hybrid Markdown rendering & Empty Hero quick mock chips:
/// - Mixed prose + Tree-sitter Rust code block + hairline GFM table renders `copy-code-*`
///   and clicking `copy-code-*` copies snippet and triggers toast
/// - Empty Hero hides mock chips by default, and reveals `empty-chip-*` chips once `dev_mock_mode` is active
#[gpui_kit::test]
fn ui_hybrid_markdown_treesitter_code_copy_and_empty_hero_chips(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Empty Hero: default starter visible, mock chips hidden unless dev_mock_mode
    ui.assert_visible(cx, "empty-starter-0");
    ui.assert_absent(cx, "empty-chip-ActiveStreamingTurn");

    ui.store_update(cx, |s| s.dev_mock_mode = true);
    ui.assert_visible(cx, "empty-chip-ActiveStreamingTurn");

    // 2. Seed assistant reply with prose + Rust fenced code block + GFM table
    let md = "Summary paragraph.\n\n```rust\nfn answer() -> usize { 42 }\n```\n\n| Key | Val |\n| --- | --- |\n| ok | yes |";
    let (_u, turn_id) = ui.seed_completed_turn(cx, "Show Rust snippet", md);

    let code_copy_id = ElementId::Name(format!("copy-code-{turn_id}-1").into());
    ui.assert_visible(cx, code_copy_id.clone());
    ui.click(cx, code_copy_id);
    let expected_toast = match ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale) {
        qioqio_desktop::i18n::Locale::ZhCn => "已复制代码",
        qioqio_desktop::i18n::Locale::EnUs => "Copied code",
    };
    assert!(
        ui.store_read(cx, |s| s.toasts.iter().any(|t| t.title.contains(expected_toast))),
        "clicking copy-code button must push localized info toast ({expected_toast})"
    );

    // Selectable code body (`code-sel-wrap-*`): Ctrl/Cmd+A -> Ctrl/Cmd+C copies clean code without line numbers
    let code_sel_wrap = ElementId::Name(format!("code-sel-wrap-{turn_id}-1").into());
    ui.assert_visible(cx, code_sel_wrap.clone());
    ui.click(cx, code_sel_wrap);
    let (sel_all_key, copy_key) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-c")
    } else {
        ("ctrl-a", "ctrl-c")
    };
    ui.press(cx, sel_all_key);
    ui.press(cx, copy_key);
    let copied_sel = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert_eq!(
        copied_sel.trim(),
        "fn answer() -> usize { 42 }",
        "selecting code body must copy raw code without line numbers, got: {copied_sel:?}"
    );

    // 3. Long code line soft-wraps within the card container instead of overflowing horizontally
    let long_line = "pub async fn dispatch_turn(&mut self, turn: TurnInput, budget_tokens: usize, checkpoint_ref: Option<&str>) -> anyhow::Result<TurnOutput> { self.run_agent_loop_with_full_telemetry(turn, budget_tokens, checkpoint_ref).await }";
    let long_md = format!("```rust\n{long_line}\n```\n");
    let (_u2, long_turn_id) = ui.seed_completed_turn(cx, "Show long line", &long_md);
    let long_scroll_id = ElementId::Name(format!("code-scroll-{long_turn_id}-0").into());
    let long_wrap_id = ElementId::Name(format!("code-sel-wrap-{long_turn_id}-0").into());
    ui.assert_visible(cx, long_scroll_id.clone());
    ui.assert_visible(cx, long_wrap_id.clone());
    let scroll_bounds = ui.bounds(cx, long_scroll_id);
    let wrap_bounds = ui.bounds(cx, long_wrap_id);
    assert!(
        wrap_bounds.right() <= scroll_bounds.right() + gpui_kit::px(1.0),
        "long code line must wrap inside card bounds: wrap={wrap_bounds:?}, scroll={scroll_bounds:?}"
    );
    assert!(
        wrap_bounds.size.height > gpui_kit::px(36.0),
        "single long line should wrap across multiple visual rows, got height={:?}",
        wrap_bounds.size.height
    );

    // GFM table renders via selectable `TextView::markdown` with `copy-table-btn` action
    ui.assert_visible(cx, "copy-table-btn");
    ui.click(cx, "copy-table-btn");
    let copied_table = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert!(
        copied_table.contains("| Key | Val |") && copied_table.contains("| ok | yes |"),
        "expected Markdown table in clipboard, got: {copied_table:?}"
    );
}

/// Verifies Phase 4 Orca File Tree drawer (`RightDockTab::Files`):
/// - Opening via `hdr-toggle-files` renders Name/Content switcher, search bar, and directory/file rows
/// - Selecting a file opens the Tree-sitter preview card and `@ Mention` inserts `@<path>` + ContextChip
#[gpui_kit::test]
fn ui_orca_file_tree_drawer_filter_and_mention(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ContextChipKind;
    use qioqio_desktop::state::FileTreeSearchMode;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.workspace_files = vec![
            "Cargo.toml".to_owned(),
            "README.md".to_owned(),
            "src/main.rs".to_owned(),
        ];
    });

    ui.click(cx, "hdr-toggle-files");
    ui.assert_visible(cx, "file-tree-panel");
    ui.assert_visible(cx, "ft-mode-name");
    ui.assert_visible(cx, "ft-mode-content");

    ui.click(cx, "ft-mode-content");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_search_mode),
        FileTreeSearchMode::Content
    );
    ui.click(cx, "ft-mode-name");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_search_mode),
        FileTreeSearchMode::Name
    );

    // Click first visible file row (`Cargo.toml`) -> opens syntax-highlighted preview card
    ui.assert_visible(cx, "ft-file-0");
    ui.click(cx, "ft-file-0");
    ui.assert_visible(cx, "ft-preview-card");
    ui.assert_visible(cx, "ft-mention-file");

    // Click `@ Mention` -> inserts `@Cargo.toml` into composer & appends ContextChip
    ui.click(cx, "ft-mention-file");
    let text = ui.composer_text(cx);
    assert!(
        text.contains("@Cargo.toml"),
        "expected composer text to contain @Cargo.toml, got {text:?}"
    );
    assert!(
        ui.store_read(cx, |s| s
            .composer_chips
            .iter()
            .any(|c| c.kind == ContextChipKind::File && c.detail == "Cargo.toml")),
        "expected ContextChipKind::File for Cargo.toml in composer_chips"
    );
}

/// Verifies Phase 4 Codex-style Diff empty state & unlocked Dev Panel:
/// - Clean empty diffs display `diff-empty-state` centered card
/// - Opening Dev drawer via `sb-status-dev` exposes all 10 presets immediately without QIOQIO_DEV_MOCK
/// - Toggling `dev-mock-chips-toggle` toggles `store.dev_mock_mode`
#[gpui_kit::test]
fn ui_diff_panel_empty_state_and_dev_mock_toggle(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    ui.click(cx, "hdr-diff-toggle");
    ui.assert_visible(cx, "diff-branch-btn");
    ui.assert_visible(cx, "diff-filter-row");
    ui.assert_visible(cx, "diff-empty-state");

    ui.assert_absent(cx, "sb-status-dev");
    ui.store_update(cx, |s| s.set_show_developer_tools(true));
    ui.click(cx, "sb-status-dev");
    ui.assert_visible(cx, "dev-load-mock-showcase");
    ui.assert_visible(cx, "dev-reset-clean");
    ui.assert_visible(cx, "dev-preset-IdleWorkspace");
    assert!(ui.exists(cx, "dev-preset-MultiFileDiffAndCheckpoints"));
    ui.assert_visible(cx, "dev-mock-chips-toggle");

    let before = ui.store_read(cx, |s| s.dev_mock_mode);
    ui.click(cx, "dev-mock-chips-toggle");
    let after = ui.store_read(cx, |s| s.dev_mock_mode);
    assert_ne!(before, after, "dev-mock-chips-toggle must flip dev_mock_mode");
}

/// Verifies Phase 4 Integrations ACP live model count badge, Settings 3-card Theme selector, and EN/ZH parity:
/// - Feeding ACP `session/new` models displays `int-acp-models-AcpCodex` and `int-acp-reprobe-AcpCodex`
/// - Switching EN<->ZH keeps Settings 3 theme cards visible and non-overflowing
#[gpui_kit::test]
fn ui_acp_integration_cards_show_live_model_count_and_bilingual_parity(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ThemePreference;
    use qioqio_desktop::i18n::Locale;
    use qioqio_desktop::state::{AcpConfigChoice, AcpDynamicConfigOption};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.record_acp_capabilities(
            "acp:codex",
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some("gpt-6-luna".to_owned()),
                choices: vec![
                    AcpConfigChoice {
                        value: "gpt-6.2-sol".to_owned(),
                        label: "6.2 Sol".to_owned(),
                        group: None,
                        description: None,
                    },
                    AcpConfigChoice {
                        value: "gpt-6-luna".to_owned(),
                        label: "6 Luna".to_owned(),
                        group: None,
                        description: None,
                    },
                ],
            }],
        );
    });

    ui.navigate_rail(cx, PrimaryMode::Integrations);
    ui.assert_visible(cx, "int-acp-models-AcpCodex");
    ui.assert_visible(cx, "int-acp-reprobe-AcpCodex");

    // Toggle locale via global bottom status bar & inspect Settings 3-family Theme grid + QioQio variants
    ui.click(cx, "sb-status-lang");
    let loc1 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.assert_visible(cx, "set-theme-light");
    ui.assert_visible(cx, "set-theme-night");
    ui.assert_visible(cx, "set-theme-qioqio");
    ui.assert_visible(cx, "set-theme-variant-cream");
    ui.assert_visible(cx, "set-theme-variant-midnight");
    ui.assert_visible(cx, "set-theme-variant-system");

    ui.click(cx, "set-theme-variant-midnight");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioMidnight
    );
    ui.click(cx, "set-theme-light");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Light
    );
    ui.assert_absent(cx, "set-theme-variant-cream");
    ui.click(cx, "set-theme-qioqio");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioCream
    );
    ui.click(cx, "set-theme-variant-midnight");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioMidnight
    );
    ui.click(cx, "set-theme-variant-cream");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioCream
    );
    ui.click(cx, "sb-status-lang");
    let loc2 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(loc1, loc2, "sb-status-lang must toggle EN<->ZH cleanly");
    assert!(matches!(loc2, Locale::EnUs | Locale::ZhCn));
}

/// Verifies the beautified floating Toast stack:
/// - Renders Info, Success, Warning, and Error cards cleanly with copy & dismiss buttons
/// - Renders Clear All pill when >= 2 toasts exist
/// - Copy action executes cleanly, single dismiss removes 1 toast, Clear All clears remaining stack
#[gpui_kit::test]
fn ui_toast_beautified_stack_dismiss_copy_and_clear_all(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ToastLevel;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.clear_toasts();
        s.push_toast(
            ToastLevel::Info,
            "Indexing workspace symbols",
            Some("Scanned 11 crates under crates/".to_owned()),
        );
        s.push_toast(
            ToastLevel::Success,
            "Saved desktop.toml",
            Some("/home/hunter/.qioqio/desktop/desktop.toml".to_owned()),
        );
        s.push_toast(
            ToastLevel::Warning,
            "Rate limit approaching",
            Some("84% quota used in current window".to_owned()),
        );
        s.push_toast(
            ToastLevel::Error,
            "Provider request failed",
            Some("HTTP 401 Unauthorized from configured upstream".to_owned()),
        );
    });

    let ids: Vec<String> = ui.store_read(cx, |s| s.toasts.iter().map(|t| t.id.clone()).collect());
    assert_eq!(ids.len(), 4);
    ui.assert_visible(cx, "toast-stack");
    ui.assert_visible(cx, "toast-clear-all");
    ui.assert_visible(cx, "toast-overflow-badge");
    // Bounded stack renders MAX_VISIBLE_TOASTS=2 prioritizing Error (ids[3]) + newest non-error (ids[2])
    for id in [&ids[2], &ids[3]] {
        ui.assert_visible(cx, ElementId::Name(format!("toast-{id}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("toast-copy-{id}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("toast-x-{id}").into()));
    }
    ui.assert_absent(cx, ElementId::Name(format!("toast-{}", ids[0]).into()));
    ui.assert_absent(cx, ElementId::Name(format!("toast-{}", ids[1]).into()));

    // Copy detail does not error or dismiss toast
    ui.click(cx, ElementId::Name(format!("toast-copy-{}", ids[2]).into()));
    assert_eq!(ui.store_read(cx, |s| s.toasts.len()), 4);

    // Dismiss visible Warning toast -> queued Success toast (ids[1]) surfaces cleanly; Error stays visible
    ui.click(cx, ElementId::Name(format!("toast-x-{}", ids[2]).into()));
    assert_eq!(ui.store_read(cx, |s| s.toasts.len()), 3);
    ui.assert_absent(cx, ElementId::Name(format!("toast-{}", ids[2]).into()));
    ui.assert_visible(cx, ElementId::Name(format!("toast-{}", ids[1]).into()));
    ui.assert_visible(cx, ElementId::Name(format!("toast-{}", ids[3]).into()));
    ui.assert_visible(cx, "toast-clear-all");

    // Clear all -> stack disappears cleanly
    ui.click(cx, "toast-clear-all");
    assert!(ui.store_read(cx, |s| s.toasts.is_empty()));
    ui.assert_absent(cx, "toast-stack");
}

/// Verifies that Native mode NEVER exposes unconfigured static `catalog_models()` unless
/// Developer Mode is active, hides unconfigured provider rail icons, offers an empty-state CTA to
/// Providers, and clearly highlights static mock entries + active pill badge in Developer Mode.
#[gpui_kit::test]
fn ui_model_picker_hides_static_catalog_by_default_and_highlights_mock_in_dev_mode(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Default normal mode, zero configured providers: no static catalog, no rail, shows CTA
    ui.open_model_picker(cx);
    ui.assert_absent(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "pop-mock-mdl-0");
    ui.assert_absent(cx, "mdl-mock-section-header");
    ui.assert_absent(cx, "mdl-rail-gemini");
    ui.assert_absent(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "mdl-rail-all");
    ui.assert_visible(cx, "mdl-rail-favorites");
    ui.assert_visible(cx, "mdl-empty-open-providers");
    ui.click(cx, "mdl-empty-open-providers");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.resources_tab)),
        (PrimaryMode::Resources, ResourcesTab::Providers)
    );
    // Page Back returns to active Workspace and reopens Model Picker automatically
    ui.assert_visible(cx, "hdr-page-back");
    ui.click(cx, "hdr-page-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    ui.assert_visible(cx, "cmp-model-panel");
    ui.close_model_picker(cx);

    // 2. Normal mode with Anthropic configured (key_stored=true) + unkeyed Gemini provider & catalog entry
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Workspace;
        s.live_providers.push(GatewayProviderSummary {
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
            discovered_models: Some(vec!["claude-sonnet-4-5".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
        s.live_providers.push(GatewayProviderSummary {
            id: "google".to_owned(),
            name: "Google Gemini".to_owned(),
            base_url: "https://generativelanguage.googleapis.com".to_owned(),
            protocol: "gemini".to_owned(),
            key_stored: false,
            local: Some(false),
            enabled: true,
            health: "unknown".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["gemini-2.5-pro".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
        s.live_model_catalog.push(qioqio_contract::api::Model {
            id: "gemini-2.5-pro".to_owned(),
            label: "Gemini 2.5 Pro".to_owned(),
            alias: None,
            context: "1M".to_owned(),
            providers: vec!["google".to_owned()],
            enabled: true,
            api_family: None,
            default_route: None,
            provider_entries: None,
        });
    });
    ui.open_model_picker(cx);
    ui.assert_visible(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "mdl-rail-gemini");
    ui.assert_absent(cx, "pop-mock-mdl-0");
    ui.assert_absent(cx, "mdl-mock-section-header");

    // 3. Developer Mode enabled: reveals static mock section + highlighted mock rows + Gemini rail filter
    ui.store_update(cx, |s| {
        s.dev_mock_mode = true;
    });
    ui.assert_visible(cx, "mdl-mock-section-header");
    ui.assert_visible(cx, "pop-mock-mdl-0");
    ui.assert_visible(cx, "mdl-rail-gemini");
    ui.click(cx, "mdl-rail-gemini");
    ui.click(cx, "pop-mock-mdl-0");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "gemini-3-1-pro"
    );
    ui.close_model_picker(cx);
    ui.assert_visible(cx, "cmp-model-mock-badge");

    // 4. Turn Developer Mode back off: mock section disappears and stale gemini filter recovers
    ui.store_update(cx, |s| {
        s.dev_mock_mode = false;
        s.config.show_developer_tools = false;
    });
    ui.assert_absent(cx, "cmp-model-mock-badge");
    ui.open_model_picker(cx);
    ui.assert_absent(cx, "mdl-mock-section-header");
    ui.assert_absent(cx, "pop-mock-mdl-0");
    ui.assert_absent(cx, "mdl-rail-gemini");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.close_model_picker(cx);
}

/// Verifies keyboard Up/Down prompt history cycling in the Composer and Escape/Enter shortcuts
/// on the `Confirm Undo` dialog (including multi-line cursor awareness and attachment restoration).
#[gpui_kit::test]
fn ui_composer_keyboard_up_down_history_and_undo_enter_escape(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ContextChipKind;

    let ui = UiDriver::launch_empty_thread(cx);
    let (_u1, _t1) = ui.seed_completed_turn(cx, "First sent prompt", "First reply");
    ui.store_update(cx, |s| {
        s.add_composer_chip(ContextChipKind::File, "main.rs", "src/main.rs");
    });
    let (u2, _t2) = ui.seed_completed_turn(cx, "Second sent prompt", "Second reply");

    // 1. Up/Down arrow cycling preserves unsent draft and clamps at oldest/newest
    ui.set_composer_text(cx, "Draft in progress");
    ui.focus_composer(cx);
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "Second sent prompt");
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "First sent prompt");
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "First sent prompt");

    ui.press(cx, "down");
    assert_eq!(ui.composer_text(cx), "Second sent prompt");
    ui.press(cx, "down");
    assert_eq!(ui.composer_text(cx), "Draft in progress");

    // 2. Multi-line cursor awareness: Up from line 1 moves cursor to line 0 first without replacing text;
    //    Up again on line 0 recalls latest sent prompt
    ui.store_update(
        cx,
        qioqio_desktop::state::DesktopStore::reset_prompt_history_navigation,
    );
    ui.set_composer_text(cx, "Line A\nLine B");
    ui.set_composer_cursor(cx, 1, 3);
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "Line A\nLine B");
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "Second sent prompt");

    // 3. Escape cancels Confirm Undo modal; Enter confirms it and restores text + attachment
    let revert_id = ElementId::Name(format!("usr-revert-btn-{u2}").into());
    ui.click(cx, revert_id.clone());
    ui.assert_visible(cx, "undo-confirm-modal");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "undo-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 4);

    ui.click(cx, revert_id);
    ui.assert_visible(cx, "undo-confirm-modal");
    ui.press(cx, "enter");
    ui.assert_absent(cx, "undo-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 2);
    assert_eq!(ui.composer_text(cx), "Second sent prompt");
    assert_eq!(
        ui.store_read(cx, |s| s
            .composer_chips
            .iter()
            .map(|c| c.label.clone())
            .collect::<Vec<_>>()),
        vec!["main.rs".to_owned()]
    );
}

/// Verifies redesigned session list rows:
/// - Shared `.tail` slot shows animated/static status dots for running/waiting/error threads
///   and relative timestamps (no dot) for ordinary Idle/Completed history threads
/// - Right-side Agent Runtime icon aligns vertically across rows and stays decoupled from `model_id`
/// - Long session titles truncate without overflowing row bounds
/// - Search filtering matches Agent Runtime names, and all 4 themes + both densities +
///   Workbench/Projects views + `App::reduce_motion(true)` render cleanly
#[gpui_kit::test]
fn ui_session_list_agent_icons_shared_tail_truncation_themes_and_reduced_motion(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{ThemePreference, UiDensity};

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    // Give one running thread an extra-long mixed CJK+ASCII title to test single-line truncation.
    ui.store_update(cx, |s| {
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == "th-daemon-ws") {
            t.title = "优化 GPUI 原生流式输出与超长标题单行截断对齐效果验证 Long Title Truncation Check 1234567890".to_owned();
        }
    });
    ui.render(cx);

    // 1. Running, waiting, error rows in Recent group use `wb-status-recent-*` and NOT `wb-age-*`
    for tid in ["th-daemon-ws", "th-hitl-guard", "th-t3-term", "th-acme-stripe"] {
        ui.assert_visible(cx, ElementId::Name(format!("wb-card-recent-{tid}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("wb-agent-recent-{tid}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("wb-status-recent-{tid}").into()));
        ui.assert_absent(cx, ElementId::Name(format!("wb-age-recent-{tid}").into()));
    }

    // 2. Pinned history rows (`th-merge-queue`, `th-desktop-ui`) use `wb-age-pinned-*` and NOT `wb-status-*`
    ui.assert_visible(cx, "wb-card-pinned-th-merge-queue");
    ui.assert_visible(cx, "wb-agent-pinned-th-merge-queue");
    ui.assert_visible(cx, "wb-age-pinned-th-merge-queue");
    ui.assert_absent(cx, "wb-status-pinned-th-merge-queue");

    // 3. Pinned and Recent groups are independently collapsible via `sb-pinned-toggle` / `sb-recent-toggle`
    ui.assert_visible(cx, "wb-card-pinned-th-desktop-ui");
    ui.assert_visible(cx, "wb-agent-pinned-th-desktop-ui");
    ui.assert_visible(cx, "wb-age-pinned-th-desktop-ui");
    ui.assert_absent(cx, "wb-status-pinned-th-desktop-ui");
    ui.click(cx, "sb-pinned-toggle");
    ui.assert_absent(cx, "wb-card-pinned-th-desktop-ui");
    ui.click(cx, "sb-pinned-toggle");
    ui.assert_visible(cx, "wb-card-pinned-th-desktop-ui");

    // 4. Verify right-side Agent icon alignment & long-title truncation containment
    let run_row = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    let run_agent = ui.bounds(cx, "wb-agent-recent-th-daemon-ws");
    let run_status = ui.bounds(cx, "wb-status-recent-th-daemon-ws");
    let _idle_row = ui.bounds(cx, "wb-card-pinned-th-merge-queue");
    let idle_agent = ui.bounds(cx, "wb-agent-pinned-th-merge-queue");
    let idle_age = ui.bounds(cx, "wb-age-pinned-th-merge-queue");

    assert!(f32::from(run_row.size.height) >= 36.0 && f32::from(run_row.size.height) <= 48.0);
    assert!(f32::from(run_agent.left()) > f32::from(run_row.left()));
    assert!(f32::from(run_agent.right()) <= f32::from(run_status.left()) + 2.0);
    assert!(f32::from(run_status.right()) <= f32::from(run_row.right()) + 1.0);
    assert!(f32::from(idle_agent.right()) <= f32::from(idle_age.left()) + 2.0);
    assert!(
        (f32::from(run_agent.origin.x) - f32::from(idle_agent.origin.x)).abs() <= 2.0,
        "agent icons should align vertically across running and idle rows"
    );

    // 5. Clicking a Codex-bound thread with historical `claude-sonnet-4-5` turn keeps Agent Runtime as Codex
    ui.store_update(cx, |s| {
        if let Some(items) = s.timelines.get_mut("th-acme-stripe") {
            items.push(TimelineItem::AssistantTurn {
                id: "hist-claude-turn".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::AcpCodex),
                thinking: None,
                work_log: vec![],
                work_log_collapsed: false,
                markdown: "Legitimate historical model reply".into(),
                is_streaming: false,
                duration_ms: 150,
                tokens_in: 10,
                tokens_out: 10,
                cached_tokens: 0,
                cost_usd: 0.0,
            });
        }
    });
    ui.click(cx, "wb-card-recent-th-acme-stripe");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-acme-stripe")
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpCodex
    );
    assert_eq!(
        ui.store_read(cx, |s| s.thread_agent_backend("th-acme-stripe")),
        AgentBackend::AcpCodex
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "gpt-5.3-codex"
    );

    // 6. Search filters by Agent Runtime name even if not in title
    ui.store_update(cx, |s| {
        s.sidebar_search_open = true;
        s.sidebar_search = "Antigravity".to_owned();
    });
    ui.render(cx);
    ui.assert_visible(cx, "wb-card-recent-th-hitl-guard");
    ui.assert_absent(cx, "wb-card-pinned-th-merge-queue");
    ui.store_update(cx, |s| {
        s.sidebar_search.clear();
        s.sidebar_search_open = false;
    });

    // 7. Project filter + all 4 themes + compact density + reduced motion
    let first_proj_id = ui.store_read(cx, |s| s.projects.first().unwrap().id.clone());
    ui.click(cx, "sb-project-filter");
    ui.click(
        cx,
        ElementId::Name(format!("sb-proj-opt-{first_proj_id}").into()),
    );
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_project_filter.clone()),
        Some(first_proj_id)
    );
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-all");
    assert_eq!(ui.store_read(cx, |s| s.sidebar_project_filter.clone()), None);

    cx.update(|cx| cx.set_reduce_motion(true));
    for theme in [
        ThemePreference::QioQioCream,
        ThemePreference::QioQioMidnight,
        ThemePreference::Light,
        ThemePreference::Dark,
    ] {
        ui.store_update(cx, |s| {
            s.config.theme_mode = theme;
            s.config.density = UiDensity::Compact;
        });
        ui.render(cx);
        let compact_row = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
        assert!(
            (f32::from(compact_row.size.height) - 38.0).abs() <= 4.0,
            "compact row height with project subtitle expected ~36-40px, got {:?}",
            compact_row.size.height
        );
        ui.assert_visible(cx, "wb-status-recent-th-daemon-ws");
    }
    cx.update(|cx| cx.set_reduce_motion(false));
}

/// Verifies Settings independent Code Theme switcher (`set-code-theme-btn`) and live theme selection,
/// plus unified `hdr-page-back` returning cleanly from Settings to the active workspace thread.
#[gpui_kit::test]
fn ui_settings_code_theme_switcher_and_page_back(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let initial_tid = ui.store_read(cx, |s| s.active_thread_id.clone());

    ui.click(cx, "rail-mode-Settings");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    ui.assert_visible(cx, "hdr-page-back");
    ui.scroll(cx, "set-language-row", -680.0);
    ui.assert_visible(cx, "set-code-theme-btn");

    ui.click(cx, "set-code-theme-btn");
    ui.assert_visible(cx, "set-code-theme-dracula");
    ui.click(cx, "set-code-theme-dracula");
    assert_eq!(
        ui.store_read(cx, |s| s.config.code_theme),
        CodeThemePreference::Dracula
    );

    ui.click(cx, "hdr-page-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), initial_tid);
}

/// Verifies the unified Control System geometry, alignment, context popover, font-scaled control sizing,
/// and SegmentedControl switches across Composer, Settings, File Tree, and Diff Panel.
#[gpui_kit::test]
fn ui_control_system_sizing_stepper_context_popover_and_segmented(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{DiffViewMode, ThemePreference};
    use qioqio_desktop::state::FileTreeSearchMode;

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        s.set_active_work_mode(WorkMode::Auto);
        s.set_context_usage_percent(72);
    });

    // 1. Composer toolbar controls align along the same vertical center without squishing
    for id in [
        "cmp-attach-btn",
        "cmp-backend-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-effort-btn",
        "cmp-ctx-ring-btn",
        "cmp-send-circle",
    ] {
        ui.assert_visible(cx, id);
    }
    for id in [
        "cmp-backend-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-effort-btn",
        "cmp-ctx-ring-btn",
        "cmp-send-circle",
    ] {
        ui.assert_horizontally_aligned(cx, "cmp-attach-btn", id, 4.0);
    }

    // 2. Context ring button must be square (no oval background pill) and open interactive Popover
    let ring_bounds = ui.bounds(cx, "cmp-ctx-ring-btn");
    let ring_w = f32::from(ring_bounds.size.width);
    let ring_h = f32::from(ring_bounds.size.height);
    assert!(
        (ring_w - ring_h).abs() <= 2.0,
        "cmp-ctx-ring-btn must be square, got {ring_w}x{ring_h}"
    );

    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.assert_visible(cx, "cmp-ctx-active-est");
    ui.assert_visible(cx, "cmp-ctx-limit-label");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");

    // 3. Segmented controls in File Tree and Diff Panel
    ui.click(cx, "hdr-toggle-files");
    ui.assert_visible(cx, "ft-mode-seg");
    ui.click(cx, "ft-mode-content");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_search_mode),
        FileTreeSearchMode::Content
    );
    ui.click(cx, "ft-mode-name");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_search_mode),
        FileTreeSearchMode::Name
    );

    ui.click(cx, "dock-tab-diff");
    ui.assert_visible(cx, "diff-mode-seg");
    ui.click(cx, "diff-mode-split");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_view_mode),
        DiffViewMode::Split
    );
    ui.click(cx, "diff-mode-unified");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_view_mode),
        DiffViewMode::Unified
    );

    // 4. Settings Brand Variant SegmentedControl + proportional control height scaling (14px -> 20px)
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.store_update(cx, |s| {
        s.settings_tab = SettingsTab::General;
        s.set_theme_mode(ThemePreference::QioQioCream);
        s.set_ui_font_size(14.0);
    });
    ui.assert_visible(cx, "set-theme-variant-seg");
    ui.click(cx, "set-theme-variant-midnight");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioMidnight
    );
    ui.click(cx, "set-theme-variant-cream");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioCream
    );

    let h_14 = f32::from(ui.bounds(cx, "set-lang-btn").size.height);
    ui.store_update(cx, |s| s.set_ui_font_size(20.0));
    let h_20 = f32::from(ui.bounds(cx, "set-lang-btn").size.height);
    assert!(
        h_20 > h_14,
        "set-lang-btn height must scale up from 14px ({h_14}) to 20px ({h_20})"
    );
}

/// Verifies Settings UI & Code font steppers (`+`/`-`/reset-to-default), TOML persistence,
/// and 20px sidebar thread row height expansion preventing subtitle clipping.
#[gpui_kit::test]
fn ui_settings_steppers_reset_and_20px_sidebar_scaling(cx: &mut TestAppContext) {
    use qioqio_desktop::infra::config::{
        CODE_FONT_SIZE_DEFAULT, DesktopConfig, UI_FONT_SIZE_DEFAULT,
    };

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        s.clear_toasts();
        s.set_ui_font_size(UI_FONT_SIZE_DEFAULT);
        s.set_code_font_size(CODE_FONT_SIZE_DEFAULT);
    });
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.scroll(cx, "set-language-row", -320.0);
    ui.assert_visible(cx, "set-font-inc");
    ui.assert_absent(cx, "set-font-reset");

    // Step UI font size up -> reset button appears -> click reset restores default 16.0px
    ui.click(cx, "set-font-inc");
    assert_eq!(ui.store_read(cx, |s| s.config.font_size_ui), 17.0);
    ui.assert_visible(cx, "set-font-reset");
    ui.click(cx, "set-font-reset");
    assert_eq!(
        ui.store_read(cx, |s| s.config.font_size_ui),
        UI_FONT_SIZE_DEFAULT
    );
    ui.assert_absent(cx, "set-font-reset");

    // Scroll down over Code & Markdown section -> step Code font size up -> verify persistence -> reset
    ui.scroll(cx, "set-font-stepper", -560.0);
    ui.assert_visible(cx, "set-code-size-inc");
    ui.assert_absent(cx, "set-code-size-reset");
    ui.click(cx, "set-code-size-inc");
    let stepped_code = ui.store_read(cx, |s| s.config.font_size_code);
    assert!(stepped_code > CODE_FONT_SIZE_DEFAULT);
    ui.assert_visible(cx, "set-code-size-reset");
    let cfg_path = ui.store_read(cx, |s| s.config_path.clone());
    let persisted = DesktopConfig::load_or_default(&cfg_path).expect("reload persisted config");
    assert_eq!(persisted.font_size_code, stepped_code);

    ui.click(cx, "set-code-size-reset");
    assert_eq!(
        ui.store_read(cx, |s| s.config.font_size_code),
        CODE_FONT_SIZE_DEFAULT
    );

    // At 20px UI font size, sidebar 2-line thread rows scale above 48px so subtitles never clip
    ui.store_update(cx, |s| s.set_ui_font_size(20.0));
    let row_20 = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    assert!(
        f32::from(row_20.size.height) > 48.0,
        "20px sidebar thread row must expand above 48px to avoid subtitle clipping, got {:?}",
        row_20.size.height
    );
}

/// Verifies truthful session-scoped context compaction capabilities:
/// - In-memory preview store (`use_in_memory_db = true`) reports `Unsupported` (`ctx-compact-unsupported`)
/// - Unpersisted Native session (`events.jsonl` missing) never runs fake local compaction
/// - `Escape` dismisses popover and preserves token counts cleanly
/// - ACP runtimes transition from `Unknown` (`ctx-compact-unknown`) before probe to
///   `Unsupported` (`ctx-compact-unsupported`) after capability discovery, with no fake compact button
#[gpui_kit::test]
fn ui_context_ring_honest_capabilities_and_escape_focus_restore(cx: &mut TestAppContext) {
    use qioqio_desktop::infra::service::AgentBackend;

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        s.clear_toasts();
        s.config.use_in_memory_db = true;
        s.set_context_usage_percent(72);
    });
    let before_tokens = ui.store_read(cx, |s| {
        s.active_thread().expect("thread").context_used_tokens
    });

    // In-memory preview store -> popover shows honest Unsupported state; Escape dismisses cleanly
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.assert_visible(cx, "ctx-compact-unsupported");
    ui.assert_absent(cx, "ctx-compact-btn");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");
    let after_tokens = ui.store_read(cx, |s| {
        s.active_thread().expect("thread").context_used_tokens
    });
    assert_eq!(after_tokens, before_tokens);

    // Live-eligible Native thread without persisted `events.jsonl` -> if harness binary is present,
    // compaction is Supported in principle but explicitly blocked (not silently faked).
    ui.store_update(cx, |s| {
        s.config.use_in_memory_db = false;
    });
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    let cap = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_compaction_capability);
    assert!(
        !cap.can_run_now,
        "thread without persisted events.jsonl must never advertise runnable compaction"
    );
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");

    // Unprobed ACP backend -> popover shows honest Unknown state without fake compact button
    ui.store_update(cx, |s| {
        s.active_agent_backend = AgentBackend::AcpClaudeCode;
        s.set_context_usage_percent(50);
    });
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.assert_absent(cx, "ctx-compact-btn");
    ui.assert_visible(cx, "ctx-compact-unknown");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");

    // Failed ACP probe -> popover shows honest ProbeFailed state distinct from Unsupported/Unknown
    ui.store_update(cx, |s| {
        s.acp_probe_errors.insert(
            AgentBackend::AcpClaudeCode,
            "ACP initialize timed out".to_owned(),
        );
    });
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.assert_absent(cx, "ctx-compact-btn");
    ui.assert_visible(cx, "ctx-compact-probe-failed");
    ui.assert_absent(cx, "ctx-compact-unsupported");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");

    // Probed ACP backend -> popover transitions from ProbeFailed/Unknown to honest Unsupported state
    ui.store_update(cx, |s| {
        s.acp_probe_errors.remove(&AgentBackend::AcpClaudeCode);
        s.acp_config_options.insert(AgentBackend::AcpClaudeCode, Vec::new());
    });
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.assert_absent(cx, "ctx-compact-btn");
    ui.assert_visible(cx, "ctx-compact-unsupported");
}

/// Verifies compact `1024×680` viewport at `20px` UI font size in both English and Chinese
/// wraps/fits Composer toolbar buttons so `cmp-ctx-ring-btn` and `cmp-send-circle` never clip.
#[gpui_kit::test]
fn ui_compact_1024x680_20px_composer_bounds_en_and_zh(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    for lang in [LanguagePreference::EnUs, LanguagePreference::ZhCn] {
        ui.store_update(cx, |s| {
            s.apply_preset(PresetId::IdleWorkspace);
            s.clear_toasts();
            s.set_ui_font_size(20.0);
            s.set_language(lang);
        });
        let card = ui.bounds(cx, "cmp-card");
        let ring = ui.bounds(cx, "cmp-ctx-ring-btn");
        let send = ui.bounds(cx, "cmp-send-circle");

        let card_left = f32::from(card.origin.x);
        let card_right = card_left + f32::from(card.size.width);
        let ring_left = f32::from(ring.origin.x);
        let ring_right = ring_left + f32::from(ring.size.width);
        let send_left = f32::from(send.origin.x);
        let send_right = send_left + f32::from(send.size.width);

        assert!(
            ring_left >= card_left - 1.0 && ring_right <= card_right + 1.0 && ring_right <= 1024.0,
            "{lang:?}: cmp-ctx-ring-btn [{ring_left}..{ring_right}] overflowed cmp-card [{card_left}..{card_right}]"
        );
        assert!(
            send_left >= card_left - 1.0 && send_right <= card_right + 1.0 && send_right <= 1024.0,
            "{lang:?}: cmp-send-circle [{send_left}..{send_right}] overflowed cmp-card [{card_left}..{card_right}]"
        );
    }
}

/// Verifies Code & UI font reset tooltips derive dynamically from the default constants
/// (`13.5 px` and `16 px`) and reset buttons restore exact defaults.
#[gpui_kit::test]
fn ui_code_font_reset_tooltip_matches_default_13_5(cx: &mut TestAppContext) {
    assert_eq!(
        format_font_reset_tooltip(Locale::EnUs, CODE_FONT_SIZE_DEFAULT),
        "Reset to default (13.5 px)"
    );
    assert_eq!(
        format_font_reset_tooltip(Locale::ZhCn, CODE_FONT_SIZE_DEFAULT),
        "恢复默认 (13.5 px)"
    );
    assert_eq!(
        format_font_reset_tooltip(Locale::EnUs, UI_FONT_SIZE_DEFAULT),
        "Reset to default (16 px)"
    );
    assert_eq!(
        format_font_reset_tooltip(Locale::ZhCn, UI_FONT_SIZE_DEFAULT),
        "恢复默认 (16 px)"
    );

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.scroll(cx, "set-code-theme-btn", -420.0);
    ui.click(cx, "set-code-size-inc");
    ui.assert_visible(cx, "set-code-size-reset");
    ui.click(cx, "set-code-size-reset");
    assert!(
        (ui.store_read(cx, |s| s.config.font_size_code) - CODE_FONT_SIZE_DEFAULT).abs() < 0.01
    );
}

/// Verifies mode-aware Toast placement:
/// - In `Workspace` (even with `right_dock_open = true`), `toast-stack` sits top-center of the
///   chat pane: clear of `title-bar`, clear of right-dock header tabs, and strictly above `cmp-card`.
/// - In `Settings`, `toast-stack` anchors bottom-right completely clear of top subtabs & header.
#[gpui_kit::test]
fn ui_toast_placement_non_occlusion_workspace_and_settings(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.clear_toasts();
        s.push_toast(
            ToastLevel::Info,
            "Workspace notice",
            Some("Check toast position".to_owned()),
        );
    });
    let ws_toast = ui.bounds(cx, "toast-stack");
    let card = ui.bounds(cx, "cmp-card");
    let title_bar = ui.bounds(cx, "title-bar");
    let dock_files_tab = ui.bounds(cx, "dock-tab-files");
    let ws_toast_top = f32::from(ws_toast.origin.y);
    let ws_toast_bottom = ws_toast_top + f32::from(ws_toast.size.height);
    let ws_toast_right = f32::from(ws_toast.origin.x) + f32::from(ws_toast.size.width);
    let card_top = f32::from(card.origin.y);
    let title_bar_bottom = f32::from(title_bar.origin.y) + f32::from(title_bar.size.height);
    let dock_files_tab_left = f32::from(dock_files_tab.origin.x);
    assert!(
        ws_toast_bottom <= card_top + 1.0,
        "workspace toast bottom ({ws_toast_bottom}) must not overlap cmp-card top ({card_top})"
    );
    assert!(
        ws_toast_top >= title_bar_bottom,
        "workspace toast top ({ws_toast_top}) must sit below title-bar bottom ({title_bar_bottom})"
    );
    assert!(
        ws_toast_right <= dock_files_tab_left + 1.0,
        "workspace toast right ({ws_toast_right}) must stay left of right-dock tabs ({dock_files_tab_left})"
    );

    ui.navigate_rail(cx, PrimaryMode::Settings);
    let set_toast = ui.bounds(cx, "toast-stack");
    let set_seg = ui.bounds(cx, "set-theme-variant-seg");
    let seg_bottom = f32::from(set_seg.origin.y) + f32::from(set_seg.size.height);
    let set_toast_top = f32::from(set_toast.origin.y);
    assert!(
        set_toast_top > seg_bottom && set_toast_top > 400.0,
        "settings toast top ({set_toast_top}) must sit cleanly below top subtabs/controls (seg_bottom={seg_bottom})"
    );
}

/// Regression: 4 long multi-line toasts in compact `1024×680` Workspace at `20px` font must stay
/// strictly above `cmp-card` (never overlapping Stop / Model / Send) and below `title-bar` while
/// keeping Error visible.
#[gpui_kit::test]
fn ui_four_long_toasts_1024x680_20px_never_overlap_composer_and_keep_errors_visible(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.set_ui_font_size(20.0);
        s.clear_toasts();
        let long_detail = "Detailed operational notice explaining workspace indexing, session synchronization, checkpoint verification, and token accounting across active providers without overflowing the layout.".to_owned();
        s.push_toast(ToastLevel::Error, "Critical provider authentication error", Some(long_detail.clone()));
        s.push_toast(ToastLevel::Info, "Workspace symbols refreshed", Some(long_detail.clone()));
        s.push_toast(ToastLevel::Success, "Configuration persisted safely", Some(long_detail.clone()));
        s.push_toast(ToastLevel::Warning, "Upstream rate limit warning", Some(long_detail));
    });

    let err_id = ui.store_read(cx, |s| s.toasts[0].id.clone());
    ui.assert_visible(cx, "toast-stack");
    ui.assert_visible(cx, "toast-overflow-badge");
    ui.assert_visible(cx, ElementId::Name(format!("toast-{err_id}").into()));

    let toast_bounds = ui.bounds(cx, "toast-stack");
    let card_bounds = ui.bounds(cx, "cmp-card");
    let title_bar = ui.bounds(cx, "title-bar");
    let toast_top = f32::from(toast_bounds.origin.y);
    let toast_bottom = toast_top + f32::from(toast_bounds.size.height);
    let card_top = f32::from(card_bounds.origin.y);
    let title_bar_bottom = f32::from(title_bar.origin.y) + f32::from(title_bar.size.height);
    assert!(
        toast_bottom <= card_top + 1.0,
        "4 long toasts at 1024x680/20px must not overlap cmp-card: toast_bottom={toast_bottom}, card_top={card_top}"
    );
    assert!(
        toast_top >= title_bar_bottom,
        "4 long toasts at 1024x680/20px must sit below title bar: toast_top={toast_top}, title_bar_bottom={title_bar_bottom}"
    );
}

/// Regression: on Linux client-side decorated windows (`WindowDecorations::Client`, which adds
/// 20px `WindowBorder` shadow + 1px border per side), `TitleBar` window controls (`minimize`,
/// `maximize`, `close`) must stay completely inside `title-bar` (never clipped off the right edge)
/// across both default (`1440×900`) and narrow (`1024×680`) viewports, long thread titles,
/// `Settings` mode, and sidebar open/closed states — and `danger_foreground` must contrast strongly
/// against `danger` / `danger_active` across all 4 themes so the hovered `×` icon stays visible.
#[gpui_kit::test]
fn ui_client_decorated_titlebar_close_button_visible_and_high_contrast(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme as _;
    use qioqio_desktop::domain::ResolvedTheme;
    use qioqio_desktop::theme::apply_t3_theme_resolved;

    // 1. Verify Close button hover/active foreground contrast across all 4 themes
    for resolved in [
        ResolvedTheme::Light,
        ResolvedTheme::Night,
        ResolvedTheme::QioQioCream,
        ResolvedTheme::QioQioMidnight,
    ] {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_t3_theme_resolved(resolved, cx);
            let theme = cx.theme();
            let fg_l = theme.danger_foreground.l;
            let bg_l = theme.danger.l;
            let act_l = theme.danger_active.l;
            assert!(
                (fg_l - bg_l).abs() >= 0.35,
                "{resolved:?}: danger_foreground (l={fg_l:.2}) must contrast with danger (l={bg_l:.2})"
            );
            assert!(
                (fg_l - act_l).abs() >= 0.30,
                "{resolved:?}: danger_foreground (l={fg_l:.2}) must contrast with danger_active (l={act_l:.2})"
            );
        });
    }

    // 2. Verify Linux CSD TitleBar geometry keeps minimize/maximize/close strictly inside title-bar
    #[cfg(target_os = "linux")]
    for (vw, vh) in [(1440.0, 900.0), (1024.0, 680.0)] {
        let ui = UiDriver::launch_with_size(cx, size(px(vw), px(vh)));
        cx.simulate_window_decorations_change(
            ui.handle.into(),
            gpui_kit::Decorations::Client {
                tiling: gpui_kit::Tiling::default(),
            },
        );
        ui.store_update(cx, |s| {
            s.apply_preset(PresetId::IdleWorkspace);
            s.clear_toasts();
            s.sidebar_open = true;
            if let Some(th) = s.active_thread_mut() {
                th.title = "Very long engineering thread title verifying client-side decorated Linux title bar flex truncation never clips the close button off-screen".to_owned();
            }
        });

        for (mode, sidebar_open) in [
            (PrimaryMode::Workspace, true),
            (PrimaryMode::Settings, true),
            (PrimaryMode::Workspace, false),
        ] {
            ui.store_update(cx, |s| {
                s.primary_mode = mode;
                s.sidebar_open = sidebar_open;
            });

            let bar = ui.bounds(cx, "title-bar");
            let min_btn = ui.bounds(cx, "minimize");
            let max_btn = ui.bounds(cx, "maximize");
            let close_btn = ui.bounds(cx, "close");

            let bar_right = f32::from(bar.origin.x) + f32::from(bar.size.width);
            let min_left = f32::from(min_btn.origin.x);
            let max_left = f32::from(max_btn.origin.x);
            let close_left = f32::from(close_btn.origin.x);
            let close_w = f32::from(close_btn.size.width);
            let close_right = close_left + close_w;

            assert!(
                close_w >= 30.0,
                "{vw}x{vh} {mode:?} sb={sidebar_open}: close button width too small ({close_w})"
            );
            assert!(
                min_left < max_left && max_left < close_left,
                "{vw}x{vh} {mode:?} sb={sidebar_open}: expected min({min_left}) < max({max_left}) < close({close_left})"
            );
            assert!(
                close_right <= bar_right + 0.5,
                "{vw}x{vh} {mode:?} sb={sidebar_open}: close button right ({close_right}) clipped past title-bar right ({bar_right})"
            );
            if mode == PrimaryMode::Workspace {
                let term = ui.bounds(cx, "hdr-term");
                let term_right = f32::from(term.origin.x) + f32::from(term.size.width);
                assert!(
                    term_right <= min_left + 0.5,
                    "{vw}x{vh} sb={sidebar_open}: hdr-term right ({term_right}) overlapped minimize left ({min_left})"
                );
                let right_dock_btn = ui.bounds(cx, "hdr-toggle-right-dock");
                let right_dock_right =
                    f32::from(right_dock_btn.origin.x) + f32::from(right_dock_btn.size.width);
                assert!(
                    right_dock_right <= min_left + 0.5,
                    "{vw}x{vh} sb={sidebar_open}: hdr-toggle-right-dock right ({right_dock_right}) overlapped minimize left ({min_left})"
                );
            }
        }
    }

    // 3. Exhaustive dynamic resize matrix: startup 1024 -> widen 1280/1440/1600/1920/2560/3440 ->
    //    maximize -> restore across all 4 PrimaryModes, fractional scale factors, and sidebar toggle,
    //    verifying sidebar stays fixed at ~264px and all 3 controls never clip or stretch.
    #[cfg(target_os = "linux")]
    for mode in [
        PrimaryMode::Workspace,
        PrimaryMode::Settings,
        PrimaryMode::Resources,
        PrimaryMode::Integrations,
    ] {
        let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
        cx.simulate_window_decorations_change(
            ui.handle.into(),
            gpui_kit::Decorations::Client {
                tiling: gpui_kit::Tiling::default(),
            },
        );
        ui.store_update(cx, |s| {
            s.apply_preset(PresetId::IdleWorkspace);
            s.clear_toasts();
            s.primary_mode = mode;
            s.sidebar_open = true;
            if mode == PrimaryMode::Workspace {
                s.right_dock_open = true;
                s.terminal_open = true;
            }
        });

        for (vw, vh, tiled, scale) in [
            (1024.0, 680.0, false, 1.0_f32),
            (1280.0, 760.0, false, 1.25),
            (1440.0, 900.0, false, 1.0),
            (1600.0, 960.0, false, 1.5),
            (1920.0, 1080.0, false, 1.25),
            (2560.0, 1200.0, false, 1.75),
            (3440.0, 1440.0, false, 2.0),
            (1920.0, 1080.0, true, 1.0),
            (1440.0, 900.0, false, 1.0),
        ] {
            cx.simulate_window_scale_factor_change(ui.handle.into(), scale);
            cx.simulate_window_decorations_change(
                ui.handle.into(),
                gpui_kit::Decorations::Client {
                    tiling: if tiled {
                        gpui_kit::Tiling::tiled()
                    } else {
                        gpui_kit::Tiling::default()
                    },
                },
            );
            cx.simulate_window_resize(ui.handle.into(), size(px(vw), px(vh)));

            for pass in ["frame1", "settled"] {
                ui.render(cx);
                let status_bar = ui.bounds(cx, "global-status-bar");
                let bar = ui.bounds(cx, "title-bar");
                let min_btn = ui.bounds(cx, "minimize");
                let max_btn = ui.bounds(cx, "maximize");
                let close_btn = ui.bounds(cx, "close");

                let sb_left = f32::from(status_bar.origin.x);
                let sb_right = sb_left + f32::from(status_bar.size.width);
                let bar_left = f32::from(bar.origin.x);
                let bar_w = f32::from(bar.size.width);
                let bar_right = bar_left + bar_w;
                let sidebar_w = bar_left - sb_left;
                let min_left = f32::from(min_btn.origin.x);
                let max_left = f32::from(max_btn.origin.x);
                let close_left = f32::from(close_btn.origin.x);
                let close_w = f32::from(close_btn.size.width);
                let close_right = close_left + close_w;
                let min_w = f32::from(min_btn.size.width);
                let max_w = f32::from(max_btn.size.width);

                let expected_edge = if tiled { vw } else { vw - 21.0 };
                assert!(
                    (sb_right - expected_edge).abs() <= 1.5,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: status_bar right ({sb_right}) != expected ({expected_edge})"
                );
                assert!(
                    (sidebar_w - 264.0).abs() <= 2.0,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: sidebar width ({sidebar_w}) drifted from fixed 264px"
                );
                assert!(
                    bar_right <= expected_edge + 1.0,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: title-bar right ({bar_right}) overflowed edge ({expected_edge})"
                );
                assert!(
                    min_left < max_left && max_left < close_left,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: control order broken min={min_left} max={max_left} close={close_left}"
                );
                assert!(
                    close_right <= bar_right + 0.5 && close_right <= expected_edge + 1.0,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: close right ({close_right}) clipped past bar ({bar_right}) / edge ({expected_edge})"
                );
                assert!(
                    (close_w - 34.0).abs() <= 2.0
                        && (max_w - 34.0).abs() <= 2.0
                        && (min_w - 34.0).abs() <= 2.0,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: controls stretched! min={min_w} max={max_w} close={close_w}"
                );
                if pass == "frame1" {
                    cx.run_until_parked();
                }
            }
        }

        // Toggle sidebar off & on at wide viewport (2200px) and confirm controls stay anchored
        cx.simulate_window_resize(ui.handle.into(), size(px(2200.0), px(1080.0)));
        for sidebar_open in [false, true] {
            ui.store_update(cx, |s| s.sidebar_open = sidebar_open);
            let bar = ui.bounds(cx, "title-bar");
            let close_btn = ui.bounds(cx, "close");
            let bar_right = f32::from(bar.origin.x) + f32::from(bar.size.width);
            let close_right = f32::from(close_btn.origin.x) + f32::from(close_btn.size.width);
            assert!(
                close_right <= bar_right + 0.5 && close_right <= 2200.0 - 20.0,
                "{mode:?} 2200px sb={sidebar_open}: close right ({close_right}) exceeded bar ({bar_right})"
            );
        }
    }
}

/// Verifies that the right sidebar is closed by default on startup (with `Files` as default tab)
/// and that both the right-sidebar (`PanelRight`) and left-sidebar (`PanelLeft`) toggles work cleanly.
#[gpui_kit::test]
fn ui_right_sidebar_closed_by_default_and_panel_toggles_work(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    assert_eq!(
        ui.store_read(cx, |s| (s.right_dock_open, s.right_dock_tab, s.sidebar_open)),
        (false, RightDockTab::Files, true)
    );
    ui.assert_absent(cx, "dock-tab-files");
    ui.assert_visible(cx, "hdr-toggle-right-dock");

    // Toggle right sidebar open via PanelRight button
    ui.click(cx, "hdr-toggle-right-dock");
    assert_eq!(
        ui.store_read(cx, |s| (s.right_dock_open, s.right_dock_tab)),
        (true, RightDockTab::Files)
    );
    ui.assert_visible(cx, "dock-tab-files");

    // Toggle right sidebar closed via PanelRight button
    ui.click(cx, "hdr-toggle-right-dock");
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    ui.assert_absent(cx, "dock-tab-files");

    // Toggle left sidebar closed & open via PanelLeft buttons
    if cfg!(target_os = "macos") {
        ui.assert_visible(cx, "hdr-toggle-sb");
        ui.click(cx, "hdr-toggle-sb");
        assert!(!ui.store_read(cx, |s| s.sidebar_open));
        ui.click(cx, "hdr-toggle-sb");
        assert!(ui.store_read(cx, |s| s.sidebar_open));
    } else {
        ui.assert_visible(cx, "sb-collapse");
        ui.click(cx, "sb-collapse");
        assert!(!ui.store_read(cx, |s| s.sidebar_open));
        ui.assert_visible(cx, "hdr-open-sb");
        ui.click(cx, "hdr-open-sb");
        assert!(ui.store_read(cx, |s| s.sidebar_open));
    }
}

/// Verifies real GPUI `TextSystem` shaping for mixed Chinese + English + digits + Emoji:
/// - Latin glyphs resolve to the configured Latin family
/// - Simplified Chinese glyphs resolve to the configured CJK fallback family
/// - Modifying Latin font keeps CJK runs intact, and modifying CJK font keeps Latin runs intact
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn launch_real_font_shell(
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
) -> (
    gpui_kit::HeadlessAppContext,
    gpui_kit::AnyWindowHandle,
    gpui_kit::Entity<qioqio_desktop::ui::shell::DesktopShell>,
    gpui_kit::Entity<qioqio_desktop::state::AppState>,
    tempfile::TempDir,
) {
    use std::sync::Arc;
    use gpui_kit::{
        AppContext as _, Bounds, HeadlessAppContext, Point, WindowBounds, WindowOptions,
    };
    use qioqio_desktop::infra::logging::TracingRingBuffer;
    use qioqio_desktop::state::{AppState, DesktopStore};
    use qioqio_desktop::theme::apply_t3_theme;
    use qioqio_desktop::ui::brand_icons::QioQioAssets;
    use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let mut store = DesktopStore::bootstrap(
        rt,
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.sqlite"),
        true,
        TracingRingBuffer::new(),
    );
    store.config.auto_start_daemon = false;
    store.disable_auto_acp_probe = true;
    let initial_theme = store.config.theme_mode;

    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(QioQioAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_t3_theme(initial_theme, cx);
        bind_global_keys(cx);
    });
    let app_state = cx.update(|cx| cx.new(|_| AppState::new(store)));
    let app_for_win = app_state.clone();
    let (handle, shell) = cx
        .update(|cx| {
            let bounds = Bounds {
                origin: Point::default(),
                size: viewport,
            };
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| DesktopShell::new(app_for_win, window, cx)),
            )
        })
        .expect("open real-font headless DesktopShell window");
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
    })
    .expect("initial headless frame");
    (cx, handle, shell, app_state, tmp)
}

/// Verifies against the live OS GPUI `TextSystem` (not mocked `TestTextSystem`) that mixed
/// Simplified Chinese + Latin + emoji text shapes with zero missing glyphs and switches CJK
/// and Latin fonts independently.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn ui_mixed_latin_cjk_shaping_uses_independent_fonts_in_gpui_text_system() {
    use gpui_kit::{SharedString, TextStyle};
    use qioqio_desktop::theme::{
        HostFontPlatform, UiFontMode, UiTypographySettings, cached_font_inventory,
        resolve_ui_typography,
    };

    let (mut cx, handle, _, _, _tmp) = launch_real_font_shell(size(px(1360.0), px(900.0)));
    let inventory = cx.update(|cx| cached_font_inventory(cx));

    let latin_pool = [
        "Inter",
        "Adwaita Sans",
        "DejaVu Sans",
        "Liberation Sans",
        "Cantarell",
        "Ubuntu Sans",
        "Noto Sans",
        "Segoe UI",
        "Helvetica Neue",
    ];
    let cjk_pool = [
        "Noto Sans CJK SC",
        "Noto Serif CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "PingFang SC",
        "Microsoft YaHei UI",
        "WenQuanYi Micro Hei",
    ];

    let installed_latins: Vec<String> = latin_pool
        .iter()
        .filter_map(|&name| {
            inventory
                .installed_families
                .iter()
                .find(|f| f.eq_ignore_ascii_case(name))
                .cloned()
        })
        .collect();
    let installed_cjks: Vec<String> = cjk_pool
        .iter()
        .filter_map(|&name| {
            inventory
                .installed_families
                .iter()
                .find(|f| f.eq_ignore_ascii_case(name))
                .cloned()
        })
        .collect();

    assert!(
        !installed_latins.is_empty(),
        "expected at least 1 installed Latin sans font in {:?}",
        inventory.installed_families
    );
    assert!(
        !installed_cjks.is_empty(),
        "expected at least 1 installed CJK font in {:?}",
        inventory.installed_families
    );

    let lat_a = installed_latins[0].clone();
    let lat_b = installed_latins
        .get(1)
        .cloned()
        .unwrap_or_else(|| lat_a.clone());
    let cjk_a = installed_cjks[0].clone();
    let cjk_b = installed_cjks
        .get(1)
        .cloned()
        .unwrap_or_else(|| cjk_a.clone());

    let text = "正在使用 Claude Sonnet 执行代码审查 · 42,831 tokens 🚀";
    let byte_cjk = text.find('正').expect("cjk char");
    let byte_latin = text.find("Claude").expect("latin word");

    let mut shape_for = |lat: &str, cjk: &str| -> (String, gpui_kit::FontId, gpui_kit::FontId, u32, u32, bool) {
        let settings = UiTypographySettings {
            mode: UiFontMode::Custom,
            latin_font_family: Some(lat.to_owned()),
            cjk_font_family: Some(cjk.to_owned()),
        };
        let resolved = resolve_ui_typography(&settings, HostFontPlatform::Linux, &inventory);
        assert_eq!(resolved.primary_family, lat);
        assert_eq!(resolved.cjk_family.as_deref(), Some(cjk));

        cx.update_window(handle, |_, window, _| {
            let ts = window.text_system();

            // Shape "正" directly with the target CJK font to obtain its exact expected GlyphId.
            let cjk_only_text = "正";
            let direct_cjk_style = TextStyle {
                font_family: SharedString::from(cjk.to_owned()),
                ..Default::default()
            };
            let direct_cjk_run = direct_cjk_style.to_run(cjk_only_text.len());
            let direct_cjk_shaped = ts.shape_line(
                SharedString::from(cjk_only_text),
                px(16.0),
                &[direct_cjk_run],
                None,
            );
            let direct_cjk_glyph_id = direct_cjk_shaped
                .runs
                .first()
                .and_then(|r| r.glyphs.first())
                .map(|g| g.id.0)
                .unwrap_or(0);

            let style = TextStyle {
                font_family: SharedString::from(resolved.primary_family.clone()),
                font_fallbacks: resolved.gpui_font_fallbacks(),
                ..Default::default()
            };
            let run = style.to_run(text.len());
            let shaped = ts.shape_line(SharedString::from(text), px(16.0), &[run], None);
            let mut cjk_font_id = gpui_kit::FontId(usize::MAX);
            let mut cjk_glyph_id = 0u32;
            let mut latin_font_id = gpui_kit::FontId(usize::MAX);
            let mut latin_family = String::new();
            let mut has_missing_glyph = false;
            for run in &shaped.runs {
                let fam = ts
                    .get_font_for_id(run.font_id)
                    .map(|f| f.family.to_string())
                    .unwrap_or_default();
                for g in &run.glyphs {
                    if g.id.0 == 0 {
                        has_missing_glyph = true;
                    }
                    if g.index == byte_cjk {
                        cjk_font_id = run.font_id;
                        cjk_glyph_id = g.id.0;
                    }
                    if g.index == byte_latin {
                        latin_font_id = run.font_id;
                        latin_family = fam.clone();
                    }
                }
            }
            (
                latin_family,
                latin_font_id,
                cjk_font_id,
                cjk_glyph_id,
                direct_cjk_glyph_id,
                has_missing_glyph,
            )
        })
        .expect("shape in window")
    };

    let (lat_fam_a, lat_fid_a, cjk_fid_a, cjk_gid_a, direct_gid_a, missing_a) =
        shape_for(&lat_a, &cjk_a);
    assert!(!missing_a, "unexpected missing glyph in {text:?}");
    assert_eq!(lat_fam_a, lat_a);
    assert_ne!(
        cjk_fid_a, lat_fid_a,
        "CJK glyph run must resolve via fallback font rather than Latin font"
    );
    assert_ne!(cjk_gid_a, 0);
    assert_eq!(
        cjk_gid_a, direct_gid_a,
        "CJK glyph in mixed text must match direct shaping of {cjk_a}"
    );

    if cjk_b != cjk_a {
        let (lat_fam_after_cjk, _, cjk_fid_b, cjk_gid_b, direct_gid_b, missing_b) =
            shape_for(&lat_a, &cjk_b);
        assert!(!missing_b);
        assert_eq!(
            lat_fam_after_cjk, lat_a,
            "changing CJK font must not alter Latin font run"
        );
        assert_ne!(
            cjk_fid_b, cjk_fid_a,
            "changing CJK font must switch CJK FontId ({cjk_a} -> {cjk_b})"
        );
        assert_eq!(
            cjk_gid_b, direct_gid_b,
            "CJK glyph after switch must match direct shaping of {cjk_b}"
        );
    }

    if lat_b != lat_a {
        let (lat_fam_b, lat_fid_b, cjk_fid_after_lat, cjk_gid_after_lat, _, missing_c) =
            shape_for(&lat_b, &cjk_a);
        assert!(!missing_c);
        assert_eq!(
            lat_fam_b, lat_b,
            "changing Latin font must switch Latin glyph shaping"
        );
        assert_ne!(lat_fid_b, lat_fid_a);
        assert_eq!(
            cjk_fid_after_lat, cjk_fid_a,
            "changing Latin font must not alter CJK FontId"
        );
        assert_eq!(
            cjk_gid_after_lat, direct_gid_a,
            "changing Latin font must not alter CJK glyph"
        );
    }
}

/// Verifies Settings -> Appearance Typography section, strategy switching, searchable Font Picker
/// with real OS fonts, live preview, layout bounds at 16px/20px, and isolation from theme, code
/// font, active thread, and composer draft.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn ui_typography_settings_modes_font_picker_preview_and_isolation() {
    use gpui_kit::test::TestWindowExt as _;
    use qioqio_desktop::theme::UiFontMode;

    let (mut cx, handle, shell, app_state, _tmp) =
        launch_real_font_shell(size(px(1440.0), px(1080.0)));
    let click = |cx: &mut gpui_kit::HeadlessAppContext, id: &str| {
        let eid = ElementId::Name(id.to_owned().into());
        cx.update_window(handle, |_, window, cx| {
            window.click(eid, cx);
            window.render_frame(cx);
        })
        .expect("click");
    };
    let exists = |cx: &mut gpui_kit::HeadlessAppContext, id: &str| -> bool {
        let eid = ElementId::Name(id.to_owned().into());
        cx.update_window(handle, |_, window, _| window.try_find(eid).is_some())
            .expect("exists")
    };
    let find = |cx: &mut gpui_kit::HeadlessAppContext, id: &str| {
        let eid = ElementId::Name(id.to_owned().into());
        cx.update_window(handle, |_, window, _| window.find(eid))
            .expect("find")
    };

    cx.update(|cx| {
        app_state.update(cx, |s, cx| {
            s.store.apply_preset(PresetId::IdleWorkspace);
            s.store
                .set_theme_mode(qioqio_desktop::domain::ThemePreference::QioQioCream);
            s.store
                .set_code_font_family(Some("JetBrains Mono".to_owned()));
            s.store.set_code_font_size(14.5);
            cx.notify();
        });
    });
    cx.update_window(handle, |_, window, cx| {
        let inp = shell.read(cx).composer_input();
        inp.update(cx, |i, cx| {
            i.set_value("Draft preserved across font change", window, cx);
        });
        window.render_frame(cx);
    })
    .expect("set draft");
    let before_thread = cx.update(|cx| app_state.read(cx).store.active_thread_id.clone());

    click(&mut cx, "rail-mode-Settings");
    assert!(find(&mut cx, "set-ui-font-mode-btn").visible());
    assert!(find(&mut cx, "set-ui-latin-font-row").visible());
    assert!(find(&mut cx, "set-ui-cjk-font-row").visible());
    assert!(find(&mut cx, "set-font-stepper").visible());
    assert!(exists(&mut cx, "set-ui-font-preview"));

    // Scroll down gently so Typography Preview is inside the scroll viewport
    cx.update_window(handle, |_, window, cx| {
        window.scroll(
            ElementId::Name("set-ui-font-mode-row".into()),
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(-360.0))),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("scroll settings down");
    assert!(find(&mut cx, "set-ui-font-preview").visible());

    // Scroll back up so the Font Strategy & Font Picker buttons are visible
    cx.update_window(handle, |_, window, cx| {
        window.scroll(
            ElementId::Name("set-ui-font-mode-row".into()),
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(360.0))),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("scroll settings back up");

    // 1. Cycle Auto -> System -> Unified -> Custom
    click(&mut cx, "set-ui-font-mode-btn");
    click(&mut cx, "set-ui-font-mode-system");
    assert_eq!(
        cx.update(|cx| app_state.read(cx).store.config.ui_typography.mode),
        UiFontMode::System
    );

    click(&mut cx, "set-ui-font-mode-btn");
    click(&mut cx, "set-ui-font-mode-unified");
    assert_eq!(
        cx.update(|cx| app_state.read(cx).store.config.ui_typography.mode),
        UiFontMode::Unified
    );

    click(&mut cx, "set-ui-font-mode-btn");
    click(&mut cx, "set-ui-font-mode-custom");
    assert_eq!(
        cx.update(|cx| app_state.read(cx).store.config.ui_typography.mode),
        UiFontMode::Custom
    );

    // 2. Open Latin Font Picker, select first recommended/installed item independently
    click(&mut cx, "set-ui-latin-font-btn");
    assert!(find(&mut cx, "set-font-picker-panel").visible());
    assert!(find(&mut cx, "set-font-picker-search").visible());
    let latin_item_id = if exists(&mut cx, "set-font-picker-rec-0") {
        "set-font-picker-rec-0"
    } else {
        "set-font-picker-inst-0"
    };
    click(&mut cx, latin_item_id);
    let (lat_after, cjk_after_lat) = cx.update(|cx| {
        let st = &app_state.read(cx).store;
        (
            st.config.ui_typography.latin_font_family.clone(),
            st.config.ui_typography.cjk_font_family.clone(),
        )
    });
    assert!(lat_after.is_some(), "expected Latin font to be committed");
    assert_eq!(
        cjk_after_lat, None,
        "selecting Latin font must not mutate CJK font"
    );
    assert!(!exists(&mut cx, "set-font-picker-panel"));

    // 3. Open CJK Font Picker and select independently
    click(&mut cx, "set-ui-cjk-font-btn");
    assert!(find(&mut cx, "set-font-picker-panel").visible());
    let cjk_item_id = if exists(&mut cx, "set-font-picker-rec-0") {
        "set-font-picker-rec-0"
    } else {
        "set-font-picker-inst-0"
    };
    click(&mut cx, cjk_item_id);
    let (lat_after_cjk, cjk_after) = cx.update(|cx| {
        let st = &app_state.read(cx).store;
        (
            st.config.ui_typography.latin_font_family.clone(),
            st.config.ui_typography.cjk_font_family.clone(),
        )
    });
    assert_eq!(
        lat_after_cjk, lat_after,
        "selecting CJK font must not mutate Latin font"
    );
    assert!(cjk_after.is_some(), "expected CJK font to be committed");

    // 4. Verify Theme, Code Font, Active Thread, and Composer Draft were untouched
    let (theme_now, code_fam_now, code_sz_now, thread_now) = cx.update(|cx| {
        let st = &app_state.read(cx).store;
        (
            st.config.theme_mode,
            st.config.code_font_family.clone(),
            st.config.font_size_code,
            st.active_thread_id.clone(),
        )
    });
    assert_eq!(
        theme_now,
        qioqio_desktop::domain::ThemePreference::QioQioCream
    );
    assert_eq!(code_fam_now.as_deref(), Some("JetBrains Mono"));
    assert!((code_sz_now - 14.5).abs() < 0.01);
    assert_eq!(thread_now, before_thread);

    // 5. Verify Settings preview/stepper fit cleanly at 20px large font
    cx.update(|cx| {
        app_state.update(cx, |s, cx| {
            s.store.set_ui_font_size(20.0);
            cx.notify();
        });
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("render 20px");
    let preview_b = find(&mut cx, "set-ui-font-preview").bounds();
    let stepper_b = find(&mut cx, "set-font-stepper").bounds();
    assert!(
        f32::from(preview_b.size.width) > 200.0
            && f32::from(preview_b.origin.x) + f32::from(preview_b.size.width) <= 1441.0
    );
    assert!(f32::from(stepper_b.origin.x) + f32::from(stepper_b.size.width) <= 1441.0);

    // 6. Reset UI Typography defaults without altering Code Font or Theme
    click(&mut cx, "set-ui-font-reset");
    let (reset_typo, reset_ui_sz, reset_code_fam, reset_theme) = cx.update(|cx| {
        let st = &app_state.read(cx).store;
        (
            st.config.ui_typography.clone(),
            st.config.font_size_ui,
            st.config.code_font_family.clone(),
            st.config.theme_mode,
        )
    });
    assert_eq!(reset_typo.mode, UiFontMode::Auto);
    assert_eq!(reset_typo.latin_font_family, None);
    assert_eq!(reset_typo.cjk_font_family, None);
    assert!((reset_ui_sz - 16.0).abs() < 0.01);
    assert_eq!(reset_code_fam.as_deref(), Some("JetBrains Mono"));
    assert_eq!(
        reset_theme,
        qioqio_desktop::domain::ThemePreference::QioQioCream
    );

    // Back to Workspace: composer draft still intact
    click(&mut cx, "rail-mode-Workspace");
    let draft_now = cx.update(|cx| shell.read(cx).composer_value(cx));
    assert_eq!(draft_now, "Draft preserved across font change");
}
