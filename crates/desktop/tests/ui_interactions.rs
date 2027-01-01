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

/// Guards tests that mutate the process-global `gpui_kit::component::locale()`.
static LOCALE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    ui.hover(cx, ElementId::Name(format!("turn-meta-{t1}").into()));
    ui.assert_visible(cx, fork_id.clone());
    ui.click(cx, fork_id);

    let forked_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(forked_tid, orig_tid);
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 2);

    // 2. Return to original thread and click Undo on second user message -> opens Confirm Undo modal
    ui.store_update(cx, |s| s.select_thread(&orig_tid));
    let revert_id = ElementId::Name(format!("usr-revert-btn-{u2}").into());
    ui.hover(cx, ElementId::Name(format!("usr-bubble-{u2}").into()));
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
    ui.hover(cx, ElementId::Name(format!("usr-bubble-{u2}").into()));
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
            s.settings_tab,
            s.resources_tab,
            s.add_provider_open
        )),
        (
            PrimaryMode::Settings,
            qioqio_desktop::state::SettingsTab::ModelProviders,
            ResourcesTab::Providers,
            true
        )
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

/// Verifies the footer-free shell, Settings theme/language, and existing developer access.
#[gpui_kit::test]
fn ui_layout_alignment_and_unified_font_size_presets(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::ThemePreference;
    use qioqio_desktop::i18n::Locale;

    let ui = UiDriver::launch_with_preset(cx, PresetId::MultiFileDiffAndCheckpoints);
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::clear_toasts);

    ui.assert_absent(cx, "global-status-bar");
    ui.assert_visible(cx, "rail-mode-Settings");
    ui.navigate_rail(cx, PrimaryMode::Settings);
    for id in ["set-theme-light", "set-theme-night", "set-theme-qioqio", "set-theme-variant-system"] {
        ui.assert_visible(cx, id);
    }
    let before_loc = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    let (other, original) = match before_loc {
        Locale::EnUs => ("set-lang-zh", "set-lang-en"),
        Locale::ZhCn => ("set-lang-en", "set-lang-zh"),
    };
    ui.click(cx, "set-lang-btn");
    ui.click(cx, other);
    assert_ne!(
        ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale),
        before_loc
    );
    ui.click(cx, "set-lang-btn");
    ui.click(cx, original);
    assert_eq!(
        ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale),
        before_loc
    );

    for (control, theme) in [
        ("set-theme-variant-midnight", ThemePreference::QioQioMidnight),
        ("set-theme-light", ThemePreference::Light),
        ("set-theme-night", ThemePreference::Dark),
    ] {
        ui.click(cx, control);
        assert_eq!(ui.store_read(cx, |s| s.config.theme_mode), theme);
    }
    ui.click(cx, "set-theme-qioqio");
    ui.click(cx, "set-theme-variant-cream");
    assert_eq!(ui.store_read(cx, |s| s.config.theme_mode), ThemePreference::QioQioCream);
    assert!(ui.store_read(cx, |s| s.toasts.is_empty()));

    ui.navigate_rail(cx, PrimaryMode::Workspace);
    ui.store_update(cx, |s| s.set_show_developer_tools(true));
    ui.press(cx, if cfg!(target_os = "macos") { "cmd-shift-d" } else { "ctrl-shift-d" });
    assert_eq!(
        ui.store_read(cx, |s| (s.right_dock_open, s.right_dock_tab, s.dev_mock_mode)),
        (true, RightDockTab::DevPanel, true)
    );
    ui.assert_visible(cx, "dock-tab-dev");

    // 4. Sidebar search button opens the centered ChatGPT/Codex-style Quick Search modal
    ui.assert_visible(cx, "sb-search-toggle");
    ui.click(cx, "sb-search-toggle");
    assert!(ui.store_read(cx, |s| s.command_palette_open));
    ui.assert_visible(cx, "cmd-palette-card");
    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");

    // 5. Navigate to Settings -> General via Sidebar footer and test UI & Code font size steppers
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.store_update(cx, |s| {
        s.settings_tab = SettingsTab::General;
        s.set_ui_font_size(16.0);
        s.set_code_font_size(13.0);
    });
    ui.scroll_settings_into_view(cx, "set-font-stepper", 100.0, 320.0);

    ui.assert_visible(cx, "set-font-stepper");
    ui.assert_visible(cx, "set-font-dec");
    ui.assert_visible(cx, "set-font-inc");
    ui.assert_horizontally_aligned(cx, "set-font-dec", "set-font-inc", 3.0);

    // 16 -> 14 via 2 dec clicks
    for _ in 0..2 {
        ui.scroll_settings_into_view(cx, "set-font-dec", 80.0, 760.0);
        ui.click(cx, "set-font-dec");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 14.0).abs() < 0.01);

    // 14 -> 20 via 6 inc clicks (re-scroll as larger typography expands sections above)
    for _ in 0..6 {
        ui.scroll_settings_into_view(cx, "set-font-inc", 80.0, 760.0);
        ui.click(cx, "set-font-inc");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 20.0).abs() < 0.01);

    // 20 -> 16 via 4 dec clicks
    for _ in 0..4 {
        ui.scroll_settings_into_view(cx, "set-font-dec", 80.0, 760.0);
        ui.click(cx, "set-font-dec");
    }
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 16.0).abs() < 0.01);

    // Scroll down to Code Font Size stepper and test 13 -> 12 -> 13
    ui.scroll_settings_into_view(cx, "set-code-size-stepper", 100.0, 760.0);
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

    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_visible(cx, "cmd-pal-back");

    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");

    // Sidebar `Add project` opens NewProjectModal rather than Quick Search.
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-add");
    ui.assert_visible(cx, "new-proj-submit");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "new-proj-submit");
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

#[gpui_kit::test]
fn ui_shortcut_hints_follow_modifier_press_release_and_focus(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, Capslock, Modifiers, ModifiersChangedEvent, PlatformInput};

    let ui = UiDriver::launch_empty_thread(cx);
    cx.update_window(ui.handle.into(), |_, window, _| window.activate_window())
        .expect("activate workspace");
    cx.run_until_parked();
    ui.focus_composer(cx);

    let held = if cfg!(target_os = "macos") {
        Modifiers { platform: true, ..Modifiers::default() }
    } else {
        Modifiers { control: true, ..Modifiers::default() }
    };
    let set_modifiers = |cx: &mut TestAppContext, modifiers| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            assert!(window.is_window_active());
            window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent { modifiers, capslock: Capslock { on: false } }),
                cx,
            );
        })
        .expect("dispatch physical modifier transition");
        cx.update_window(ui.handle.into(), |_, window, cx| window.draw(cx).clear(cx))
            .expect("paint the invalidated frame");
    };

    ui.assert_absent(cx, "sb-shortcut-new-thread");
    ui.assert_absent(cx, "sb-shortcut-settings");
    ui.hover(cx, "sb-new-thread");
    ui.assert_absent(cx, "sb-shortcut-new-thread");

    set_modifiers(cx, Modifiers { shift: true, ..Modifiers::default() });
    ui.assert_absent(cx, "sb-shortcut-new-thread");
    let new_thread_bounds = ui.bounds(cx, "sb-new-thread");
    let settings_bounds = ui.bounds(cx, "rail-mode-Settings");
    set_modifiers(cx, held);
    assert_eq!(ui.bounds(cx, "sb-new-thread"), new_thread_bounds);
    assert_eq!(ui.bounds(cx, "rail-mode-Settings"), settings_bounds);
    ui.assert_visible(cx, "sb-shortcut-new-thread");
    ui.assert_visible(cx, "sb-shortcut-settings");
    let settings_right = ui.bounds(cx, "sb-shortcut-settings").right();
    let new_right = ui.bounds(cx, "sb-shortcut-new-thread").right();
    assert!((settings_right - new_right).abs() <= px(0.5));
    if ui.exists(cx, "sb-shortcut-search") {
        let search_right = ui.bounds(cx, "sb-shortcut-search").right();
        assert!((search_right - settings_right).abs() <= px(0.5));
    }
    set_modifiers(cx, Modifiers::default());
    ui.assert_absent(cx, "sb-shortcut-new-thread");
    ui.assert_absent(cx, "sb-shortcut-settings");
    assert_eq!(ui.bounds(cx, "sb-new-thread"), new_thread_bounds);
    assert_eq!(ui.bounds(cx, "rail-mode-Settings"), settings_bounds);

    ui.click(cx, "sb-search-toggle");
    ui.assert_absent(cx, "quick-search-shortcut-0");
    let first_action_bounds = ui.bounds(cx, "act-new-thread");
    set_modifiers(cx, held);
    ui.assert_visible(cx, "quick-search-shortcut-0");
    assert_eq!(ui.bounds(cx, "act-new-thread"), first_action_bounds);
    set_modifiers(cx, Modifiers::default());
    ui.assert_absent(cx, "quick-search-shortcut-0");
    assert_eq!(ui.bounds(cx, "act-new-thread"), first_action_bounds);
    ui.press(cx, "escape");

    // Dismiss the search while the primary modifier is still held, then
    // release it in the workspace rather than within the search overlay.
    ui.click(cx, "sb-search-toggle");
    set_modifiers(cx, held);
    ui.assert_visible(cx, "quick-search-shortcut-0");
    ui.press(cx, if cfg!(target_os = "macos") { "cmd-escape" } else { "ctrl-escape" });
    ui.assert_absent(cx, "cmd-palette-card");
    set_modifiers(cx, Modifiers::default());
    ui.assert_absent(cx, "sb-shortcut-new-thread");
    ui.click(cx, "sb-search-toggle");
    ui.assert_absent(cx, "quick-search-shortcut-0");
    ui.press(cx, "escape");

    ui.focus_composer(cx);
    ui.input(cx, "/");
    ui.assert_visible(cx, "composer-autocomplete-popup");
    ui.assert_absent(cx, "composer-shortcut-hints");
    set_modifiers(cx, held);
    ui.assert_visible(cx, "composer-shortcut-hints");
    set_modifiers(cx, Modifiers::default());
    ui.assert_absent(cx, "composer-shortcut-hints");

    set_modifiers(cx, held);
    let other = UiDriver::launch_empty_thread(cx);
    cx.update_window(other.handle.into(), |_, window, _| window.activate_window())
        .expect("switch away from workspace");
    cx.run_until_parked();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        assert!(!window.is_window_active());
        window.draw(cx).clear(cx);
    })
    .expect("paint inactive window");
    ui.assert_absent(cx, "sb-shortcut-new-thread");
    ui.assert_absent(cx, "sb-shortcut-settings");
    ui.assert_absent(cx, "composer-shortcut-hints");
}

#[gpui_kit::test]
fn ui_shortcut_new_thread_follows_current_sidebar_project(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(
        cx,
        gpui_kit::size(gpui_kit::px(1024.0), gpui_kit::px(680.0)),
    );
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.select_thread("th-desktop-ui");
        s.clear_toasts();
    });

    let draft = "请保留这段草稿🙂";
    ui.set_composer_text(cx, draft);

    // Filter to a project without opening one of its existing threads.
    ui.click(cx, "sb-search-toggle");
    ui.input(cx, "acme");
    ui.click(cx, "cp-proj-proj-acme");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_project_filter.clone()).as_deref(),
        Some("proj-acme")
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-desktop-ui")
    );

    assert_eq!(ui.composer_text(cx), draft);
    ui.focus_composer(cx);
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-n"
    } else {
        "ctrl-n"
    };
    ui.press(cx, shortcut);
    let (id, project) = ui.store_read(cx, |s| {
        let thread = s.active_thread().expect("newly selected draft");
        (thread.id.clone(), thread.project_id.clone())
    });
    assert_ne!(id, "th-desktop-ui");
    assert_eq!(
        project, "proj-acme",
        "new draft must use the filtered project"
    );
    ui.assert_visible(cx, ElementId::Name(format!("wb-card-recent-{id}").into()));
    assert!(ui.composer_text(cx).is_empty());

    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-all");
    ui.click(cx, "wb-card-pinned-th-desktop-ui");
    assert_eq!(ui.composer_text(cx), draft);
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

    // 2. Open Add Provider centered modal -> header Add button remains visible, Test Connection + Test Model visible in API Key tab
    ui.click(cx, "res-prov-add-toggle");
    ui.assert_visible(cx, "add-prov-panel");
    ui.assert_visible(cx, "res-prov-add-toggle");
    ui.assert_visible(cx, "add-prov-test");
    ui.assert_visible(cx, "add-prov-test-model-field");
    ui.assert_visible(cx, "add-prov-submit");
    ui.assert_visible(cx, "add-prov-cancel");

    ui.click(cx, "add-prov-tab-local");
    ui.assert_visible(cx, "add-prov-local-local-ollama");
    ui.assert_visible(cx, "add-prov-test");
    ui.click(cx, "add-prov-tab-oauth");
    ui.assert_visible(cx, "modal-oauth-codex-device");
    ui.assert_absent(cx, "add-prov-test");
    ui.click(cx, "add-prov-tab-apikey");
    ui.assert_visible(cx, "add-prov-test");

    // 3. Clicking BigModel / OpenRouter templates updates protocol; manual Gemini toggle overrides it
    ui.click(cx, "add-prov-tpl-bigmodel-glm");
    assert_eq!(
        ui.store_read(cx, |s| s.add_provider_protocol.clone()),
        "openai-compat"
    );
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
            remote_hub_bind: None,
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
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
                        meta: None,
                    },
                    AcpConfigChoice {
                        value: "gpt-6-luna".to_owned(),
                        label: "6 Luna".to_owned(),
                        group: None,
                        description: Some("Fast affordable model".to_owned()),
                        meta: None,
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

#[gpui_kit::test]
fn ui_empty_thread_retains_external_agent_setup_shortcut(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpCodex");

    ui.assert_visible(cx, "empty-starter-0");
    ui.click(cx, "empty-starter-0");
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Extensions)
    );
}

/// Verifies Phase 2 hybrid Markdown rendering & Empty Hero quick mock chips:
/// - Mixed prose + Tree-sitter Rust code block + hairline GFM table renders `copy-code-*`
///   and clicking `copy-code-*` copies snippet and triggers toast
/// - Empty Hero hides mock chips by default, and reveals `empty-chip-*` chips once `dev_mock_mode` is active
#[gpui_kit::test]
fn ui_hybrid_markdown_treesitter_code_copy_and_empty_hero_chips(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // Native empty threads have no setup shortcut. Mock chips remain dev-only.
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::Native
    );
    ui.assert_absent(cx, "empty-starter-0");
    ui.assert_absent(cx, "empty-chip-ActiveStreamingTurn");

    ui.store_update(cx, |s| s.dev_mock_mode = true);
    ui.assert_visible(cx, "empty-chip-ActiveStreamingTurn");

    // 2. Seed assistant reply with prose + Rust fenced code block + GFM table
    let md = "Summary paragraph.\n\n```rust\nfn answer() -> usize { 42 }\n```\n\n| Key | Val |\n| --- | --- |\n| ok | yes |";
    let (_u, turn_id) = ui.seed_completed_turn(cx, "Show Rust snippet", md);

    ui.store_update(cx, qioqio_desktop::state::DesktopStore::clear_toasts);
    let code_copy_id = ElementId::Name(format!("copy-code-{turn_id}-1").into());
    ui.assert_visible(cx, code_copy_id.clone());
    ui.click(cx, code_copy_id);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref()
            .map(str::trim),
        Some("fn answer() -> usize { 42 }"),
        "clicking copy-code button must copy snippet to clipboard"
    );
    assert!(
        ui.store_read(cx, |s| s.toasts.is_empty()),
        "copy-code uses inline check feedback instead of pushing a floating toast"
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
/// - Opening via `hdr-toggle-right-dock` renders Name/Content switcher, search bar, and directory/file rows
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

    ui.assert_absent(cx, "hdr-toggle-files");
    ui.assert_absent(cx, "hdr-diff-toggle");
    ui.click(cx, "hdr-toggle-right-dock");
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

#[gpui_kit::test]
fn ui_checkpoint_long_summary_keeps_actions_reachable(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    for locale in [LanguagePreference::EnUs, LanguagePreference::ZhCn] {
        ui.store_update(cx, |s| {
            s.set_language(locale);
            s.set_ui_font_size(20.0);
            s.right_dock_open = true;
            s.right_dock_tab = RightDockTab::Files;
            let tid = s.active_thread_id.clone().expect("fixture thread");
            s.timelines.insert(tid, vec![TimelineItem::CheckpointMarker {
                id: "cp-long-summary".into(),
                turn_index: 2,
                git_ref: "fixture".into(),
                files_changed: 3,
                added: 44,
                removed: 9,
                summary: "Desktop layout verification 检查点变更说明 ".repeat(16),
            }]);
        });
        ui.assert_visible(cx, "cp-diff-cp-long-summary");
        ui.assert_visible(cx, "cp-restore-cp-long-summary");
        let diff = ui.bounds(cx, "cp-diff-cp-long-summary");
        let restore = ui.bounds(cx, "cp-restore-cp-long-summary");
        let dock = ui.bounds(cx, "dock-tab-files");
        assert!((diff.top() - restore.top()).abs() <= px(1.0));
        assert!(diff.right() <= restore.left());
        assert!(restore.right() <= dock.left());
        ui.click(cx, "cp-diff-cp-long-summary");
        assert_eq!(
            ui.store_read(cx, |s| s.diff_scope.clone()),
            qioqio_desktop::domain::DiffScope::Checkpoint(2),
        );
    }
}

#[gpui_kit::test]
fn ui_checkpoint_diff_does_not_show_unrelated_files(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{DiffFile, DiffScope, FileChangeStatus};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        let timeline = s.timelines.entry(tid.clone()).or_default();
        for (id, turn) in [("cp-with-files", 7), ("cp-without-data", 8)] {
            timeline.push(TimelineItem::CheckpointMarker {
                id: id.into(),
                turn_index: turn,
                git_ref: format!("checkpoint-{turn}"),
                files_changed: 1,
                added: 1,
                removed: 0,
                summary: "Checkpoint fixture".into(),
            });
        }
        s.diffs.insert(
            tid,
            [("worktree", None), ("turn-seven", Some(7))]
                .into_iter()
                .map(|(id, checkpoint_turn)| DiffFile {
                    id: id.into(),
                    path: format!("src/{id}.rs"),
                    status: FileChangeStatus::Modified,
                    staged: false,
                    language: "rust".into(),
                    added: 1,
                    removed: 0,
                    hunks: Vec::new(),
                    checkpoint_turn,
                })
                .collect(),
        );
    });
    ui.click(cx, "cp-diff-cp-with-files");
    ui.assert_visible(cx, "df-item-turn-seven");
    ui.assert_absent(cx, "df-item-worktree");

    ui.click(cx, "cp-diff-cp-without-data");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_scope.clone()),
        DiffScope::Checkpoint(8)
    );
    ui.assert_absent(cx, "df-item-turn-seven");
    ui.assert_absent(cx, "df-item-worktree");
    ui.assert_visible(cx, "diff-empty-state");

    // Cycle back to the working tree, then to the latest checkpoint with file data.
    ui.click(cx, "diff-scope-cycle");
    ui.click(cx, "diff-scope-cycle");
    ui.assert_visible(cx, "df-item-worktree");
    ui.click(cx, "diff-scope-cycle");
    assert_eq!(
        ui.store_read(cx, |s| s.diff_scope.clone()),
        DiffScope::Checkpoint(7)
    );
    ui.assert_visible(cx, "df-item-turn-seven");
    ui.assert_absent(cx, "df-item-worktree");
}

/// Verifies Phase 4 Codex-style Diff empty state & unlocked Dev Panel:
/// - Clean empty diffs display `diff-empty-state` centered card
/// - Opening the Dev drawer with the developer shortcut exposes all 10 presets immediately without QIOQIO_DEV_MOCK
/// - Toggling `dev-mock-chips-toggle` toggles `store.dev_mock_mode`
#[gpui_kit::test]
fn ui_diff_panel_empty_state_and_dev_mock_toggle(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    ui.click(cx, "hdr-toggle-right-dock");
    ui.open_dock_tab(cx, "diff");
    ui.assert_visible(cx, "diff-branch-btn");
    ui.assert_visible(cx, "diff-filter-row");
    ui.assert_visible(cx, "diff-empty-state");

    ui.assert_absent(cx, "sb-status-dev");
    ui.store_update(cx, |s| s.set_show_developer_tools(true));
    ui.press(cx, if cfg!(target_os = "macos") { "cmd-shift-d" } else { "ctrl-shift-d" });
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
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::ThemePreference;
    use qioqio_desktop::i18n::Locale;
    use qioqio_desktop::infra::service::{AcpBackendStatus, AgentBackend};
    use qioqio_desktop::state::{AcpConfigChoice, AcpDynamicConfigOption};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.local_acp_backends = vec![
            AcpBackendStatus {
                backend: AgentBackend::AcpCodex,
                installed: false,
                via_npx_fallback: true,
                binary_path: None,
            },
            AcpBackendStatus {
                backend: AgentBackend::AcpPi,
                installed: false,
                via_npx_fallback: false,
                binary_path: None,
            },
        ];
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
                        meta: None,
                    },
                    AcpConfigChoice {
                        value: "gpt-6-luna".to_owned(),
                        label: "6 Luna".to_owned(),
                        group: None,
                        description: None,
                        meta: None,
                    },
                ],
            }],
        );
    });

    ui.navigate_rail(cx, PrimaryMode::Integrations);
    ui.assert_visible(cx, "int-acp-models-AcpCodex");
    ui.assert_visible(cx, "int-acp-reprobe-AcpCodex");
    ui.assert_absent(cx, "int-acp-use-AcpPi");
    ui.assert_absent(cx, "int-acp-detail-body-AcpPi");
    ui.click(cx, "int-acp-detail-AcpPi");
    ui.assert_visible(cx, "int-acp-detail-body-AcpPi");
    ui.click(cx, "int-acp-detail-AcpPi");
    ui.assert_absent(cx, "int-acp-detail-body-AcpPi");


    // The Settings language selector and three theme families work without a global footer.
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.click(cx, "set-lang-btn");
    ui.click(cx, "set-lang-zh");
    let loc1 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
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
    ui.click(cx, "set-lang-btn");
    ui.click(cx, "set-lang-en");
    let loc2 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(loc1, loc2, "Settings must switch from Chinese to English");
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
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab, s.resources_tab)),
        (
            PrimaryMode::Settings,
            qioqio_desktop::state::SettingsTab::ModelProviders,
            ResourcesTab::Providers
        )
    );
    // Page Back (`← Back` in reused Settings sidebar) returns to active Workspace and reopens Model Picker automatically
    ui.assert_visible(cx, "settings-nav-back");
    ui.click(cx, "settings-nav-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    ui.assert_visible(cx, "cmp-model-panel");
    ui.close_model_picker(cx);

    // 2. Normal mode with Anthropic configured (key_stored=true) + unkeyed Gemini provider & catalog entry
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Workspace;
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
            discovered_models: Some(vec!["claude-sonnet-4-5".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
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
    ui.hover(cx, ElementId::Name(format!("usr-bubble-{u2}").into()));
    ui.click(cx, revert_id.clone());
    ui.assert_visible(cx, "undo-confirm-modal");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "undo-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 4);

    ui.hover(cx, ElementId::Name(format!("usr-bubble-{u2}").into()));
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
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::{ThemePreference, UiDensity};

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    // Give one running thread an extra-long mixed CJK+ASCII title to test single-line truncation.
    ui.store_update(cx, |s| {
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == "th-daemon-ws") {
            t.title = "优化 GPUI 原生流式输出与超长标题单行截断对齐效果验证 Long Title Truncation Check 1234567890".to_owned();
        }
    });
    ui.render(cx);

    // Plan B minimal sidebar: active/waiting/error rows render a compact semantic status dot
    // (no static brand logo clutter) without displacing the age column.
    for tid in ["th-daemon-ws", "th-hitl-guard", "th-ctrl-term", "th-acme-stripe"] {
        ui.assert_visible(cx, ElementId::Name(format!("wb-card-recent-{tid}").into()));
        ui.assert_absent(cx, ElementId::Name(format!("wb-agent-recent-{tid}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("wb-status-recent-{tid}").into()));
        ui.assert_visible(cx, ElementId::Name(format!("wb-age-recent-{tid}").into()));
    }

    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-pulse");
    ui.assert_absent(cx, "wb-status-recent-th-daemon-ws-still");

    // 2. Pinned history rows (`th-merge-queue`, `th-desktop-ui`) show ONLY clean title + age (no agent logo, no status dot)
    ui.assert_visible(cx, "wb-card-pinned-th-merge-queue");
    ui.assert_absent(cx, "wb-agent-pinned-th-merge-queue");
    ui.assert_visible(cx, "wb-age-pinned-th-merge-queue");
    ui.assert_absent(cx, "wb-status-pinned-th-merge-queue");

    // 3. Pinned group is collapsible via `sb-pinned-toggle`
    ui.assert_visible(cx, "wb-card-pinned-th-desktop-ui");
    ui.assert_absent(cx, "wb-agent-pinned-th-desktop-ui");
    ui.assert_visible(cx, "wb-age-pinned-th-desktop-ui");
    ui.assert_absent(cx, "wb-status-pinned-th-desktop-ui");
    ui.click(cx, "sb-pinned-toggle");
    ui.assert_absent(cx, "wb-card-pinned-th-desktop-ui");
    ui.click(cx, "sb-pinned-toggle");
    ui.assert_visible(cx, "wb-card-pinned-th-desktop-ui");

    // Home separates work and errors from settled chats. Keep both gaps when collapsed.
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    for (id, label) in [
        ("sb-pinned-toggle", "Pinned"),
        ("sb-inbox-toggle", "Inbox"),
        ("sb-resolved-toggle", "Resolved"),
    ] {
        assert_eq!(ui.find(cx, id).label(), Some(label));
    }
    let gaps = |cx: &mut TestAppContext| {
        let pinned = ui.bounds(cx, "sb-group-pinned");
        let inbox = ui.bounds(cx, "sb-group-inbox");
        let resolved = ui.bounds(cx, "sb-resolved-toggle");
        assert!(inbox.top() - pinned.bottom() >= px(23.0));
        assert!(resolved.top() - inbox.bottom() >= px(23.0));
    };
    gaps(cx);
    ui.click(cx, "sb-inbox-toggle");
    ui.assert_absent(cx, "wb-card-recent-th-daemon-ws");
    ui.assert_absent(cx, "wb-card-recent-th-hitl-guard");
    ui.assert_absent(cx, "wb-card-recent-th-acme-stripe");
    ui.assert_visible(cx, "wb-card-recent-th-ctrl-diff");
    gaps(cx);
    ui.click(cx, "sb-resolved-toggle");
    ui.assert_absent(cx, "wb-card-recent-th-ctrl-diff");
    ui.click(cx, "sb-resolved-toggle");
    ui.click(cx, "sb-inbox-toggle");
    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    assert_eq!(ui.find(cx, "sb-inbox-toggle").label(), Some("待处理"));
    assert_eq!(ui.find(cx, "sb-resolved-toggle").label(), Some("已解决"));
    ui.assert_visible(cx, "wb-card-recent-th-daemon-ws");
    ui.click(cx, "sb-projects");
    ui.assert_absent(cx, "sb-inbox-toggle");

    // 4. Verify single-line row height, right-side status dot placement & age alignment
    let run_row = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    let run_status = ui.bounds(cx, "wb-status-recent-th-daemon-ws");
    let run_age = ui.bounds(cx, "wb-age-recent-th-daemon-ws");
    let idle_row = ui.bounds(cx, "wb-card-pinned-th-merge-queue");
    let idle_age = ui.bounds(cx, "wb-age-pinned-th-merge-queue");

    assert!(
        f32::from(run_row.size.height) >= 30.0 && f32::from(run_row.size.height) <= 40.0,
        "grouped single-line row height expected ~32px, got {:?}",
        run_row.size.height
    );
    assert!(
        f32::from(run_status.right()) <= f32::from(run_age.left()) + 2.0,
        "status dot must sit cleanly to the left of the age: status={run_status:?}, age={run_age:?}"
    );
    assert!(f32::from(run_age.right()) <= f32::from(run_row.right()) + 1.0);
    assert!(f32::from(idle_age.right()) <= f32::from(idle_row.right()) + 1.0);

    // 5. Clicking a Codex-bound thread with historical `claude-sonnet-4-5` turn keeps Agent Runtime as Codex
    ui.store_update(cx, |s| {
        if let Some(items) = s.timelines.get_mut("th-acme-stripe") {
            items.push(TimelineItem::AssistantTurn {
                id: "hist-claude-turn".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::AcpCodex),
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![],
                work_log_collapsed: false,
                markdown: "Legitimate historical model reply".into(),
                segments: Vec::new(),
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
            (f32::from(compact_row.size.height) - 28.0).abs() <= 4.0,
            "compact single-line grouped row height expected ~26-32px, got {:?}",
            compact_row.size.height
        );
        ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-still");
        ui.assert_absent(cx, "wb-status-recent-th-daemon-ws-pulse");
    }
    cx.update(|cx| cx.set_reduce_motion(false));
}

#[gpui_kit::test]
fn ui_agent_status_badges_follow_all_wait_reasons_and_clear_on_completion(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::SessionStatus;
    let ui = UiDriver::launch_empty_thread(cx);
    let tid = "th-daemon-ws";
    let status_slot = "wb-status-recent-th-daemon-ws";
    let age_slot = "wb-age-recent-th-daemon-ws";
    for (status, badge) in [
        (SessionStatus::PendingApproval, Some("wb-status-recent-th-daemon-ws-waiting")),
        (SessionStatus::WaitingUserInput, Some("wb-status-recent-th-daemon-ws-waiting")),
        (SessionStatus::PlanReview, Some("wb-status-recent-th-daemon-ws-waiting")),
        (SessionStatus::Error, Some("wb-status-recent-th-daemon-ws-error")),
        (SessionStatus::Completed, None),
        (SessionStatus::Idle, None),
    ] {
        ui.store_update(cx, |s| {
            s.threads.iter_mut().find(|t| t.id == tid).unwrap().status = status;
        });
        ui.assert_absent(cx, "wb-agent-recent-th-daemon-ws");
        ui.assert_absent(cx, "wb-status-recent-th-daemon-ws-pulse");
        if let Some(expected_id) = badge {
            ui.assert_visible(cx, status_slot);
            let b = ui.bounds(cx, expected_id);
            let age = ui.bounds(cx, age_slot);
            assert_eq!(b.size, size(px(12.0), px(12.0)));
            assert!(b.right() <= age.left() + px(2.0));
        } else {
            ui.assert_absent(cx, status_slot);
        }
        for id in ["wb-status-recent-th-daemon-ws-waiting", "wb-status-recent-th-daemon-ws-error"] {
            if Some(id) != badge {
                ui.assert_absent(cx, id);
            }
        }
    }
}

#[gpui_kit::test]
fn ui_thread_status_accessible_without_hover(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::SessionStatus;
    let ui = UiDriver::launch_empty_thread(cx);
    let row = "wb-card-recent-th-daemon-ws";
    for (language, cases) in [
        (LanguagePreference::EnUs, [
            (SessionStatus::PendingApproval, "Waiting for your approval"),
            (SessionStatus::WaitingUserInput, "Waiting for your input"),
            (SessionStatus::PlanReview, "Waiting for you to confirm the plan"),
            (SessionStatus::Error, "Error"),
            (SessionStatus::Completed, "Completed"),
        ]),
        (LanguagePreference::ZhCn, [
            (SessionStatus::PendingApproval, "正在等你审批"),
            (SessionStatus::WaitingUserInput, "正在等你输入"),
            (SessionStatus::PlanReview, "正在等你确认计划"),
            (SessionStatus::Error, "执行失败"),
            (SessionStatus::Completed, "已完成"),
        ]),
    ] {
        for (status, reason) in cases {
            ui.store_update(cx, |s| {
                s.set_language(language);
                let thread = s.threads.iter_mut().find(|t| t.id == "th-daemon-ws").unwrap();
                thread.title = "Regression conversation".to_owned();
                thread.status = status;
            });
            let accessible = ui.find(cx, row);
            assert_eq!(accessible.label(), Some("Regression conversation"));
            assert!(accessible.description().is_some_and(|d| d.ends_with(reason)),
                "expected {reason:?}, got {:?}", accessible.description());
            ui.assert_absent(cx, "sidebar-thread-hover-details");
        }
    }
}

#[gpui_kit::test]
fn ui_agent_attention_badges_animate_without_hiding_on_hover(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::SessionStatus;
    use std::time::Duration;

    let ui = UiDriver::launch_with_size(cx, gpui_kit::size(gpui_kit::px(980.0), gpui_kit::px(680.0)));
    let row = "wb-card-recent-th-daemon-ws";
    let waiting = "wb-status-recent-th-daemon-ws-waiting";
    let ripple = "wb-status-recent-th-daemon-ws-waiting-ripple";
    let error = "wb-status-recent-th-daemon-ws-error";
    let mark = "wb-status-recent-th-daemon-ws-error-mark";
    let set = |cx: &mut TestAppContext, status| {
        ui.store_update(cx, |s| {
            s.threads.iter_mut().find(|t| t.id == "th-daemon-ws").unwrap().status = status;
        });
    };
    let tick = |cx: &mut TestAppContext, ms| {
        cx.background_executor.advance_clock(Duration::from_millis(ms));
        ui.render(cx);
    };
    cx.update(|cx| cx.set_reduce_motion(false));

    set(cx, SessionStatus::PendingApproval);
    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-waiting-question");
    let badge_start = ui.bounds(cx, waiting);
    let ripple_start = ui.bounds(cx, ripple);
    tick(cx, 400);
    assert!(ui.bounds(cx, ripple).size.width > ripple_start.size.width, "waiting ripple must expand");
    assert_eq!(ui.bounds(cx, waiting), badge_start, "waiting dot itself stays still");
    ui.hover(cx, row);
    assert_eq!(ui.bounds(cx, waiting), badge_start);
    assert!(badge_start.right() < ui.bounds(cx, "wb-archive-recent-th-daemon-ws").left());

    // Changing the preference mid-ripple must not hide the waiting indicator.
    cx.update(|cx| cx.set_reduce_motion(true));
    ui.render(cx);
    ui.assert_absent(cx, ripple);
    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-waiting-question");
    assert_eq!(ui.bounds(cx, waiting), badge_start);
    cx.update(|cx| cx.set_reduce_motion(false));
    ui.render(cx);
    ui.assert_visible(cx, ripple);

    set(cx, SessionStatus::Error);
    ui.assert_absent(cx, "wb-status-recent-th-daemon-ws-waiting-question");
    let error_start = ui.bounds(cx, error);
    let mark_start = ui.bounds(cx, mark);
    tick(cx, 310);
    assert!(ui.bounds(cx, mark).top() < mark_start.top(), "error mark must lift inside its badge");
    assert_eq!(ui.bounds(cx, error), error_start);
    tick(cx, 750);
    assert_eq!(ui.bounds(cx, mark), mark_start, "error mark must settle between nudges");

    cx.update(|cx| cx.set_reduce_motion(true));
    ui.render(cx);
    let static_mark = ui.bounds(cx, mark);
    tick(cx, 310);
    assert_eq!(ui.bounds(cx, mark), static_mark);
    set(cx, SessionStatus::PlanReview);
    ui.assert_visible(cx, waiting);
    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-waiting-question");
    ui.assert_absent(cx, ripple);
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
    ui.assert_absent(cx, "hdr-page-back");
    ui.assert_visible(cx, "settings-nav-back");
    ui.scroll_settings_into_view(cx, "set-code-theme-btn", 120.0, 720.0);
    ui.assert_visible(cx, "set-code-theme-btn");

    ui.click(cx, "set-code-theme-btn");
    ui.assert_visible(cx, "set-code-theme-dracula");
    ui.click(cx, "set-code-theme-dracula");
    assert_eq!(
        ui.store_read(cx, |s| s.config.code_theme),
        CodeThemePreference::Dracula
    );

    ui.click(cx, "settings-nav-back");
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
    ui.click(cx, "hdr-toggle-right-dock");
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

    ui.open_dock_tab(cx, "diff");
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
    ui.scroll_settings_into_view(cx, "set-font-inc", 100.0, 760.0);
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
    ui.scroll_settings_into_view(cx, "set-code-size-inc", 100.0, 760.0);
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

    // At 20px UI font size, both single-line grouped rows and 2-line chronological rows scale cleanly
    ui.store_update(cx, |s| s.set_ui_font_size(20.0));
    ui.navigate_rail(cx, PrimaryMode::Workspace);
    ui.click(cx, "sb-projects");
    let row_20_grouped = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    assert!(
        f32::from(row_20_grouped.size.height) > 36.0,
        "20px single-line sidebar thread row must expand above 36px, got {:?}",
        row_20_grouped.size.height
    );
    ui.click(cx, "rail-mode-Workspace");
    let row_20_chrono = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    assert!(
        f32::from(row_20_chrono.size.height) > 48.0,
        "20px chronological 2-line sidebar thread row must expand above 48px, got {:?}",
        row_20_chrono.size.height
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
        if let Some(tid) = s.active_thread_id.clone() {
            s.set_thread_agent_backend(&tid, AgentBackend::AcpClaudeCode);
        }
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

#[gpui_kit::test]
fn ui_composer_overflow_keeps_pickers_and_draft_across_resize(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(cx, size(px(1280.), px(900.)));
    let empty_models = tempfile::tempdir().expect("isolated voice model directory");
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.clear_toasts();
        s.set_speech_backend(qioqio_desktop::domain::SpeechBackendKind::LocalSherpa);
        s.set_speech_custom_model_dir(Some(empty_models.path().display().to_string()));
        s.set_ui_font_size(16.);
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Hidden;
        s.sidebar_open = true;
        s.right_dock_open = false;
    });
    ui.focus_composer(cx);
    ui.input(cx, "保留 draft");
    ui.assert_visible(cx, "cmp-backend-btn");
    ui.assert_absent(cx, "cmp-more-btn");

    // Open the dock without resizing the window. The split now consumes part of the chat lane.
    ui.store_update(cx, |s| s.right_dock_open = true);
    ui.render(cx);
    ui.assert_visible(cx, "cmp-more-btn");
    ui.assert_absent(cx, "cmp-backend-btn");
    ui.click(cx, "cmp-more-btn");
    ui.assert_visible(cx, "cmp-more-backend");
    ui.click(cx, "cmp-more-backend");
    ui.assert_visible(cx, "cmp-manage-agents-btn");
    ui.press(cx, "escape");
    ui.assert_visible(cx, "cmp-more-list");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-more-list");
    ui.input(cx, "!");
    assert_eq!(ui.composer_text(cx), "保留 draft!");

    // At larger zoom the context indicator also moves into More. Return via the same
    // focus scope and ensure cleanup restores the composer's keyboard target.
    ui.store_update(cx, |s| s.set_ui_font_size(20.0));
    cx.simulate_window_resize(ui.handle.into(), size(px(1024.), px(680.)));
    ui.render(cx);
    ui.render(cx);
    ui.assert_absent(cx, "cmp-ctx-ring-btn");
    ui.store_update(cx, |s| s.context_popover_open = true);
    ui.render(cx);
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ctx-popover-body");
    ui.click(cx, "cmp-more-btn");
    ui.click(cx, "cmp-more-context");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    assert!(ui.store_read(cx, |s| s.context_popover_open));
    ui.press(cx, "escape");
    ui.assert_visible(cx, "cmp-more-list");
    assert!(!ui.store_read(cx, |s| s.context_popover_open));
    ui.click(cx, "cmp-more-speech");
    ui.assert_visible(cx, "cmp-speech-setup-card");
    ui.press(cx, "escape");
    ui.press(cx, "escape");
    assert!(!ui.store_read(cx, |s| s.speech_popover_open));

    ui.store_update(cx, |s| {
        s.set_ui_font_size(16.0);
        s.right_dock_open = false;
    });
    cx.simulate_window_resize(ui.handle.into(), size(px(920.), px(720.)));
    ui.render(cx);
    ui.render(cx);
    ui.click(cx, "cmp-more-btn");
    ui.press(cx, "down");
    ui.press(cx, "up");
    ui.press(cx, "enter");
    ui.assert_visible(cx, "cmp-manage-agents-btn");
    ui.press(cx, "escape");
    ui.click(cx, "cmp-more-effort");
    ui.assert_visible(cx, "pop-eff-Max");
    ui.click(cx, "pop-eff-Max");
    ui.assert_absent(cx, "cmp-more-detail");
    assert_eq!(ui.store_read(cx, |s| s.active_thread().unwrap().reasoning_effort), ReasoningEffort::Max);

    cx.simulate_window_resize(ui.handle.into(), size(px(1280.), px(900.)));
    ui.render(cx);
    ui.render(cx);
    ui.assert_visible(cx, "cmp-backend-btn");
    ui.assert_visible(cx, "cmp-effort-btn");
    ui.assert_absent(cx, "cmp-more-btn");
    assert_eq!(ui.composer_text(cx), "保留 draft!");
}

/// Verifies compact `1024×680` viewport at `20px` UI font size in both English and Chinese
/// keeps the compact toolbar within the card, including the context and send controls.
#[gpui_kit::test]
fn ui_compact_1024x680_20px_composer_bounds_en_and_zh(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    for lang in [LanguagePreference::EnUs, LanguagePreference::ZhCn] {
        ui.store_update(cx, |s| {
            s.apply_preset(PresetId::IdleWorkspace);
            s.clear_toasts();
            s.set_ui_font_size(20.0);
            s.set_language(lang);
        });
        ui.render(cx);
        let card = ui.bounds(cx, "cmp-card");
        ui.assert_visible(cx, "cmp-more-btn");
        ui.assert_absent(cx, "cmp-backend-btn");
        for id in ["cmp-attach-btn", "cmp-mode-btn", "cmp-model-btn", "cmp-more-btn", "cmp-send-circle"] {
            let bounds = ui.bounds(cx, id);
            assert!(bounds.left() >= card.left() && bounds.right() <= card.right(),
                "{lang:?}: {id} outside composer: {bounds:?}, {card:?}");
            ui.assert_horizontally_aligned(cx, id, "cmp-send-circle", 4.);
        }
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
    ui.scroll_settings_into_view(cx, "set-code-size-inc", 100.0, 760.0);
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
    use qioqio_desktop::theme::apply_desktop_theme_resolved;

    // 1. Verify Close button hover/active foreground contrast across all 4 themes
    for resolved in [
        ResolvedTheme::Light,
        ResolvedTheme::Night,
        ResolvedTheme::QioQioCream,
        ResolvedTheme::QioQioMidnight,
    ] {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_desktop_theme_resolved(resolved, cx);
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
    //    verifying the title bar aligns with the intended column and controls never clip or stretch.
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
                let workspace = ui.bounds(cx, "shell-content");
                let bar = ui.bounds(cx, "title-bar");
                let min_btn = ui.bounds(cx, "minimize");
                let max_btn = ui.bounds(cx, "maximize");
                let close_btn = ui.bounds(cx, "close");

                let sb_left = f32::from(workspace.origin.x);
                let sb_right = sb_left + f32::from(workspace.size.width);
                let bar_left = f32::from(bar.origin.x);
                let bar_w = f32::from(bar.size.width);
                let bar_right = bar_left + bar_w;
                let titlebar_left_inset = bar_left - sb_left;
                let expected_inset = if qioqio_desktop::ui::window_drag::use_unified_top_titlebar() {
                    0.0
                } else if mode == PrimaryMode::Workspace {
                    308.0
                } else {
                    324.0
                };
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
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: workspace right ({sb_right}) != expected ({expected_edge})"
                );
                assert!(
                    (titlebar_left_inset - expected_inset).abs() <= 2.0,
                    "{mode:?} {vw}x{vh} tiled={tiled} scale={scale} {pass}: title-bar inset ({titlebar_left_inset}) != expected ({expected_inset})"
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

#[gpui_kit::test]
fn ui_page_zoom_shortcuts_resize_controls_without_losing_draft(cx: &mut TestAppContext) {
    use qioqio_desktop::infra::config::{UI_FONT_SIZE_DEFAULT, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN};

    let ui = UiDriver::launch_with_size(cx, size(px(1040.), px(680.)));
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Workspace;
        s.create_thread(None, Some("Zoom fixture".to_owned()));
    });
    ui.click(cx, "hdr-toggle-right-dock");
    let (plus, equals, shifted, minus, reset) = if cfg!(target_os = "macos") {
        ("cmd-+", "cmd-=", "cmd-shift-=", "cmd--", "cmd-0")
    } else {
        ("ctrl-+", "ctrl-=", "ctrl-shift-=", "ctrl--", "ctrl-0")
    };
    let zoom = |cx: &mut TestAppContext| ui.store_read(cx, |s| s.config.clamped_ui_font_size());
    ui.store_update(cx, |s| s.set_ui_font_size(UI_FONT_SIZE_DEFAULT));
    ui.focus_composer(cx);
    ui.input(cx, "保留这一行 draft");
    let before = ui.bounds(cx, "cmp-send-circle").size;
    ui.press(cx, plus);
    assert_eq!(zoom(cx), UI_FONT_SIZE_DEFAULT + 1.);
    assert!(ui.bounds(cx, "cmp-send-circle").size.height > before.height);
    ui.press(cx, equals);
    ui.press(cx, shifted);
    assert_eq!(zoom(cx), UI_FONT_SIZE_DEFAULT + 3.);
    for _ in 0..4 {
        ui.press(cx, plus);
    }
    assert_eq!(zoom(cx), UI_FONT_SIZE_MAX);
    ui.press(cx, plus);
    assert_eq!(zoom(cx), UI_FONT_SIZE_MAX);
    assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
    let send = ui.bounds(cx, "cmp-send-circle");
    assert!(send.right() <= ui.bounds(cx, "ws-right-dock").left());
    ui.input(cx, " 继续🙂");
    assert_eq!(ui.composer_text(cx), "保留这一行 draft 继续🙂");
    for _ in 0..8 {
        ui.press(cx, minus);
    }
    assert_eq!(zoom(cx), UI_FONT_SIZE_MIN);
    assert_eq!(ui.composer_text(cx), "保留这一行 draft 继续🙂");
    ui.navigate_rail(cx, qioqio_desktop::state::PrimaryMode::Settings);
    ui.press(cx, plus);
    assert_eq!(zoom(cx), UI_FONT_SIZE_MIN + 1.);
    ui.press(cx, reset);
    assert_eq!(zoom(cx), UI_FONT_SIZE_DEFAULT);
    ui.navigate_rail(cx, qioqio_desktop::state::PrimaryMode::Workspace);
    assert_eq!(ui.composer_text(cx), "保留这一行 draft 继续🙂");
}

#[gpui_kit::test]
fn ui_composer_selection_survives_theme_change_and_narrow_resize(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ThemePreference;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1360.), px(880.)));
    ui.store_update(cx, |s| {
        s.set_theme_mode(ThemePreference::Light);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.create_thread(None, Some("Composer selection fixture".into()));
    });
    ui.click(cx, "hdr-toggle-right-dock");
    ui.focus_composer(cx);
    ui.input(cx, "前缀🙂TEMP");
    for _ in 0..4 {
        ui.press(cx, "shift-left");
    }
    let before = ui.bounds(cx, "cmp-card").size.width;

    ui.store_update(cx, |s| s.set_theme_mode(ThemePreference::Dark));
    cx.simulate_window_resize(ui.handle.into(), size(px(1024.), px(680.)));
    ui.render(cx);
    ui.render(cx);
    assert!(ui.bounds(cx, "cmp-card").size.width < before);
    assert_eq!(ui.composer_text(cx), "前缀🙂TEMP");
    ui.input(cx, "替换");
    assert_eq!(ui.composer_text(cx), "前缀🙂替换");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

/// Verifies that the right sidebar is closed by default on startup (with `Files` as default tab)
/// and that both the right-sidebar (`PanelRight`) and left-sidebar (`PanelLeft`) toggles work cleanly.
#[gpui_kit::test]
fn ui_right_sidebar_closed_by_default_and_panel_toggles_work(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);

    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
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

    ui.assert_absent(cx, "dock-close");
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").label(), Some("Hide right sidebar"));

    // Toggle right sidebar closed via PanelRight button
    ui.click(cx, "hdr-toggle-right-dock");
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    ui.assert_absent(cx, "dock-tab-files");

    // The unified title bar owns the left toggle on either platform.
    if qioqio_desktop::ui::window_drag::use_unified_top_titlebar() {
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
    use qioqio_desktop::theme::apply_desktop_theme;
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
        apply_desktop_theme(initial_theme, cx);
        bind_global_keys(cx);
    });
    let app_state = cx.update(|cx| cx.new(|_| AppState::new(store)));
    let app_for_win = app_state.clone();
    let open_task = cx.update(|cx| {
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
    });
    cx.run_until_parked();
    let (handle, shell) = futures::executor::block_on(open_task)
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

    // Verify optical vertical alignment probe returns bounded finite offsets on live OS fonts
    // and compensates tall-ascent CJK fallback metrics relative to pure Latin lines.
    let probe_settings = UiTypographySettings {
        mode: UiFontMode::Custom,
        latin_font_family: Some(lat_a.clone()),
        cjk_font_family: Some(cjk_a.clone()),
    };
    let probe_resolved = resolve_ui_typography(&probe_settings, HostFontPlatform::Linux, &inventory);
    let optical = cx
        .update_window(handle, |_, window, _| {
            qioqio_desktop::theme::probe_optical_text_metrics(&probe_resolved, window)
        })
        .expect("probe optical metrics");
    assert!(optical.latin_offset_em.is_finite());
    assert!(optical.cjk_offset_em.is_finite());
    assert!(
        (-0.08..=0.14).contains(&optical.latin_offset_em),
        "latin optical offset out of bounds: {:?}",
        optical
    );
    assert!(
        (-0.08..=0.16).contains(&optical.cjk_offset_em),
        "cjk optical offset out of bounds: {:?}",
        optical
    );
}

#[cfg(target_os = "linux")]
fn scroll_headless_settings_into_view(
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
    target: &str,
    min_top_y: f32,
    max_bottom_y: f32,
) {
    use gpui_kit::{InputEvent as _, ScrollDelta, ScrollEvent, point, test::TestWindowExt as _};
    let eid = ElementId::Name(target.to_owned().into());
    for _ in 0..24 {
        let b = window.find(eid.clone()).bounds();
        let top = f32::from(b.top());
        let bottom = f32::from(b.bottom());
        if top >= min_top_y && bottom <= max_bottom_y {
            return;
        }
        let delta = if bottom > max_bottom_y {
            -((bottom - max_bottom_y).clamp(80.0, 260.0))
        } else {
            (min_top_y - top).clamp(80.0, 260.0)
        };
        window.dispatch_event(
            ScrollEvent {
                position: point(px(820.0), px(460.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(delta))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    }
}

#[test]
fn ui_font_picker_arrow_reveals_last_font_before_enter() {
    use gpui_kit::test::TestWindowExt as _;
    use qioqio_desktop::theme::{
        UiFontRole, build_font_picker_sections, font_resolver::cached_font_inventory,
    };

    let (mut cx, handle, _, state, _tmp) = launch_real_font_shell(size(px(1440.0), px(1080.0)));
    let (last_index, expected_font) = cx.update(|cx| {
        let fonts = build_font_picker_sections(UiFontRole::Latin, "", &cached_font_inventory(cx));
        let last = fonts.installed.len().min(80).checked_sub(1).expect("installed fonts");
        assert!(last > 12, "the font list must overflow its viewport");
        (last, fonts.installed[last].clone())
    });
    let last_id = ElementId::Name(format!("set-font-picker-inst-{last_index}").into());
    cx.update_window(handle, |_, window, cx| {
        window.click("rail-mode-Settings", cx);
        window.render_frame(cx);
        scroll_headless_settings_into_view(window, cx, "set-ui-latin-font-btn", 100.0, 620.0);
        window.click("set-ui-latin-font-btn", cx);
        window.render_frame(cx);
        window.click("set-font-picker-search", cx);
        window.render_frame(cx);

        let panel = window.find("set-font-picker-panel").bounds();
        assert!(window.find(last_id.clone()).bounds().bottom() > panel.bottom());
        window.press("up", cx);
        window.render_frame(cx);
        let last = window.find(last_id.clone()).bounds();
        assert!(last.top() >= panel.top() && last.bottom() <= panel.bottom(),
            "the highlighted font is still below the list viewport: {last:?} vs {panel:?}");
        let applied = state.read(cx).store.config.ui_typography.latin_font_family.clone();
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("set-font-picker-panel").is_none());
        assert_eq!(state.read(cx).store.config.ui_typography.latin_font_family, applied);

        window.click("set-ui-latin-font-btn", cx);
        window.render_frame(cx);
        assert_eq!(state.read(cx).store.ui_font_picker_focus_index, None);
        window.click("set-font-picker-search", cx);
        window.render_frame(cx);
        window.press("up", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("set-font-picker-panel").is_none());
    }).expect("navigate long font list");
    cx.update(|cx| {
        assert_eq!(state.read(cx).store.config.ui_typography.latin_font_family.as_deref(),
            Some(expected_font.as_str()));
    });
}

#[cfg(target_os = "linux")]
#[test]
fn ui_font_picker_leaves_composition_keys_to_the_input_method() {
    use gpui_kit::{EntityInputHandler as _, test::TestWindowExt as _};

    let (mut cx, handle, shell, state, _tmp) =
        launch_real_font_shell(size(px(1440.0), px(1080.0)));
    cx.update_window(handle, |_, window, cx| {
        window.click("rail-mode-Settings", cx);
        window.render_frame(cx);
        scroll_headless_settings_into_view(window, cx, "set-ui-cjk-font-btn", 100.0, 620.0);
        window.click("set-ui-cjk-font-btn", cx);
        window.render_frame(cx);
        window.click("set-font-picker-search", cx);
        window.render_frame(cx);
        let input = shell.read(cx).font_picker_search_input();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..0), "中文", Some(2..2), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..2));
        });
        window.render_frame(cx);
        window.press("down", cx);
        assert_eq!(state.read(cx).store.ui_font_picker_focus_index, None);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("set-font-picker-panel").is_some());
        assert!(state.read(cx).store.config.ui_typography.cjk_font_family.is_none());

        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..2), "", window, cx);
            assert!(input.marked_text_range(window, cx).is_none());
        });
        window.render_frame(cx);
        window.press("down", cx);
        assert_eq!(state.read(cx).store.ui_font_picker_focus_index, Some(0));
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("set-font-picker-panel").is_none());
        assert!(state.read(cx).store.config.ui_typography.cjk_font_family.is_some());
    }).expect("keep font picker open until composition ends");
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
    assert!(!exists(&mut cx, "set-ui-font-mode-row"));
    assert!(!exists(&mut cx, "set-ui-font-mode-btn"));
    assert_eq!(
        cx.update(|cx| app_state.read(cx).store.config.ui_typography.mode),
        UiFontMode::Custom
    );
    cx.update_window(handle, |_, window, cx| {
        scroll_headless_settings_into_view(window, cx, "set-ui-latin-font-row", 100.0, 520.0);
    })
    .expect("scroll typography rows into view");
    assert!(find(&mut cx, "set-ui-latin-font-row").visible());
    assert!(find(&mut cx, "set-ui-cjk-font-row").visible());
    assert!(find(&mut cx, "set-font-stepper").visible());
    assert!(exists(&mut cx, "set-ui-font-preview"));

    // Scroll down gently so Typography Preview is inside the scroll viewport
    cx.update_window(handle, |_, window, cx| {
        scroll_headless_settings_into_view(window, cx, "set-ui-font-preview", 100.0, 960.0);
    })
    .expect("scroll settings down");
    assert!(find(&mut cx, "set-ui-font-preview").visible());

    // Scroll back up so the Font Picker buttons are visible
    cx.update_window(handle, |_, window, cx| {
        scroll_headless_settings_into_view(window, cx, "set-ui-latin-font-btn", 100.0, 520.0);
    })
    .expect("scroll settings back up");

    // 2. Open Latin Font Picker directly (Custom is default) and select first item independently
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
    assert_eq!(reset_typo.mode, UiFontMode::Custom);
    assert_eq!(reset_typo.latin_font_family, None);
    assert_eq!(reset_typo.cjk_font_family, None);
    assert!((reset_ui_sz - 16.0).abs() < 0.01);
    assert_eq!(reset_code_fam.as_deref(), Some("JetBrains Mono"));
    assert_eq!(
        reset_theme,
        qioqio_desktop::domain::ThemePreference::QioQioCream
    );

    // Back to Workspace: composer draft still intact
    click(&mut cx, "settings-nav-back");
    let draft_now = cx.update(|cx| shell.read(cx).composer_value(cx));
    assert_eq!(draft_now, "Draft preserved across font change");
}

/// Regression (QA-0001 & QA-0002): Escape closes Command Palette even with search text,
/// and closes Composer popovers (`cmp-backend-popover`, `cmp-mode-popover`, `cmp-effort-popover`).
#[gpui_kit::test]
fn ui_escape_closes_command_palette_and_composer_popovers(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);

    // 1. Command Palette with non-empty query closes on first Escape.
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.input(cx, "non-empty-search");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    assert!(!ui.store_read(cx, |s| s.command_palette_open));

    // 2. Command Palette with empty query also closes on first Escape.
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");

    // 3. Composer popovers close on Escape.
    ui.open_agent_picker(cx);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "pop-backend-Native");

    ui.open_permission_picker(cx);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "pop-mode-Act");

    ui.click(cx, "cmp-effort-btn");
    ui.assert_visible(cx, "pop-eff-High");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "pop-eff-High");
}

/// Regression (QA-0003 & QA-0007): Settings English sub-tabs wrap inside viewport at 1024x680
/// and 1440x900, and Diff toolbar controls do not overlap at 1024x680 or 1440x900.
#[gpui_kit::test]
fn ui_responsive_settings_subtabs_and_diff_toolbar_no_overflow(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::i18n::LanguagePreference;

    for (w, h) in [(1024.0_f32, 680.0_f32), (1440.0, 900.0)] {
        let ui = UiDriver::launch_with_size(cx, gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h)));
        ui.store_update(cx, |s| {
            s.set_language(LanguagePreference::EnUs);
            s.apply_preset(PresetId::MultiFileDiffAndCheckpoints);
        });
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(300));
        ui.render(cx);

        // Diff toolbar elements must stay within viewport and non-overlapping.
        let ids = [
            "diff-branch-btn",
            "diff-scope-cycle",
            "diff-toolbar-stat",
            "diff-mode-seg",
            "diff-refresh-btn",
            "diff-commit-btn",
        ];
        for id in ids {
            let b = ui.bounds(cx, id);
            let right = f32::from(b.origin.x) + f32::from(b.size.width);
            assert!(
                f32::from(b.origin.x) >= -1.0 && right <= w + 1.0,
                "{w}x{h}: {id} horizontal bounds [{:?}..{right}] exceeded viewport {w}",
                b.origin.x
            );
        }
        let stat_b = ui.bounds(cx, "diff-toolbar-stat");
        let scope_b = ui.bounds(cx, "diff-scope-cycle");
        assert!(
            f32::from(scope_b.origin.x) + f32::from(scope_b.size.width) <= f32::from(stat_b.origin.x) + 1.0,
            "{w}x{h}: diff-scope-cycle overlaps diff-toolbar-stat"
        );
        let seg_b = ui.bounds(cx, "diff-mode-seg");
        let ref_b = ui.bounds(cx, "diff-refresh-btn");
        assert!(
            f32::from(seg_b.origin.x) + f32::from(seg_b.size.width) <= f32::from(ref_b.origin.x) + 1.0,
            "{w}x{h}: diff-mode-seg overlaps diff-refresh-btn"
        );

        // The settings column starts at the rail's right edge.
        ui.navigate_rail(cx, PrimaryMode::Settings);
        let settings_left = ui.bounds(cx, "sb-rail").right();
        let settings_right = settings_left + px(264.0);
        for label in [
            "General",
            "Environment",
            "Security",
            "Network",
            "Workspace",
            "Advanced",
            "About",
        ] {
            let tab_id = ElementId::Name(format!("subnav-Settings-{label}").into());
            let b = ui.bounds(cx, tab_id);
            assert!(
                b.left() >= settings_left && b.right() <= settings_right && b.right() <= px(w),
                "{w}x{h}: Settings nav item `{label}` {b:?} outside {settings_left:?}..{settings_right:?}"
            );
        }
    }
}

/// Regression (QA-0010): Antigravity reverse-proxy chip exposes a11y disabled semantics and
/// ignores click while preserving the mandatory anti-abuse tooltip copy.
#[gpui_kit::test]
fn ui_antigravity_chip_a11y_disabled_redline(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.add_provider_open = true);
    let chip = "add-prov-tpl-antigravity-reverse-proxy";
    let snap = ui.find(cx, chip);
    assert_eq!(
        snap.disabled(),
        Some(true),
        "blocked Antigravity chip must expose a11y disabled=true"
    );
    let before = ui.store_read(cx, |s| s.add_provider_template);
    ui.click(cx, chip);
    let after = ui.store_read(cx, |s| s.add_provider_template);
    assert_eq!(before, after, "blocked chip click must be a no-op");
    assert_eq!(
        qioqio_desktop::ui::provider_modal::ANTI_ABUSE_TOOLTIP,
        "QioQio 不支持滥用"
    );
}

#[gpui_kit::test]
fn ui_settings_sidebar_search_results_can_be_opened_with_keyboard(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (language, label, query) in [
        (LanguagePreference::EnUs, "subnav-Settings-About", "version"),
        (LanguagePreference::ZhCn, "subnav-设置-关于", "版本"),
    ] {
        let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
        ui.store_update(cx, |s| s.set_language(language));
        ui.click(cx, "rail-mode-Settings");
        ui.click(cx, "settings-nav-search");
        ui.input(cx, query);
        assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), query);
        ui.assert_visible(cx, label);

        ui.press(cx, "tab");
        ui.press(cx, "enter");
        assert_eq!(
            ui.store_read(cx, |s| s.settings_tab),
            SettingsTab::About,
            "the filtered sidebar result must be a native keyboard target ({query})"
        );
        ui.assert_visible(cx, "set-about-version");
    }
}

#[gpui_kit::test]
fn ui_settings_sidebar_search_can_be_cleared_without_leaving_settings(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.click(cx, "rail-mode-Settings");
    ui.store_update(cx, |s| s.settings_tab = SettingsTab::About);
    ui.assert_visible(cx, "set-about-version");
    ui.assert_absent(cx, "clean");
    ui.click(cx, "settings-nav-search");
    ui.input(cx, "nothing-matches-this-query");
    ui.assert_absent(cx, "subnav-Settings-General");
    ui.assert_visible(cx, "clean");
    ui.click(cx, "clean");
    assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), "");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::About);
    ui.assert_visible(cx, "subnav-Settings-General");
    ui.assert_absent(cx, "clean");

    // The native clear control leaves focus in the field.
    ui.input(cx, "version");
    assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), "version");
    ui.assert_visible(cx, "subnav-Settings-About");
}

#[gpui_kit::test]
fn ui_settings_sidebar_search_does_not_leak_across_return_routes(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.store_update(cx, |s| s.create_thread(None, Some("Settings return fixture".into())));
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    assert!(thread.is_some());
    let draft = "尚未发送🙂";
    ui.set_composer_text(cx, draft);
    let back = if cfg!(target_os = "macos") { "cmd-[" } else { "alt-left" };
    for route in ["keyboard", "titlebar", "sidebar"] {
        ui.click(cx, "rail-mode-Settings");
        assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
        ui.assert_visible(cx, "subnav-Settings-General");
        ui.assert_visible(cx, "settings-nav-back");
        ui.assert_absent(cx, "hdr-page-back");
        ui.assert_absent(cx, "clean");
        ui.click(cx, "settings-nav-search");
        ui.input(cx, "version");
        ui.assert_absent(cx, "subnav-Settings-General");
        ui.click(cx, "subnav-Settings-About");
        assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), "version");

        match route {
            "keyboard" => ui.press(cx, back),
            "titlebar" => {
                ui.click(cx, "sb-collapse");
                ui.click(cx, "hdr-open-sb");
                assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), "version");
                ui.click(cx, "sb-collapse");
                ui.assert_absent(cx, "settings-nav-back");
                ui.assert_visible(cx, "hdr-page-back");
                ui.click(cx, "hdr-page-back");
                ui.store_update(cx, |s| s.sidebar_open = true);
            }
            _ => ui.click(cx, "settings-nav-back"),
        }
        assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
        assert_eq!(ui.store_read(cx, |s| s.settings_search_query.clone()), "", "{route}");
        assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), thread, "{route}");
        assert_eq!(ui.composer_text(cx), draft, "{route}");
    }

    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "subnav-Settings-General");
    ui.assert_absent(cx, "clean");
}

#[gpui_kit::test]
fn ui_settings_keyboard_back_from_empty_search_restores_conversation_draft(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    ui.store_update(cx, |s| s.create_thread(None, Some("Settings search fixture".into())));
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone()).expect("active test thread");
    let draft = "未发草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    ui.press(cx, "end");

    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "subnav-设置-通用");
    ui.click(cx, "settings-nav-search");
    ui.input(cx, "不匹配的设置项zzq");
    assert_eq!(
        ui.store_read(cx, |s| s.settings_search_query.clone()),
        "不匹配的设置项zzq"
    );
    ui.assert_absent(cx, "subnav-设置-通用");
    ui.assert_visible(cx, "clean");

    let back = if cfg!(target_os = "macos") { "cmd-[" } else { "alt-left" };
    ui.press(cx, back);
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), Some(thread));
    assert_eq!(ui.composer_text(cx), draft);
    assert!(ui.store_read(cx, |s| s.settings_search_query.is_empty()));
    ui.press(cx, "x");
    assert_eq!(ui.composer_text(cx), format!("{draft}x"));

    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "subnav-设置-通用");
    ui.assert_absent(cx, "clean");
}

#[gpui_kit::test]
fn ui_settings_about_tab_displays_version_and_sidebar_omits_it(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::i18n::LanguagePreference;

    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    assert!(
        ui.bounds(cx, "rail-mode-Settings").size.width >= px(40.0)
            && ui.bounds(cx, "rail-mode-Settings").right() <= ui.bounds(cx, "sb-rail").right(),
        "Settings should have a comfortable hit area within the navigation rail"
    );
    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "settings-nav-search");
    ui.click(cx, ElementId::Name("subnav-Settings-About".into()));
    assert_eq!(
        ui.store_read(cx, |s| s.settings_tab),
        SettingsTab::About
    );
    ui.assert_visible(cx, "set-about-version");
    ui.assert_visible(cx, "set-about-copy-version");

    // Search filters vertical settings navigation cleanly
    ui.store_update(cx, |s| s.settings_search_query = "version".into());
    ui.assert_visible(cx, ElementId::Name("subnav-Settings-About".into()));
    ui.assert_absent(cx, ElementId::Name("subnav-Settings-General".into()));
    ui.store_update(cx, |s| s.settings_search_query.clear());

    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    let zh_about = ElementId::Name("subnav-设置-关于".into());
    ui.assert_visible(cx, zh_about.clone());
    ui.click(cx, zh_about);
    ui.assert_visible(cx, "set-about-version");

    // Collapsing Settings keeps distinct controls for reopening the sidebar
    // or leaving Settings. The unified titlebar must not lose either one.
    ui.assert_absent(cx, "hdr-page-back");
    ui.assert_absent(cx, "hdr-open-sb");
    ui.click(cx, "sb-collapse");
    ui.assert_visible(cx, "hdr-page-back");
    ui.assert_visible(cx, "hdr-open-sb");
    ui.click(cx, "hdr-open-sb");
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::About);
    ui.assert_absent(cx, "hdr-open-sb");
    ui.click(cx, "settings-nav-back");
    assert_eq!(
        ui.store_read(cx, |s| s.primary_mode),
        PrimaryMode::Workspace
    );
    ui.assert_visible(cx, "rail-mode-Settings");
}

#[gpui_kit::test]
fn ui_worktree_badge_deduplicated_to_single_composer_control(cx: &mut TestAppContext) {
    // 1. Empty new thread bound to a real Git checkout: TitleBar duplicate is removed; unified
    // Branch & Worktree Switcher lives in the Composer Top Context Shelf (and Summary Panel is hidden).
    let git_dir = tempfile::TempDir::new().expect("temp git repo");
    std::fs::create_dir_all(git_dir.path().join(".git")).expect("create .git marker");
    let ui = UiDriver::launch_empty_thread(cx);
    let git_root = git_dir.path().to_string_lossy().into_owned();
    ui.store_update(cx, |s| {
        if let Some(pid) = s.active_thread().map(|t| t.project_id.clone())
            && let Some(p) = s.projects.iter_mut().find(|p| p.id == pid)
        {
            p.root_path = git_root.clone();
            if p.default_branch.trim().is_empty() {
                p.default_branch = "main".to_owned();
            }
        }
    });
    ui.render(cx);
    ui.assert_absent(cx, "hdr-branch-badge");
    ui.assert_absent(cx, "summary-branch-row");
    ui.assert_visible(cx, "cmp-workspace-shelf");
    ui.assert_visible(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-git-actions-btn");

    ui.click(cx, "cmp-branch-badge");
    assert!(
        ui.store_read(cx, |s| s.branch_switcher_open),
        "clicking cmp-branch-badge should open the unified Branch & Worktree Switcher popover"
    );
    ui.assert_visible(cx, "cmp-branch-switcher-panel");

    // Clicking the shelf `...` Git actions button opens the full Git modal (Commit / Push / PR)
    ui.click(cx, "cmp-git-actions-btn");
    assert!(
        ui.store_read(cx, |s| s.git_modal_open),
        "clicking cmp-git-actions-btn should open the Git modal"
    );
    ui.assert_visible(cx, "git-modal-close");
    ui.click(cx, "git-modal-close");
    assert!(
        !ui.store_read(cx, |s| s.git_modal_open),
        "closing the Git modal should clear git_modal_open"
    );

    // 2. Once a conversation has started: Top Context Shelf is hidden & locked,
    // while Branch / Worktree identity surfaces inside the floating Summary Panel.
    ui.seed_completed_turn(cx, "Start the implementation", "Working on the changes.");
    ui.render(cx);
    ui.assert_absent(cx, "cmp-workspace-shelf");
    ui.assert_absent(cx, "cmp-env-trigger");
    ui.assert_absent(cx, "cmp-project-trigger");
    ui.assert_absent(cx, "cmp-branch-badge");
    ui.assert_absent(cx, "cmp-git-actions-btn");
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "summary-branch-row");

    // Clicking summary-branch-row opens GitModal for Commit / Push / PR / Worktree Merge.
    ui.click(cx, "summary-branch-row");
    assert!(
        ui.store_read(cx, |s| s.git_modal_open),
        "clicking summary-branch-row should open the Git modal"
    );
    ui.assert_visible(cx, "git-modal-close");
    ui.click(cx, "git-modal-close");
    assert!(!ui.store_read(cx, |s| s.git_modal_open));
}

#[gpui_kit::test]
fn ui_terminal_drawer_connects_real_pty_and_runs_shell_command(cx: &mut TestAppContext) {
    use qioqio_desktop::infra::terminal::PtyStatus;

    let ui = UiDriver::launch(cx);
    // Even on preset workspace with synthetic `~/workspace/qioqio-harness`, opening the terminal
    // must attach a real OS PTY shell instead of staying in demo mode.
    ui.click(cx, "hdr-term");
    ui.render(cx);
    ui.assert_visible(cx, "alacritty-grid-viewport");
    ui.assert_visible(cx, "term-add-tab");
    ui.assert_visible(cx, "term-drawer-hide");
    ui.assert_absent(cx, "term-pty-status");
    ui.assert_absent(cx, "term-ctrl-c");
    ui.assert_absent(cx, "term-clear");
    ui.assert_absent(cx, "term-restart-pty");

    let (has_pty, status, cwd) = ui.store_read(cx, |s| {
        let term = &s.terminals[s.active_terminal_idx];
        (term.has_live_pty(), term.pty_status(), term.cwd.clone())
    });
    assert!(has_pty, "opening terminal drawer must attach a live OS PTY");
    assert!(
        matches!(status, PtyStatus::Running { .. }),
        "expected Running PTY status, got {status:?}"
    );
    assert!(
        std::path::Path::new(&cwd).is_dir(),
        "PTY cwd must resolve to a real directory on disk, got `{cwd}`"
    );

    // The full marker is not in the input, so terminal echo cannot pass the assertion.
    ui.app_state.update(cx, |s, cx| {
        s.run_terminal_command_live("printf '%s_%s\\n' QIOQIO_REAL PTY_UI_OK".into(), cx);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut saw_output = false;
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        ui.render(cx);
        let snap = ui.store_read(cx, |s| {
            s.terminals[s.active_terminal_idx].plain_text_snapshot()
        });
        if snap.contains("QIOQIO_REAL_PTY_UI_OK") {
            saw_output = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let final_snap = ui.store_read(cx, |s| {
        s.terminals[s.active_terminal_idx].plain_text_snapshot()
    });
    assert!(
        saw_output,
        "expected real PTY stdout inside alacritty grid, snapshot was:\n{final_snap}"
    );
    assert!(
        !final_snap.contains("demo shell"),
        "real PTY output must never contain fake demo shell banner:\n{final_snap}"
    );
}

/// Generates a valid uncompressed RGBA PNG of arbitrary `(width, height)` for real GPUI image decode tests.
fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(payload);
        let mut crc_in = Vec::with_capacity(4 + payload.len());
        crc_in.extend_from_slice(&kind);
        crc_in.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    }

    // Raw PNG scanlines: filter byte (0) + width * 4 RGBA bytes per row
    let mut row = Vec::with_capacity(1 + (width as usize) * 4);
    row.push(0);
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row.len() * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    // Minimal valid zlib stream using uncompressed DEFLATE blocks (max 65535 bytes/block)
    let mut zlib = vec![0x78, 0x01];
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_chunk(&mut png, *b"IHDR", &ihdr);
    push_chunk(&mut png, *b"IDAT", &zlib);
    push_chunk(&mut png, *b"IEND", &[]);
    png
}

#[gpui_kit::test]
fn ui_attachment_preview_escape_and_close_preserve_unsent_draft(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, ExternalPaths, FileDropEvent, InputEvent as _};
    use qioqio_desktop::domain::ContextChipKind;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let draft = "未发送的草稿🙂";
    ui.set_composer_text(cx, draft);
    let tmp = tempfile::tempdir().expect("tempdir for dropped attachments");

    // Create a real tall portrait PNG (60x240, 1:4 ratio) and a Rust source file on disk.
    let img_path = tmp.path().join("tall_portrait.png");
    let png_bytes = make_solid_png(60, 240, [0x24, 0x68, 0xA8, 0xFF]);
    std::fs::write(&img_path, &png_bytes).expect("write tall png");

    let rs_path = tmp.path().join("hello.rs");
    std::fs::write(&rs_path, "fn main() {\n    println!(\"hello attachment\");\n}\n")
        .expect("write rs");

    // 1. Dispatch OS ExternalPaths drag-and-drop directly onto `cmp-card`.
    let card_bounds = ui.bounds(cx, "cmp-card");
    let drop_pos = card_bounds.center();
    let dropped_paths = ExternalPaths([img_path.clone(), rs_path.clone()].into_iter().collect());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: drop_pos,
                paths: dropped_paths,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            FileDropEvent::Submit { position: drop_pos }.to_platform_input(),
            cx,
        );
    })
    .expect("dispatch file drop onto composer");
    cx.run_until_parked();
    ui.render(cx);

    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    assert_eq!(chips.len(), 2, "expected both dropped files to attach");
    let img_chip = chips
        .iter()
        .find(|c| c.kind == ContextChipKind::Image && c.label == "tall_portrait.png")
        .expect("dropped PNG must classify as ContextChipKind::Image")
        .clone();
    let rs_chip = chips
        .iter()
        .find(|c| c.kind == ContextChipKind::File && c.label == "hello.rs")
        .expect("dropped .rs file must classify as ContextChipKind::File")
        .clone();

    let img_att_id = ElementId::Name(format!("cmp-att-{}", img_chip.id).into());
    let rs_att_id = ElementId::Name(format!("cmp-att-{}", rs_chip.id).into());
    ui.assert_visible(cx, img_att_id.clone());
    ui.assert_visible(cx, rs_att_id.clone());

    let select_all = if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" };
    ui.focus_composer(cx);
    ui.click(cx, img_att_id.clone());
    ui.assert_visible(cx, "att-preview-image");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(ui.composer_text(cx), draft);
    ui.press(cx, select_all);
    ui.input(cx, "按 Esc 后继续🙂");
    let draft = "按 Esc 后继续🙂";
    assert_eq!(ui.composer_text(cx), draft);

    ui.click(cx, rs_att_id.clone());
    ui.assert_visible(cx, "att-preview-code");
    ui.click(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(ui.composer_text(cx), draft);
    ui.press(cx, select_all);
    ui.input(cx, "点关闭后继续🙂");
    assert_eq!(ui.composer_text(cx), "点关闭后继续🙂");
    ui.assert_visible(cx, img_att_id);
    ui.assert_visible(cx, rs_att_id);
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 2);
    assert!(!ui.store_read(cx, |s| s.active_timeline().iter().any(|item| matches!(item, TimelineItem::UserMessage { .. }))));
}

/// Verifies OS file drag-and-drop onto the composer, bounded inline image/file thumbnails (even for
/// tall portrait screenshots), pure minimal image lightbox (only enlarged image + close button),
/// code preview modal, removal without triggering preview, attachment-only submission, and clicking
/// sent timeline thumbnails to preview.
#[gpui_kit::test]
fn ui_composer_drag_drop_attachments_and_preview(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, ExternalPaths, FileDropEvent, InputEvent as _};
    use qioqio_desktop::domain::ContextChipKind;

    let ui = UiDriver::launch_empty_thread(cx);
    let tmp = tempfile::tempdir().expect("tempdir for dropped attachments");

    // Create a real tall portrait PNG (60x240, 1:4 ratio) and a Rust source file on disk.
    let img_path = tmp.path().join("tall_portrait.png");
    let png_bytes = make_solid_png(60, 240, [0x24, 0x68, 0xA8, 0xFF]);
    std::fs::write(&img_path, &png_bytes).expect("write tall png");

    let rs_path = tmp.path().join("hello.rs");
    std::fs::write(&rs_path, "fn main() {\n    println!(\"hello attachment\");\n}\n")
        .expect("write rs");

    // 1. Dispatch OS ExternalPaths drag-and-drop directly onto `cmp-card`.
    let card_bounds = ui.bounds(cx, "cmp-card");
    let drop_pos = card_bounds.center();
    let dropped_paths = ExternalPaths([img_path.clone(), rs_path.clone()].into_iter().collect());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position: drop_pos,
                paths: dropped_paths,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            FileDropEvent::Submit { position: drop_pos }.to_platform_input(),
            cx,
        );
    })
    .expect("dispatch file drop onto composer");
    cx.run_until_parked();
    ui.render(cx);

    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    assert_eq!(chips.len(), 2, "expected both dropped files to attach");
    let img_chip = chips
        .iter()
        .find(|c| c.kind == ContextChipKind::Image && c.label == "tall_portrait.png")
        .expect("dropped PNG must classify as ContextChipKind::Image")
        .clone();
    let rs_chip = chips
        .iter()
        .find(|c| c.kind == ContextChipKind::File && c.label == "hello.rs")
        .expect("dropped .rs file must classify as ContextChipKind::File")
        .clone();

    let img_att_id = ElementId::Name(format!("cmp-att-{}", img_chip.id).into());
    let rs_att_id = ElementId::Name(format!("cmp-att-{}", rs_chip.id).into());
    let rs_rm_id = ElementId::Name(format!("chip-rm-{}", rs_chip.id).into());
    ui.assert_visible(cx, img_att_id.clone());
    ui.assert_visible(cx, rs_att_id.clone());

    // Tall portrait thumbnail must stay strictly bounded to its ~62x62px square frame and never overflow onto textarea.
    let thumb_bounds = ui.bounds(cx, img_att_id.clone());
    assert!(
        f32::from(thumb_bounds.size.width) <= 64.0 && f32::from(thumb_bounds.size.height) <= 64.0,
        "tall image thumbnail overflowed composer slot: {:?}",
        thumb_bounds.size
    );

    // 2. Click image thumbnail -> opens minimal pure image lightbox (ONLY enlarged image + close button).
    ui.click(cx, img_att_id);
    cx.run_until_parked();
    ui.render(cx);
    ui.assert_visible(cx, "att-preview-modal");
    ui.assert_visible(cx, "att-preview-image");
    ui.assert_visible(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-copy-path");
    ui.assert_absent(cx, "att-preview-remove");
    let zoomed = ui.bounds(cx, "att-preview-image");
    assert!(
        f32::from(zoomed.size.height) > f32::from(zoomed.size.width)
            && f32::from(zoomed.size.height) <= 840.0
            && f32::from(zoomed.size.width) <= 1200.0,
        "enlarged tall image must keep tall aspect ratio and stay within viewport, got {:?}",
        zoomed.size
    );
    ui.press(cx, "escape");
    ui.assert_absent(cx, "att-preview-modal");

    // 3. Click Rust file card -> opens code preview modal; close button closes it.
    ui.click(cx, rs_att_id);
    ui.assert_visible(cx, "att-preview-modal");
    ui.assert_visible(cx, "att-preview-code");
    ui.click(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-modal");

    // 4. Click remove (`chip-rm-*`) on `.rs` card -> removes chip without opening preview modal.
    ui.click(cx, rs_rm_id);
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 1);

    // 5. Submit with empty text + remaining tall image attachment -> sends message with bounded thumbnail in timeline.
    ui.click(cx, "cmp-send-circle");
    cx.run_until_parked();
    ui.render(cx);
    assert!(
        ui.store_read(cx, |s| s.composer_chips.is_empty()),
        "sending attachment-only prompt must consume composer_chips"
    );
    let sent_user_msg = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::UserMessage { id, chips, .. } => Some((id.clone(), chips.clone())),
                _ => None,
            })
            .expect("sent UserMessage with image attachment")
    });
    assert_eq!(sent_user_msg.1.len(), 1);
    assert_eq!(sent_user_msg.1[0].kind, ContextChipKind::Image);

    // 6. Sent timeline thumbnail stays bounded (~52x52px) and opens pure lightbox on click.
    let timeline_thumb_id = ElementId::Name(
        format!("usr-att-{}-{}", sent_user_msg.0, sent_user_msg.1[0].id).into(),
    );
    ui.assert_visible(cx, timeline_thumb_id.clone());
    let tl_thumb_bounds = ui.bounds(cx, timeline_thumb_id.clone());
    assert!(
        f32::from(tl_thumb_bounds.size.width) <= 54.0
            && f32::from(tl_thumb_bounds.size.height) <= 54.0,
        "tall image thumbnail overflowed sent message bubble: {:?}",
        tl_thumb_bounds.size
    );
    ui.click(cx, timeline_thumb_id);
    ui.assert_visible(cx, "att-preview-modal");
    ui.assert_visible(cx, "att-preview-image");
    ui.assert_visible(cx, "att-preview-close");
    ui.click(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-modal");
}

/// Verifies the redesigned compact fixed-height Model Picker & unified cross-agent model pool:
/// 1. Brand icons render on rows under `All`/`Favorites` and are HIDDEN when filtered by a provider.
/// 2. The list viewport stays locked to exactly 6 compact rows (0px height jump across All / OpenAI /
///    Favorites (empty) / Zhipu).
/// 3. QioQio (Native) sees Codex OAuth, ZCode configured API providers, AND ZCode ACP account models
///    (`account:bigmodel-individual-coding-plan\GLM-5.3-Flash` with clean label `GLM-5.3-Flash`),
///    while Antigravity stays strictly isolated and never leaks into other agents.
/// 4. Non-Antigravity ACP agents (e.g. Claude Code / Codex) see both their own ACP models and the
///    unified Gateway pool.
#[gpui_kit::test]
fn ui_model_picker_compact_fixed_height_filtered_icons_and_cross_agent_pool(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::state::{AcpConfigChoice, AcpDynamicConfigOption};
    use qioqio_desktop::ui::composer::assemble_model_picker_catalog;

    let ui = UiDriver::launch_empty_thread(cx);

    ui.store_update(cx, |s| {
        s.live_subscriptions.push(
            serde_json::from_value(serde_json::json!({
                "id": "codex-chatgpt-oauth",
                "providerId": "openai",
                "adapterId": "openai_chatgpt",
                "label": "Codex / ChatGPT OAuth (plus)",
                "enabled": true,
                "authMethod": "oauth_pkce",
                "authStatus": "active",
                "availability": "available",
                "health": "ok",
                "tokenStored": true,
                "accountIdentity": "5mgvs7z54r-raw-uuid-should-not-bloat",
                "planType": "plus",
                "availableModels": ["gpt-6-luna", "gpt-5.4", "gpt-5.3-codex", "gpt-5.2-codex"],
                "discoveredModels": [],
                "createdAt": 0.0,
                "updatedAt": 0.0
            }))
            .expect("codex subscription"),
        );
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "zcode-deepseek".to_owned(),
            name: "DeepSeek (ZCode)".to_owned(),
            base_url: "https://api.deepseek.com/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["deepseek-chat".to_owned(), "deepseek-reasoner".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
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
            discovered_models: Some(vec!["claude-sonnet-4-6".to_owned(), "claude-opus-4-6".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
        // Probed ZCode ACP account model + Antigravity ACP model
        s.record_acp_capabilities(
            "acp:zcode",
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some(
                    "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                ),
                choices: vec![AcpConfigChoice {
                    value: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    label: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    group: None,
                    description: None,
                    meta: None,
                }],
            }],
        );
        s.record_acp_capabilities(
            "acp:antigravity",
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some("antigravity-internal-only".to_owned()),
                choices: vec![AcpConfigChoice {
                    value: "antigravity-internal-only".to_owned(),
                    label: "Antigravity Official".to_owned(),
                    group: None,
                    description: None,
                    meta: None,
                }],
            }],
        );
    });

    // 1. Native (QioQio) catalog includes Codex OAuth + ZCode API + disabled ZCode ACP-only model under `acp:zcode`, NEVER Antigravity
    let native_rows = ui.store_read(cx, assemble_model_picker_catalog);
    assert!(native_rows.iter().any(|r| r.id == "gpt-5.4" && !r.is_disabled()));
    assert!(native_rows.iter().any(|r| r.id == "deepseek-reasoner" && !r.is_disabled()));
    let zcode_acc_row = native_rows
        .iter()
        .find(|r| r.id == "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash")
        .expect("QioQio must list ZCode ACP-only model as disabled with switch hint");
    assert_eq!(zcode_acc_row.label, "GLM-5.3-Flash");
    assert_eq!(
        zcode_acc_row.provider_key, "acp:zcode",
        "ZCode ACP-only model must live under external agent rail `acp:zcode`, never polluting `zhipu`"
    );
    assert_eq!(
        zcode_acc_row.requires_agent_switch,
        Some(AgentBackend::AcpZcode),
        "ACP-only model must require switching to ZCode under QioQio agent"
    );
    assert!(zcode_acc_row.is_disabled());
    assert!(
        zcode_acc_row.tooltip_detail.contains("ZCode"),
        "hover tooltip must instruct switching to ZCode, got: {}",
        zcode_acc_row.tooltip_detail
    );
    assert!(
        !native_rows.iter().any(|r| r.id == "antigravity-internal-only"),
        "Antigravity models must NEVER leak into QioQio"
    );

    // 1b. Default `All` view under QioQio shows only currently usable models (no locked ACP spam)
    let default_all = ui.store_read(cx, qioqio_desktop::ui::composer::filtered_model_picker_rows);
    assert!(default_all.iter().all(|r| !r.is_disabled()));
    assert!(!default_all.iter().any(|r| r.id == zcode_acc_row.id));

    // 2. Open Model Picker: upper rail has ONLY usable vendors (no empty/all-gray Zhipu),
    //    lower pinned rail has external agent `mdl-rail-acp-zcode`
    ui.open_model_picker(cx);
    ui.assert_visible(cx, "mdl-picker-list-viewport");
    ui.assert_visible(cx, "mdl-rail-openai");
    ui.assert_absent(cx, "mdl-rail-zhipu");
    ui.assert_visible(cx, "mdl-rail-deepseek");
    ui.assert_visible(cx, "mdl-rail-external-agents");
    ui.assert_visible(cx, "mdl-rail-acp-zcode");
    ui.assert_visible(cx, "mdl-row-icon-pop-cat-mdl-0");
    let h_all = f32::from(ui.bounds(cx, "mdl-picker-list-viewport").size.height);

    // 2b. Click lower external agent `ZCode`: shows switch banner + disabled row; viewport height stays locked
    ui.click(cx, "mdl-rail-acp-zcode");
    ui.assert_visible(cx, "mdl-ext-agent-banner");
    ui.assert_visible(cx, "mdl-ext-agent-switch");
    ui.assert_visible(cx, "mdl-switch-hint-0");
    let h_ext = f32::from(ui.bounds(cx, "mdl-picker-list-viewport").size.height);
    assert!(
        (h_all - h_ext).abs() < 1.0,
        "picker viewport height jumped between All ({h_all}) and External Agent ({h_ext})"
    );
    let disabled_snap = ui.find(cx, "pop-cat-mdl-0");
    assert_eq!(
        disabled_snap.disabled(),
        Some(true),
        "ZCode ACP-only model row must expose a11y disabled=true under QioQio agent"
    );
    let model_before_disabled_click = ui.store_read(cx, |s| {
        s.active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_else(|| s.config.default_model_id.clone())
    });
    ui.click(cx, "pop-cat-mdl-0");
    assert_eq!(
        ui.store_read(cx, |s| {
            s.active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| s.config.default_model_id.clone())
        }),
        model_before_disabled_click,
        "clicking a disabled ACP-only model under QioQio must be a no-op"
    );
    assert!(
        ui.store_read(cx, |s| s.model_picker_open),
        "clicking a disabled model row must not dismiss the picker"
    );

    // Typing and Enter hit the actual search field, not the background Composer.
    ui.click(cx, "cmp-model-panel");
    ui.input(cx, "GLM");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_query.clone()), "GLM");
    ui.press(cx, "enter");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::Native,
    );
    assert_eq!(
        ui.store_read(cx, |s| {
            s.active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| s.config.default_model_id.clone())
        }),
        model_before_disabled_click,
    );
    ui.click(cx, "mdl-search-clear");

    // 3. Filter by OpenAI: right-side row brand icons disappear, height stays strictly identical
    ui.click(cx, "mdl-rail-openai");
    ui.assert_absent(cx, "mdl-ext-agent-banner");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "mdl-row-icon-pop-cat-mdl-0");
    let h_openai = f32::from(ui.bounds(cx, "mdl-picker-list-viewport").size.height);
    assert!(
        (h_all - h_openai).abs() < 1.0,
        "picker viewport height jumped between All ({h_all}) and OpenAI ({h_openai})"
    );

    // 4. Filter by empty Favorites: height stays strictly identical (zero jump on 0 rows!)
    ui.click(cx, "mdl-rail-favorites");
    let h_fav_empty = f32::from(ui.bounds(cx, "mdl-picker-list-viewport").size.height);
    assert!(
        (h_all - h_fav_empty).abs() < 1.0,
        "picker viewport height jumped on empty Favorites ({h_fav_empty} vs {h_all})"
    );

    // 4b. Click lower external agent `ZCode` then one-click `Switch →`: switches agent to ZCode,
    //     removes external banner/rail, and unlocks ZCode's native model immediately!
    ui.click(cx, "mdl-rail-acp-zcode");
    ui.assert_visible(cx, "mdl-ext-agent-switch");
    ui.click(cx, "mdl-ext-agent-switch");
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::AcpZcode
    );
    ui.assert_absent(cx, "mdl-ext-agent-banner");
    ui.assert_absent(cx, "mdl-rail-external-agents");
    ui.assert_visible(cx, "mdl-rail-acp-zcode");
    ui.assert_visible(cx, "pop-acp-mdl-0");
    let zcode_rows = ui.store_read(cx, assemble_model_picker_catalog);
    let zcode_live = zcode_rows
        .iter()
        .find(|r| r.id == "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash")
        .expect("ZCode agent must include its own live ACP model");
    assert!(!zcode_live.is_disabled());
    assert_eq!(zcode_live.requires_agent_switch, None);

    // 5. Switch to Claude Code ACP: sees Gateway unified pool (Codex + ZCode) AND never Antigravity
    ui.store_update(cx, |s| {
        s.active_agent_backend = AgentBackend::AcpClaudeCode;
        s.model_picker_provider = None;
    });
    let claude_rows = ui.store_read(cx, assemble_model_picker_catalog);
    assert!(claude_rows.iter().any(|r| r.id == "gpt-5.4"));
    assert!(claude_rows.iter().any(|r| r.id == "deepseek-reasoner"));
    assert!(!claude_rows.iter().any(|r| r.id == "antigravity-internal-only"));
    assert!(
        claude_rows.iter().any(|row| row.id == zcode_acc_row.id
            && row.requires_agent_switch == Some(AgentBackend::AcpZcode)),
        "another ACP agent can discover a previously probed ZCode model without selecting it"
    );
    ui.store_update(cx, |s| s.model_picker_query = "GLM-5.3-Flash".into());
    let matches = ui.store_read(cx, qioqio_desktop::ui::composer::filtered_model_picker_rows);
    assert!(matches.iter().any(|r| r.id == zcode_acc_row.id && r.is_disabled()));
    ui.store_update(cx, |s| s.model_picker_query.clear());

    // 6. Switch to Antigravity ACP: strictly isolated to official `agy acp` models only
    ui.store_update(cx, |s| {
        s.active_agent_backend = AgentBackend::AcpAntigravity;
        s.model_picker_provider = None;
    });
    let agy_rows = ui.store_read(cx, assemble_model_picker_catalog);
    assert_eq!(agy_rows.len(), 1);
    assert_eq!(agy_rows[0].id, "antigravity-internal-only");
    ui.close_model_picker(cx);
}

#[gpui_kit::test]
fn ui_simplified_timeline_streaming_thinking_and_clean_footer(cx: &mut gpui_kit::TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.insert(
            tid,
            vec![
                TimelineItem::UserMessage {
                    id: "u-wait".to_owned(),
                    text: "hi".to_owned(),
                    chips: Vec::new(),
                    timestamp: "18:30".to_owned(),
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: "t-wait".to_owned(),
                    model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    agent_backend: Some(AgentBackend::Native),
                    participant: None,
                    task_worktree_id: None,
                    thinking: None,
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: String::new(),
                    segments: Vec::new(),
                    is_streaming: true,
                    duration_ms: 0,
                    tokens_in: 0,
                    tokens_out: 0,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                },
            ],
        );
    });

    // 1. Waiting for first chunk: single quiet status, NO premature footer or empty thinking block
    ui.assert_visible(cx, "stream-status-t-wait");
    ui.assert_absent(cx, "think-hdr-t-wait");
    ui.assert_absent(cx, "copy-turn-t-wait");
    ui.assert_absent(cx, "fork-turn-t-wait");
    ui.assert_absent(cx, "turn-meta-t-wait");

    // 2. Completed turns: legacy `"正在思考..."` omitted; real thinking collapsed & toggleable; footer clean
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.insert(
            tid,
            vec![
                TimelineItem::UserMessage {
                    id: "u-done-1".to_owned(),
                    text: "hi".to_owned(),
                    chips: Vec::new(),
                    timestamp: "18:30".to_owned(),
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: "t-done-1".to_owned(),
                    model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    agent_backend: Some(AgentBackend::Native),
                    participant: None,
                    task_worktree_id: None,
                    thinking: Some(qioqio_desktop::domain::ThinkingBlock {
                        text: "正在思考...".to_owned(),
                        duration_ms: 0,
                        expanded: true,
                        is_active: false,
                    }),
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: "Hi! How can I help you today?".to_owned(),
                    segments: Vec::new(),
                    is_streaming: false,
                    duration_ms: 920,
                    tokens_in: 13_200,
                    tokens_out: 80,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                },
                TimelineItem::UserMessage {
                    id: "u-done-2".to_owned(),
                    text: "what's the time".to_owned(),
                    chips: Vec::new(),
                    timestamp: "18:31".to_owned(),
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: "t-done-2".to_owned(),
                    model_id: "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
                    agent_backend: Some(AgentBackend::Native),
                    participant: None,
                    task_worktree_id: None,
                    thinking: Some(qioqio_desktop::domain::ThinkingBlock {
                        text: "正在思考...The user asks for the current time.".to_owned(),
                        duration_ms: 1_240,
                        expanded: false,
                        is_active: false,
                    }),
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: "It's 6:31:18 PM (18:31:18) CST.".to_owned(),
                    segments: Vec::new(),
                    is_streaming: false,
                    duration_ms: 2_410,
                    tokens_in: 26_000,
                    tokens_out: 108,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                },
            ],
        );
    });

    ui.assert_absent(cx, "think-hdr-t-done-1");
    ui.hover(cx, "turn-meta-t-done-1");
    ui.assert_visible(cx, "copy-turn-t-done-1");
    ui.assert_visible(cx, "fork-turn-t-done-1");
    ui.assert_visible(cx, "turn-meta-t-done-1");
    ui.assert_absent(cx, "turn-tok-t-done-1");

    ui.assert_visible(cx, "think-hdr-t-done-2");
    ui.assert_visible(cx, "turn-meta-t-done-2");
    ui.click(cx, "think-hdr-t-done-2");
    let expanded = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|i| match i {
                TimelineItem::AssistantTurn {
                    id,
                    thinking: Some(tb),
                    ..
                } if id == "t-done-2" => Some(tb.expanded),
                _ => None,
            })
            .unwrap_or(false)
    });
    assert!(expanded, "clicking collapsed think-hdr must expand reasoning");

    // 3. Single-line Agent Switcher popover still renders cleanly
    ui.open_agent_picker(cx);
    ui.assert_visible(cx, "pop-backend-Native");
    ui.assert_visible(cx, "pop-backend-AcpClaudeCode");
    ui.assert_visible(cx, "pop-backend-AcpZcode");
}

#[gpui_kit::test]
fn ui_tool_disclosure_interleaved_and_terminal_card(cx: &mut gpui_kit::TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::{ToolKind, ToolStatus, TurnSegment, WorkLogEntry};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.insert(
            tid,
            vec![
                TimelineItem::UserMessage {
                    id: "u-tool-1".to_owned(),
                    text: "运行测试".to_owned(),
                    chips: Vec::new(),
                    timestamp: "19:50".to_owned(),
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: "t-tool-1".to_owned(),
                    model_id: "claude-sonnet-4-6".to_owned(),
                    agent_backend: Some(AgentBackend::Native),
                    participant: None,
                    task_worktree_id: None,
                    thinking: None,
                    work_log: vec![
                        WorkLogEntry {
                            id: "e-read".to_owned(),
                            kind: ToolKind::Read,
                            title: "read".to_owned(),
                            target: "crates/desktop/src/ui/messages_timeline/turns.rs".to_owned(),
                            status: ToolStatus::Success,
                            duration_ms: 48,
                            summary: String::new(),
                            detail_output: "fn render_assistant_turn()".to_owned(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        },
                        WorkLogEntry {
                            id: "e-cmd".to_owned(),
                            kind: ToolKind::Bash,
                            title: "Run QA timeline, composer, and navigation tests".to_owned(),
                            target: "cargo test --locked -p qioqio-desktop --test qa_audit_timeline".to_owned(),
                            status: ToolStatus::Success,
                            duration_ms: 12_400,
                            summary: String::new(),
                            detail_output: "cargo test: 38 passed (3 suites, 490.09s)".to_owned(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: None,
                        },
                    ],
                    work_log_collapsed: true,
                    markdown: "测试已拆分为单套件执行。\n所有回归测试全部通过。".to_owned(),
                    segments: vec![
                        TurnSegment::Markdown {
                            id: "md-0".to_owned(),
                            text: "测试已拆分为单套件执行。".to_owned(),
                        },
                        TurnSegment::ToolGroup {
                            id: "grp-1".to_owned(),
                            entry_ids: vec!["e-read".to_owned()],
                            collapsed: true,
                        },
                        TurnSegment::Markdown {
                            id: "md-2".to_owned(),
                            text: "继续运行 QA 时间线、输入框与导航回归套件。".to_owned(),
                        },
                        TurnSegment::ToolGroup {
                            id: "grp-3".to_owned(),
                            entry_ids: vec!["e-cmd".to_owned()],
                            collapsed: true,
                        },
                    ],
                    is_streaming: false,
                    duration_ms: 14_200,
                    tokens_in: 4_800,
                    tokens_out: 220,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                },
            ],
        );
    });

    // Both grouped headers render collapsed by default
    ui.assert_visible(cx, "wl-hdr-t-tool-1");
    ui.assert_visible(cx, "wl-grp-t-tool-1-grp-3");
    ui.assert_absent(cx, "wl-row-t-tool-1-e-cmd");

    // Expand second group -> command step row appears
    ui.click(cx, "wl-grp-t-tool-1-grp-3");
    ui.assert_visible(cx, "wl-row-t-tool-1-e-cmd");
    ui.assert_absent(cx, "wl-card-t-tool-1-e-cmd");

    // Click command step row -> compact terminal command + output card expands
    ui.click(cx, "wl-row-t-tool-1-e-cmd");
    ui.assert_visible(cx, "wl-card-t-tool-1-e-cmd");
    ui.assert_visible(cx, "code-sel-wrap-wl-input-t-tool-1-e-cmd");
    ui.assert_visible(cx, "code-sel-wrap-wl-output-t-tool-1-e-cmd");
    ui.assert_absent(cx, "wl-copy-command-t-tool-1-e-cmd");
    ui.assert_absent(cx, "wl-copy-t-tool-1-e-cmd");

    // File steps keep their independent copy shortcuts.
    ui.click(cx, "wl-hdr-t-tool-1");
    ui.click(cx, "wl-row-t-tool-1-e-read");
    ui.assert_visible(cx, "wl-copy-command-t-tool-1-e-read");
    ui.assert_visible(cx, "wl-copy-t-tool-1-e-read");
}

#[gpui_kit::test]
fn ui_queue_tray_send_now_and_restore_to_composer(cx: &mut gpui_kit::TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        use qioqio_desktop::domain::{ContextChip, ContextChipKind, QueuedMessage, SessionStatus};
        s.set_language(LanguagePreference::ZhCn);
        let tid = s.active_thread_id.clone().expect("active thread");
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Streaming;
        }
        s.queued_messages.insert(
            tid,
            vec![
                QueuedMessage {
                    id: "q-restore".to_owned(),
                    text: "list current dir again".to_owned(),
                    created_at: "20:45".to_owned(),
                    chips: vec![ContextChip {
                        id: "c-1".to_owned(),
                        kind: ContextChipKind::File,
                        label: "@README.md".to_owned(),
                        detail: "README.md".to_owned(),
                    }],
                    schedule_id: None,
                    schedule_run_id: None,
                    work_mode_override: None,
                },
                QueuedMessage {
                    id: "q-send-now".to_owned(),
                    text: "run clippy now".to_owned(),
                    created_at: "20:46".to_owned(),
                    chips: Vec::new(),
                    schedule_id: None,
                    schedule_run_id: None,
                    work_mode_override: None,
                },
            ],
        );
    });

    ui.assert_visible(cx, "cmp-queue-tray");
    ui.assert_visible(cx, "q-send-q-restore");
    ui.assert_visible(cx, "q-rm-q-restore");
    ui.assert_visible(cx, "q-send-q-send-now");

    // Existing draft in composer is preserved when clicking × on a queued item
    ui.set_composer_text(cx, "existing draft");
    ui.click(cx, "q-rm-q-restore");
    ui.assert_absent(cx, "q-row-q-restore");
    assert_eq!(ui.composer_text(cx), "list current dir again\nexisting draft");
    let (chip_len, queue_len, remaining_id) = ui.store_read(cx, |s| {
        (
            s.composer_chips.len(),
            s.active_queued().len(),
            s.active_queued()
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_default(),
        )
    });
    assert_eq!(chip_len, 1);
    assert_eq!(queue_len, 1);
    assert_eq!(remaining_id, "q-send-now");

    // Clicking "立即发送" cancels the active stream quietly and dispatches the queued message
    ui.click(cx, "q-send-q-send-now");
    ui.assert_absent(cx, "cmp-queue-tray");
    let (empty_queue, sent) = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        let found = s.timelines[&tid].iter().any(|item| {
            matches!(item, TimelineItem::UserMessage { text, .. } if text == "run clippy now")
        });
        (s.active_queued().is_empty(), found)
    });
    assert!(empty_queue);
    assert!(
        sent,
        "Send now must immediately append and dispatch the queued user prompt"
    );
}

#[gpui_kit::test]
fn ui_queue_restore_preserves_draft_while_browsing_history(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::QueuedMessage;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.seed_completed_turn(cx, "Previously sent prompt", "First reply");
    ui.store_update(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        s.queued_messages.insert(
            tid,
            vec![QueuedMessage {
                id: "history-restore".to_owned(),
                text: "Queued follow-up".to_owned(),
                created_at: "20:45".to_owned(),
                chips: Vec::new(),
                schedule_id: None,
                schedule_run_id: None,
                work_mode_override: None,
            }],
        );
    });
    ui.set_composer_text(cx, "Original draft");
    ui.focus_composer(cx);
    ui.press(cx, "up");
    assert_eq!(ui.composer_text(cx), "Previously sent prompt");

    ui.click(cx, "q-rm-history-restore");
    ui.assert_absent(cx, "cmp-queue-tray");
    assert_eq!(ui.composer_text(cx), "Queued follow-up\nOriginal draft");

    // Past navigation must not replace the restored draft on the next Down.
    ui.press(cx, "down");
    assert_eq!(ui.composer_text(cx), "Queued follow-up\nOriginal draft");
    // Returning to the composer focuses the real input, with the cursor at the end.
    ui.press(cx, "x");
    assert_eq!(ui.composer_text(cx), "Queued follow-up\nOriginal draftx");
}

#[gpui_kit::test]
fn ui_runtime_consistency_modal_and_dismiss(cx: &mut gpui_kit::TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::infra::version_consistency::{
        ComponentConsistencyStatus, ComponentIdentityCheck, RuntimeComponent,
        RuntimeConsistencyReport,
    };

    let ui = UiDriver::launch_empty_thread(cx);
    ui.assert_absent(cx, "runtime-consistency-modal");
    ui.assert_absent(cx, "hdr-runtime-updating");

    let sample_report = RuntimeConsistencyReport {
        checked_at: "21:15:00".to_owned(),
        workspace_root: Some(std::path::PathBuf::from("/repo")),
        desktop: ComponentIdentityCheck {
            component: RuntimeComponent::Desktop,
            status: ComponentConsistencyStatus::Consistent,
            expected_fp: "aaaaaaaaaaaaaaaa".to_owned(),
            actual_fp: Some("aaaaaaaaaaaaaaaa".to_owned()),
            expected_profile: "debug".to_owned(),
            actual_profile: Some("debug".to_owned()),
            running_pid: Some(1001),
            binary_path: Some(std::path::PathBuf::from("/target/debug/qioqio-desktop")),
            suggested_binary_path: None,
            detail: "consistent".to_owned(),
        },
        cli: ComponentIdentityCheck {
            component: RuntimeComponent::Cli,
            status: ComponentConsistencyStatus::StaleBinary,
            expected_fp: "bbbbbbbbbbbbbbbb".to_owned(),
            actual_fp: Some("1111111111111111".to_owned()),
            expected_profile: "debug".to_owned(),
            actual_profile: Some("debug".to_owned()),
            running_pid: None,
            binary_path: Some(std::path::PathBuf::from("/target/debug/qioqio-harness")),
            suggested_binary_path: None,
            detail: "stale CLI binary".to_owned(),
        },
        daemon: ComponentIdentityCheck {
            component: RuntimeComponent::Daemon,
            status: ComponentConsistencyStatus::NotRunning,
            expected_fp: "cccccccccccccccc".to_owned(),
            actual_fp: Some("cccccccccccccccc".to_owned()),
            expected_profile: "debug".to_owned(),
            actual_profile: Some("debug".to_owned()),
            running_pid: None,
            binary_path: Some(std::path::PathBuf::from("/target/debug/qioqiod")),
            suggested_binary_path: None,
            detail: "stopped daemon".to_owned(),
        },
    };
    let sig = sample_report.mismatch_signature();

    // 1. While silent auto-upgrade is running, NO modal interrupts the user; only a temporary header indicator appears.
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.runtime_consistency = Some(sample_report.clone());
        s.runtime_consistency_silent_upgrading = true;
        s.runtime_consistency_auto_attempted_sig = Some(sig.clone());
    });
    ui.render(cx);
    ui.assert_absent(cx, "runtime-consistency-modal");
    ui.assert_visible(cx, "hdr-runtime-updating");

    // 2. When silent auto-upgrade fails, the simplified fallback modal opens with ONLY mismatched components.
    ui.store_update(cx, |s| {
        s.runtime_consistency_silent_upgrading = false;
        s.runtime_consistency_last_error = Some("cargo build failed: exit status 101".to_owned());
    });
    ui.render(cx);

    ui.assert_absent(cx, "hdr-runtime-updating");
    ui.assert_visible(cx, "runtime-consistency-modal");
    ui.assert_visible(cx, "consistency-detail-rows");
    ui.assert_visible(cx, "consistency-row-qioqio-harness");
    ui.assert_visible(cx, "consistency-error-box");
    // Consistent / stopped components and raw binary paths are omitted from the simplified modal
    ui.assert_absent(cx, "consistency-row-qioqio-desktop");
    ui.assert_absent(cx, "consistency-row-qioqiod");
    ui.assert_absent(cx, "consistency-path-qioqio-harness");
    ui.assert_visible(cx, "consistency-relaunch-btn");
    ui.assert_visible(cx, "consistency-later-btn");

    let modal_b = ui.bounds(cx, "runtime-consistency-modal");
    assert!(
        f32::from(modal_b.size.width) <= 450.0,
        "simplified modal must stay compact (<=450px), got {:.1}",
        f32::from(modal_b.size.width)
    );

    // 3. Dismiss via "稍后再说" -> modal closes cleanly
    ui.click(cx, "consistency-later-btn");
    ui.assert_absent(cx, "runtime-consistency-modal");

    // 4. Verify Settings -> Environment card has ZERO badge/fingerprint overlap for Daemon "未运行"
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::Environment;
    });
    ui.render(cx);
    ui.click(cx, "set-env-build-details");
    ui.assert_visible(cx, "env-consistency-card");
    ui.assert_visible(cx, "consistency-badge-qioqiod");
    ui.assert_visible(cx, "consistency-fp-qioqiod");
    let badge_b = ui.bounds(cx, "consistency-badge-qioqiod");
    let fp_b = ui.bounds(cx, "consistency-fp-qioqiod");
    assert!(
        f32::from(badge_b.origin.x + badge_b.size.width) <= f32::from(fp_b.origin.x) + 1.0,
        "status badge (right={:.1}) must never overlap fingerprint text (left={:.1})",
        f32::from(badge_b.origin.x + badge_b.size.width),
        f32::from(fp_b.origin.x)
    );
}

#[gpui_kit::test]
fn ui_sidebar_thread_details_wait_and_yield_to_context_menu(cx: &mut TestAppContext) {
    use gpui_kit::{
        AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput,
    };
    use std::time::Duration;

    let ui = UiDriver::launch_empty_thread(cx);
    let row_id = "wb-card-recent-th-daemon-ws";
    let tip_id = "sidebar-thread-hover-details";
    let pos = ui.bounds(cx, row_id).center();
    let wait = |cx: &mut TestAppContext, ms| {
        cx.background_executor.advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        ui.render(cx);
    };
    let open_menu = |cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Right,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            );
        })
        .expect("right-click the sidebar row");
        ui.render(cx);
        ui.assert_visible(cx, "qioqio-context-menu");
    };

    // Cancel before the original dwell expires, not only after it has fired.
    ui.focus_composer(cx);
    ui.input(cx, "草稿");
    ui.hover(cx, row_id);
    wait(cx, 650);
    open_menu(cx);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "qioqio-context-menu");
    wait(cx, 1_100);
    ui.assert_absent(cx, tip_id);
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "草稿继续");

    ui.hover(cx, "sb-new-thread");
    ui.hover(cx, row_id);
    wait(cx, 650);
    ui.assert_absent(cx, tip_id);
    open_menu(cx);
    wait(cx, 1_100);
    ui.assert_absent(cx, tip_id);

    ui.press(cx, "escape");
    wait(cx, 1_100);
    ui.assert_absent(cx, tip_id);

    ui.hover(cx, "sb-new-thread");
    ui.hover(cx, row_id);
    wait(cx, 650);
    ui.assert_absent(cx, tip_id);
    wait(cx, 400);
    ui.assert_visible(cx, tip_id);
    open_menu(cx);
    ui.assert_absent(cx, tip_id);
}

#[gpui_kit::test]
fn ui_sidebar_thread_details_yield_to_keyboard_search(cx: &mut TestAppContext) {
    use std::time::Duration;

    let ui = UiDriver::launch_empty_thread(cx);
    let row = "wb-card-recent-th-daemon-ws";
    let tip = "sidebar-thread-hover-details";
    let search = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
    let wait = |cx: &mut TestAppContext, ms| {
        cx.background_executor.advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        ui.render(cx);
    };

    ui.hover(cx, row);
    wait(cx, 1_100);
    ui.assert_visible(cx, tip);
    ui.press(cx, search);
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_absent(cx, tip);
    wait(cx, 1_100);
    ui.assert_absent(cx, tip);

    ui.press(cx, "escape");
    ui.hover(cx, "sb-new-thread");
    ui.hover(cx, row);
    wait(cx, 1_100);
    ui.assert_visible(cx, tip);

    ui.hover(cx, "sb-new-thread");
    ui.hover(cx, row);
    wait(cx, 650);
    ui.assert_absent(cx, tip);
    ui.press(cx, search);
    wait(cx, 1_100);
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_absent(cx, tip);
}

#[gpui_kit::test]
fn ui_right_dock_add_button_follows_tabs_without_moving_header_toggle(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1360.0), px(900.0)));
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.dev_mock_mode = true;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
    });
    let gap = |cx: &mut TestAppContext, last: &'static str| {
        let trailing = ui.bounds(cx, "dock-add-tab").left() - ui.bounds(cx, last).right();
        assert!(trailing >= px(0.) && trailing <= px(12.), "{last}: plus gap {trailing:?}");
    };
    let add_x = ui.bounds(cx, "dock-add-tab").origin.x;
    let toggle_x = ui.bounds(cx, "hdr-toggle-right-dock").origin.x;
    gap(cx, "dock-tab-files");

    ui.open_dock_tab(cx, "dev");
    ui.click(cx, "dock-tab-files");
    gap(cx, "dock-tab-dev");
    assert!(ui.bounds(cx, "dock-add-tab").origin.x > add_x);
    assert_eq!(ui.bounds(cx, "hdr-toggle-right-dock").origin.x, toggle_x);
    ui.press(cx, "right");
    ui.press(cx, "enter");
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::DevPanel);
}

#[gpui_kit::test]
fn ui_right_dock_add_menu_escape_restores_keyboard_access(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(cx, size(px(1360.0), px(900.0)));
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
    });

    ui.click(cx, "dock-add-tab");
    ui.assert_visible(cx, "qioqio-context-menu");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "qioqio-context-menu");
    assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
    assert_eq!(ui.find(cx, "dock-add-tab").focused(), Some(true));

    ui.press(cx, "enter");
    ui.assert_visible(cx, "qioqio-context-menu");
    ui.assert_visible(cx, "ctx-item-dock-add-diff");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "qioqio-context-menu");
    assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
}

#[gpui_kit::test]
fn ui_right_dock_overflow_keeps_tab_actions_reachable(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
    });
    let toggle_x = ui.bounds(cx, "hdr-toggle-right-dock").origin.x;
    ui.store_update(cx, |s| {
        for i in 0..7 {
            s.open_file_tree_preview(&format!("a-long-preview-name-{i}.md"));
        }
    });
    cx.run_until_parked();
    ui.render(cx);
    ui.assert_visible(cx, "dock-tab-close-file-a-long-preview-name-6.md");
    assert!(ui.bounds(cx, "dock-add-tab").right() <= ui.bounds(cx, "ws-right-dock").right());
    assert_eq!(ui.bounds(cx, "hdr-toggle-right-dock").origin.x, toggle_x);
    ui.click(cx, "dock-tab-close-file-a-long-preview-name-6.md");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()).as_deref(),
        Some("a-long-preview-name-5.md"),
    );
    ui.assert_visible(cx, "dock-tab-close-file-a-long-preview-name-5.md");

    // The add menu must remain usable even after the strip reflows over many tabs.
    ui.click(cx, "dock-add-tab");
    ui.assert_visible(cx, "ctx-item-dock-add-diff");
    ui.click(cx, "ctx-item-dock-add-diff");
    assert_eq!(ui.find(cx, "dock-tab-diff").selected(), Some(true));
    assert_eq!(ui.bounds(cx, "hdr-toggle-right-dock").origin.x, toggle_x);
    assert!(ui.bounds(cx, "dock-add-tab").right() <= ui.bounds(cx, "ws-right-dock").right());
}

#[gpui_kit::test]
fn ui_right_dock_hide_and_close_have_distinct_effects(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated preview workspace");
    std::fs::write(root.path().join("notes.md"), "Sample notes").unwrap();
    std::fs::write(root.path().join("outline.md"), "Sample outline").unwrap();

    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.click(cx, "hdr-toggle-right-dock");
    ui.store_update(cx, |s| {
        s.open_file_tree_preview("notes.md");
        s.open_file_tree_preview("outline.md");
    });
    ui.assert_visible(cx, "dock-tab-file-notes.md");
    ui.assert_visible(cx, "dock-tab-file-outline.md");
    ui.assert_visible(cx, "ft-preview-card");

    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_absent(cx, "ws-right-dock");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "dock-tab-file-notes.md");
    ui.assert_visible(cx, "dock-tab-file-outline.md");
    ui.assert_visible(cx, "ft-preview-card");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
        Some("Sample outline")
    );

    ui.click(cx, "dock-tab-close-file-outline.md");
    ui.assert_visible(cx, "ws-right-dock");
    ui.assert_absent(cx, "dock-tab-file-outline.md");
    ui.assert_visible(cx, "dock-tab-file-notes.md");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
        Some("Sample notes")
    );
    ui.click(cx, "hdr-toggle-right-dock");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_absent(cx, "dock-tab-file-outline.md");
    ui.assert_visible(cx, "dock-tab-file-notes.md");

    ui.click(cx, "dock-tab-close-file-notes.md");
    ui.assert_visible(cx, "ws-right-dock");
    ui.assert_visible(cx, "dock-tab-files");
    ui.click(cx, "dock-tab-close-files");
    ui.assert_absent(cx, "ws-right-dock");
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").focused(), Some(true));

    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "dock-empty");
    ui.assert_visible(cx, "dock-add-tab");
    ui.assert_absent(cx, "dock-tab-file-notes.md");
    ui.open_dock_tab(cx, "files");
    ui.assert_visible(cx, "dock-tab-files");
}

#[gpui_kit::test]
fn ui_right_dock_keyboard_hide_returns_focus_to_header_toggle(cx: &mut TestAppContext) {
    use gpui_kit::AppContext as _;

    let root = tempfile::tempdir().expect("isolated preview workspace");
    std::fs::write(root.path().join("notes.md"), "Sample notes").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.click(cx, "hdr-toggle-right-dock");
    ui.store_update(cx, |s| { s.open_file_tree_preview("notes.md"); });

    let activate_focused = |cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};
            let keystroke = Keystroke::parse("enter").unwrap();
            window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }), cx);
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
        }).expect("activate focused button");
        ui.render(cx);
    };
    for _ in 0..150 {
        if ui.find(cx, "hdr-toggle-right-dock").focused() == Some(true) {
            break;
        }
        cx.update_window(ui.handle.into(), |_, window, cx| window.focus_next(cx))
            .expect("advance to next tab stop");
        ui.render(cx);
    }
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").focused(), Some(true), "collapse control is keyboard reachable");
    activate_focused(cx);
    ui.assert_absent(cx, "ws-right-dock");
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").focused(), Some(true),
        "after collapse, focus returns to the only control that can reopen the dock");
    activate_focused(cx);
    ui.assert_visible(cx, "dock-tab-file-notes.md");
    ui.assert_visible(cx, "ft-preview-card");
}

#[gpui_kit::test]
fn ui_file_dock_distinguishes_empty_workspace_from_unmatched_search(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files.clear();
    });
    ui.assert_visible(cx, "ft-empty-workspace");
    ui.assert_absent(cx, "ft-no-matches");
    ui.store_update(cx, |s| s.workspace_files = vec!["guide.md".to_owned()]);
    ui.assert_absent(cx, "ft-empty-workspace");
    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "not-present");
    ui.assert_visible(cx, "ft-no-matches");
    ui.assert_absent(cx, "ft-empty-workspace");
}

#[gpui_kit::test]
fn ui_file_dock_clear_search_restores_list_and_keeps_focus(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated file list");
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files = vec!["guide.md".to_owned(), "notes.md".to_owned()];
    });
    ui.assert_visible(cx, "ft-file-1");
    ui.assert_absent(cx, "clean");
    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "no-match");
    ui.assert_visible(cx, "ft-no-matches");

    ui.assert_visible(cx, "clean");
    ui.click(cx, "clean");
    assert!(ui.store_read(cx, |s| s.file_tree_search.is_empty()));
    ui.assert_absent(cx, "ft-no-matches");
    ui.assert_absent(cx, "clean");
    ui.assert_visible(cx, "ft-file-1");

    ui.input(cx, "guide");
    assert_eq!(ui.store_read(cx, |s| s.file_tree_search.clone()), "guide");
    ui.assert_visible(cx, "ft-file-0");
    ui.assert_absent(cx, "ft-file-1");
}

#[gpui_kit::test]
fn ui_file_dock_search_matches_case_in_accented_names_and_contents(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated file search");
    std::fs::write(root.path().join("ÉTÉ.md"), "CAFÉ menu").unwrap();
    std::fs::write(root.path().join("other.md"), "No match").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files = vec!["ÉTÉ.md".into(), "other.md".into()];
    });

    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "été");
    ui.assert_absent(cx, "ft-no-matches");
    ui.assert_visible(cx, "ft-file-0");
    ui.assert_absent(cx, "ft-file-1");
    ui.click(cx, "clean");

    ui.click(cx, "ft-mode-content");
    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "café");
    ui.assert_absent(cx, "ft-no-matches");
    ui.assert_visible(cx, "ft-file-0");
    ui.assert_absent(cx, "ft-file-1");
    ui.click(cx, "ft-file-0");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
        Some("CAFÉ menu")
    );
}

#[gpui_kit::test]
fn ui_file_dock_search_does_not_filter_another_thread(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated file list");
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    let first = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let mut second = String::new();
    ui.store_update(cx, |s| {
        second = s.create_thread(None, Some("Other document".to_owned()));
        s.select_thread(&first);
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files = vec!["guide.md".to_owned(), "notes.md".to_owned()];
    });

    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "guide");
    ui.assert_visible(cx, "clean");
    ui.assert_absent(cx, "ft-file-1");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "clean");
    assert_eq!(ui.store_read(cx, |s| s.file_tree_search.clone()), "guide");

    ui.store_update(cx, |s| {
        s.select_thread(&second);
        s.workspace_files = vec!["index.md".to_owned(), "outline.md".to_owned()];
    });
    assert!(ui.store_read(cx, |s| s.file_tree_search.is_empty()));
    ui.assert_absent(cx, "clean");
    ui.assert_absent(cx, "ft-no-matches");
    ui.assert_visible(cx, "ft-file-1");

    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "outline");
    assert_eq!(ui.store_read(cx, |s| s.file_tree_search.clone()), "outline");
    assert!(ui.store_read(cx, |s| s.file_tree_search_mode
        == qioqio_desktop::state::FileTreeSearchMode::Name));

    ui.store_update(cx, |s| s.select_thread(&first));
    assert!(ui.store_read(cx, |s| s.file_tree_search.is_empty()));
    ui.assert_absent(cx, "clean");
}

#[gpui_kit::test]
fn ui_file_dock_opening_the_same_search_result_reuses_its_tab(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated preview workspace");
    std::fs::write(root.path().join("guide.md"), "Guide preview").unwrap();
    std::fs::write(root.path().join("notes.md"), "Notes preview").unwrap();

    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files = vec!["guide.md".into(), "notes.md".into()];
    });

    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "guide");
    ui.assert_absent(cx, "ft-file-1");

    for _ in 0..2 {
        ui.click(cx, "ft-file-0");
        assert_eq!(ui.find(cx, "dock-tab-file-guide.md").selected(), Some(true));
        assert_eq!(
            ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
            Some("Guide preview")
        );

        ui.click(cx, "dock-tab-files");
        assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
        assert_eq!(ui.store_read(cx, |s| s.file_tree_search.clone()), "guide");
        ui.assert_absent(cx, "ft-file-1");
    }

    ui.click(cx, "dock-tab-close-file-guide.md");
    ui.assert_absent(cx, "dock-tab-file-guide.md");
    assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
    ui.assert_visible(cx, "ft-file-0");
}

#[gpui_kit::test]
fn ui_right_dock_restores_each_conversations_own_file_preview(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated preview workspace");
    std::fs::write(root.path().join("notes.md"), "First conversation").unwrap();
    std::fs::write(root.path().join("outline.md"), "Second conversation").unwrap();

    let ui = UiDriver::launch_live_workdir(cx, root.path());
    let first = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let mut second = String::new();
    ui.store_update(cx, |s| {
        second = s.create_thread(None, Some("Other preview".into()));
        s.select_thread(&first);
        s.open_file_tree_preview("notes.md");
    });
    assert_eq!(ui.find(cx, "dock-tab-file-notes.md").selected(), Some(true));

    ui.store_update(cx, |s| s.select_thread(&second));
    ui.assert_absent(cx, "dock-tab-file-notes.md");
    ui.assert_absent(cx, "ft-preview-card");
    ui.store_update(cx, |s| s.open_file_tree_preview("outline.md"));
    assert_eq!(ui.find(cx, "dock-tab-file-outline.md").selected(), Some(true));

    for (thread, current, other, content) in [
        (&first, "notes.md", "outline.md", "First conversation"),
        (&second, "outline.md", "notes.md", "Second conversation"),
    ] {
        ui.store_update(cx, |s| s.select_thread(thread));
        let tab = |path| ElementId::Name(format!("dock-tab-file-{path}").into());
        assert_eq!(ui.find(cx, tab(current)).selected(), Some(true));
        ui.assert_absent(cx, tab(other));
        assert_eq!(
            ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
            Some(content)
        );
    }

    ui.click(cx, "dock-tab-close-file-outline.md");
    ui.store_update(cx, |s| s.select_thread(&first));
    assert_eq!(ui.find(cx, "dock-tab-file-notes.md").selected(), Some(true));
    ui.assert_visible(cx, "ft-preview-card");

    ui.store_update(cx, |s| s.select_thread(&second));
    ui.click(cx, "dock-tab-close-files");
    ui.assert_absent(cx, "ws-right-dock");
    ui.store_update(cx, |s| s.select_thread(&first));
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "dock-tab-file-notes.md");

    ui.store_update(cx, |s| s.select_thread(&second));
    assert!(!ui.exists(cx, "ws-right-dock"),
        "an open dock from another conversation must not reopen a cleared deck");
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, "dock-add-tab");
    ui.assert_visible(cx, "dock-empty");
    ui.assert_absent(cx, "dock-tab-file-notes.md");
    ui.store_update(cx, |s| s.select_thread(&first));
    ui.assert_visible(cx, "dock-tab-file-notes.md");
    ui.assert_visible(cx, "ft-preview-card");
}

#[gpui_kit::test]
fn ui_right_dock_distinguishes_file_previews_with_the_same_name(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::ui::context_menu::ContextMenuEntry;

    let root = tempfile::tempdir().expect("isolated preview workspace");
    for (path, content) in [
        ("guides/shared/intro.md", "Guide"),
        ("reference/shared/intro.md", "Reference"),
        ("guides/checklist.txt", "Checklist"),
    ] {
        let file = root.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        s.open_file_tree_preview("guides/shared/intro.md");
        s.open_file_tree_preview("reference/shared/intro.md");
        s.open_file_tree_preview("guides/checklist.txt");
    });
    let draft = "两份同名文档的草稿🙂";
    ui.set_composer_text(cx, draft);

    // The visible title can be shortened, but the spoken name and the close
    // action must identify which of the two same-named files they belong to.
    let guides = "dock-tab-file-guides/shared/intro.md";
    let reference = "dock-tab-file-reference/shared/intro.md";
    for (id, path, selected) in [
        (guides, "guides/shared/intro.md", false),
        (reference, "reference/shared/intro.md", false),
        ("dock-tab-file-guides/checklist.txt", "guides/checklist.txt", true),
    ] {
        let tab = ui.find(cx, id);
        assert_eq!(tab.role(), Some(gpui_kit::Role::Tab));
        assert_eq!(tab.label(), Some(path));
        assert_eq!(tab.selected(), Some(selected));
    }
    for path in ["guides/shared/intro.md", "reference/shared/intro.md"] {
        let close = ui.find(cx, gpui_kit::ElementId::Name(format!("dock-tab-close-file-{path}").into()));
        assert_eq!(close.label(), Some(format!("Close {path}").as_str()));
    }
    assert_eq!(ui.find(cx, "hdr-toggle-right-dock").label(), Some("Hide right sidebar"));

    ui.click(cx, "dock-add-tab");
    ui.assert_visible(cx, "qioqio-context-menu");
    let labels = ui.store_read(cx, |store| {
        store.active_context_menu.as_ref().unwrap().entries.iter()
            .filter_map(|entry| match entry {
                ContextMenuEntry::Item { id, label, .. } if id.starts_with("dock-add-file-") => {
                    Some((id.to_string(), label.to_string()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(labels, [
        ("dock-add-file-guides/shared/intro.md".into(), "guides/shared/intro.md".into()),
        ("dock-add-file-reference/shared/intro.md".into(), "reference/shared/intro.md".into()),
        ("dock-add-file-guides/checklist.txt".into(), "checklist.txt".into()),
    ]);
    ui.click(cx, "ctx-item-dock-add-file-guides/shared/intro.md");
    assert_eq!(ui.find(cx, guides).selected(), Some(true));
    assert_eq!(ui.find(cx, reference).selected(), Some(false));
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
        Some("Guide"),
    );
    ui.click(cx, "dock-tab-close-file-guides/shared/intro.md");
    ui.assert_absent(cx, guides);
    ui.assert_visible(cx, reference);
    ui.click(cx, reference);
    assert_eq!(ui.find(cx, reference).selected(), Some(true));
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone()).as_deref(),
        Some("Reference"),
    );
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_sidebar_thread_details_hide_when_window_loses_focus(cx: &mut TestAppContext) {
    use gpui_kit::AppContext as _;
    use std::time::Duration;

    let ui = UiDriver::launch_empty_thread(cx);
    cx.update_window(ui.handle.into(), |_, window, _| window.activate_window())
        .expect("activate workspace");
    cx.run_until_parked();

    ui.hover(cx, "wb-card-recent-th-daemon-ws");
    cx.background_executor.advance_clock(Duration::from_millis(1_100));
    cx.run_until_parked();
    ui.render(cx);
    ui.assert_visible(cx, "sidebar-thread-hover-details");

    let other = UiDriver::launch_empty_thread(cx);
    cx.update_window(other.handle.into(), |_, window, _| window.activate_window())
        .expect("switch away from workspace");
    cx.run_until_parked();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        assert!(!window.is_window_active());
        window.draw(cx).clear(cx);
    })
    .expect("paint inactive window");
    ui.assert_absent(cx, "sidebar-thread-hover-details");
}

#[gpui_kit::test]
fn ui_unified_context_menu_actions_and_esc(cx: &mut gpui_kit::TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::{
        AppContext as _, ElementId, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    };

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
    });
    ui.assert_absent(cx, "qioqio-context-menu");

    // Pick a real thread row rendered in the sidebar and simulate a real right-click on it.
    let (tid, was_pinned) = ui.store_read(cx, |s| {
        let t = s
            .threads
            .iter()
            .find(|t| !t.pinned)
            .expect("unpinned thread in preset");
        (t.id.clone(), t.pinned)
    });
    assert!(!was_pinned);

    let row_id = ElementId::Name(format!("wb-card-recent-{tid}").into());
    let row_pos = ui.bounds(cx, row_id).center();
    let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position: row_pos,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    });
    ui.render(cx);

    ui.assert_visible(cx, "qioqio-context-menu");
    ui.assert_visible(cx, "ctx-item-thread-open");
    ui.assert_visible(cx, "ctx-item-thread-trace");
    ui.assert_visible(cx, "ctx-item-thread-pin");
    ui.assert_visible(cx, "ctx-sub-thread-copy");
    ui.assert_visible(cx, "ctx-item-thread-delete");

    // Keyboard Down selects the first enabled item cleanly.
    let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("down").expect("parse down"),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
    });
    ui.render(cx);
    let sel_idx = ui.store_read(cx, |s| {
        s.active_context_menu
            .as_ref()
            .and_then(|m| m.selected_index)
    });
    assert_eq!(sel_idx, Some(0), "ArrowDown must select first selectable item");

    // Pressing Escape dismisses ONLY the context menu without disturbing underlying state.
    let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("escape").expect("parse escape"),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
    });
    ui.render(cx);
    ui.assert_absent(cx, "qioqio-context-menu");

    // Re-open via right-click and click "置顶对话" -> pins thread and dismisses menu.
    let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position: row_pos,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    });
    ui.render(cx);
    ui.assert_visible(cx, "ctx-item-thread-pin");
    ui.click(cx, "ctx-item-thread-pin");
    ui.assert_absent(cx, "qioqio-context-menu");

    let now_pinned = ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == tid)
            .map(|t| t.pinned)
            .unwrap_or(false)
    });
    assert!(now_pinned, "clicking ctx-item-thread-pin must pin the thread");

    // Verify gpui-kit locale sync matches active ZhCn locale.
    assert_eq!(&*gpui_kit::component::locale(), "zh-CN");
}

/// Regression gate for FloatingPopover placement & auto-flipping across Sidebar, Settings,
/// Status Bar, and Composer triggers:
/// - "All Projects" (`sb-project-filter`) MUST open cleanly BELOW its trigger (left-aligned),
///   never shooting upward over the sidebar brand header.
/// - Top thread row `···` menu MUST open BELOW its trigger (right-aligned).
/// - Settings dropdowns (`set-lang-btn`, `set-ui-cjk-font-btn`, `set-code-theme-btn`) MUST prefer
///   opening BELOW when there is room and AUTO-FLIP ABOVE when near the bottom viewport edge.
/// - Composer (`cmp-backend-btn`, `cmp-model-btn`)
///   triggers MUST open cleanly ABOVE their triggers without overlapping them.
#[gpui_kit::test]
fn ui_floating_popover_placement_and_auto_flip(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, gpui_kit::size(gpui_kit::px(1280.0), gpui_kit::px(800.0)));
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.clear_toasts();
    });
    ui.render(cx);

    // 1. Sidebar "全部项目" (`sb-project-filter`) MUST open BELOW and left-aligned
    let proj_trigger = ui.bounds(cx, "sb-project-filter");
    ui.click(cx, "sb-project-filter");
    ui.assert_visible(cx, "sb-project-menu");
    let proj_menu = ui.bounds(cx, "sb-project-menu");
    assert!(
        f32::from(proj_menu.top()) >= f32::from(proj_trigger.bottom()) - 1.0,
        "sb-project-menu must open BELOW sb-project-filter: trigger={proj_trigger:?}, menu={proj_menu:?}"
    );
    assert!(
        (f32::from(proj_menu.left()) - f32::from(proj_trigger.left())).abs() <= 2.5,
        "sb-project-menu must left-align with sb-project-filter: trigger={proj_trigger:?}, menu={proj_menu:?}"
    );
    // Dismiss by clicking All Projects
    ui.click(cx, "sb-proj-opt-all");
    ui.assert_absent(cx, "sb-project-menu");

    // 2. Top pinned thread row `···` MUST open BELOW its trigger
    let first_pinned_id = ui
        .store_read(cx, |s| {
            s.threads.iter().find(|t| t.pinned).map(|t| t.id.clone())
        })
        .expect("IdleWorkspace has pinned thread");
    let more_btn_id = ElementId::Name(format!("wb-more-pinned-{first_pinned_id}").into());
    let pin_item_id = ElementId::Name(format!("wb-act-pin-{first_pinned_id}").into());
    let more_trigger = ui.bounds(cx, more_btn_id.clone());
    ui.click(cx, more_btn_id);
    ui.assert_visible(cx, pin_item_id.clone());
    let pin_row = ui.bounds(cx, pin_item_id.clone());
    assert!(
        f32::from(pin_row.top()) >= f32::from(more_trigger.bottom()) - 1.0,
        "top thread row `···` menu must open BELOW trigger: trigger={more_trigger:?}, item={pin_row:?}"
    );
    ui.click(cx, "sb-new-thread");
    ui.assert_absent(cx, pin_item_id);

    ui.assert_absent(cx, "global-status-bar");

    // 4. Composer Agent switcher (`cmp-backend-btn`) MUST open ABOVE composer trigger
    let agent_trigger = ui.bounds(cx, "cmp-backend-btn");
    ui.click(cx, "cmp-backend-btn");
    ui.assert_visible(cx, "pop-backend-Native");
    let agent_row = ui.bounds(cx, "pop-backend-Native");
    assert!(
        f32::from(agent_row.bottom()) <= f32::from(agent_trigger.top()) + 1.0,
        "cmp-backend-popover must open ABOVE cmp-backend-btn: trigger={agent_trigger:?}, row={agent_row:?}"
    );
    ui.click(cx, "pop-backend-Native");
    ui.assert_absent(cx, "pop-backend-Native");

    // 5. Settings -> Appearance dropdowns: open BELOW near top, AUTO-FLIP ABOVE near bottom!
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::General;
    });
    ui.render(cx);

    let lang_trigger = ui.bounds(cx, "set-lang-btn");
    ui.click(cx, "set-lang-btn");
    ui.assert_visible(cx, "set-lang-zh");
    let lang_item = ui.bounds(cx, "set-lang-zh");
    assert!(
        f32::from(lang_item.top()) >= f32::from(lang_trigger.bottom()) - 1.0,
        "set-lang-popover must open BELOW set-lang-btn: trigger={lang_trigger:?}, item={lang_item:?}"
    );
    ui.click(cx, "set-lang-zh");
    ui.assert_absent(cx, "set-lang-zh");

    // Scroll so CJK Font is near the top of the 800px window -> opens BELOW trigger
    ui.scroll_settings_into_view(cx, "set-ui-cjk-font-btn", 80.0, 260.0);
    let cjk_trigger = ui.bounds(cx, "set-ui-cjk-font-btn");
    ui.click(cx, "set-ui-cjk-font-btn");
    ui.assert_visible(cx, "set-font-picker-search");
    let cjk_search = ui.bounds(cx, "set-font-picker-search");
    assert!(
        f32::from(cjk_search.top()) >= f32::from(cjk_trigger.bottom()) - 1.0,
        "set-ui-cjk-font-popover near top MUST open BELOW trigger (never clamped over trigger): trigger={cjk_trigger:?}, search={cjk_search:?}"
    );
    ui.click(cx, "set-font-picker-auto");
    ui.assert_absent(cx, "set-font-picker-search");

    // Scroll so Code Theme button is near the bottom of the 800px window -> 340px menu MUST auto-flip ABOVE!
    ui.scroll_settings_into_view(cx, "set-code-theme-btn", 580.0, 760.0);
    let code_theme_trigger = ui.bounds(cx, "set-code-theme-btn");
    ui.click(cx, "set-code-theme-btn");
    ui.assert_visible(cx, "set-code-theme-auto");
    let code_theme_item = ui.bounds(cx, "set-code-theme-auto");
    assert!(
        f32::from(code_theme_item.bottom()) <= f32::from(code_theme_trigger.top()) + 1.0,
        "set-code-theme-popover near bottom MUST auto-flip ABOVE trigger: trigger={code_theme_trigger:?}, item={code_theme_item:?}"
    );
}

/// Verifies ChatGPT/Codex-style Quick Search & Command Palette (`sb-search-toggle` / `Ctrl+K`):
/// - Opens centered floating modal with concise default Quick Actions (`act-new-thread`, `src-local`) + Chats
/// - Live search filters across titles, project names, and extended actions
/// - Full keyboard navigation (`down` / `up` / `enter` / `escape` single-press close)
#[gpui_kit::test]
fn ui_quick_search_modal_keyboard_and_filtering(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.assert_absent(cx, "cmd-palette-card");

    // 1. Clicking sidebar search icon opens centered Quick Search modal with concise default actions + chats
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_visible(cx, "act-new-thread");
    ui.assert_visible(cx, "src-local");
    ui.assert_visible(cx, "cp-th-th-daemon-ws");
    assert!(
        ui.exists(cx, "cp-th-th-acme-stripe"),
        "later results exist even when below the initial viewport"
    );

    // 2. Typing filters dynamically (matches thread by title/project name, hides non-matching items)
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    ui.assert_visible(cx, "cp-proj-proj-acme");
    ui.assert_absent(cx, "cp-th-th-daemon-ws");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);

    // 3. Pressing Enter activates the top highlighted chat (`th-acme-stripe`) and closes modal
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-acme-stripe")
    );

    // 4. Re-open, navigate with Down / Up, and dismiss cleanly on first Escape
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 2);
    ui.press(cx, "up");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
}

#[gpui_kit::test]
fn ui_quick_search_hover_tracks_the_pointer_and_hands_off_to_keyboard(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.click(cx, "sb-search-toggle");
    ui.hover(cx, "cp-th-th-daemon-ws");
    let chat_index = ui.store_read(cx, |s| s.command_palette_selected);
    assert!(chat_index >= 2, "hover selects the chat, not a quick action");
    ui.render(cx);
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), chat_index);

    ui.hover(cx, "src-local");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 2);
    ui.hover(cx, "cp-th-th-daemon-ws");
    ui.click(cx, "cp-th-th-daemon-ws");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-daemon-ws"),
    );
}

#[gpui_kit::test]
fn ui_quick_search_enter_with_no_results_does_not_navigate(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let original_thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    let select_all = if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" };
    ui.click(cx, "sb-search-toggle");
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);

    ui.press(cx, select_all);
    ui.input(cx, "no-such-result-38194");
    ui.assert_absent(cx, "cp-th-th-acme-stripe");
    ui.assert_absent(cx, "cp-proj-proj-acme");
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.assert_visible(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original_thread);

    ui.press(cx, select_all);
    ui.press(cx, "backspace");
    ui.assert_visible(cx, "act-new-thread");
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-acme-stripe"),
    );
}

#[gpui_kit::test]
fn ui_quick_search_escape_resumes_composer_draft(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let original = ui.store_read(cx, |s| s.active_thread_id.clone());
    assert!(original.is_some());
    let draft = "前缀🙂后缀";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    ui.press(cx, "end");
    ui.press(cx, "left");
    ui.press(cx, "left");
    let open_search = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    ui.press(cx, open_search);
    ui.assert_visible(cx, "cmd-palette-card");
    ui.input(cx, "没有匹配的会话zz0192");
    ui.assert_absent(cx, "act-new-thread");
    ui.assert_absent(cx, "cp-th-th-daemon-ws");
    assert_eq!(ui.composer_text(cx), draft);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    ui.input(cx, "续");
    assert_eq!(ui.composer_text(cx), "前缀🙂续后缀");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original);
}

#[gpui_kit::test]
fn ui_quick_search_close_has_localized_accessible_name(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    for (language, expected) in [
        (LanguagePreference::EnUs, "Close quick search"),
        (LanguagePreference::ZhCn, "关闭快捷搜索"),
    ] {
        ui.store_update(cx, |s| s.set_language(language));
        ui.click(cx, "sb-search-toggle");
        let close = ui.find(cx, "cmd-pal-back");
        assert_eq!(close.label(), Some(expected));
        ui.press(cx, "escape");
        ui.assert_absent(cx, "cmd-palette-card");
    }
}

#[gpui_kit::test]
fn ui_quick_search_tab_stays_in_modal_and_activates_close(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let original = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.input(cx, "acme");

    // Tab reaches Close, then wraps back to the search input.
    ui.press(cx, "tab");
    ui.press(cx, "tab");
    ui.input(cx, "x");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_query.clone()), "acmex");

    // Reverse Tab reaches Close too. Even with a selected result, Enter
    // activates the focused Close button rather than navigating to that item.
    ui.press(cx, "backspace");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    ui.press(cx, "shift-tab");
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original);
}

#[gpui_kit::test]
fn ui_quick_search_ime_enter_does_not_open_a_stale_result(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, EntityInputHandler as _, test::TestWindowExt as _};

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let original = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "sb-search-toggle");
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..4), "项目", Some(2..2), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..2));
        });
        window.render_frame(cx);
    })
    .expect("start simulated IME composition");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_query.clone()), "acme");

    ui.press(cx, "enter");
    ui.assert_visible(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original);

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..2), "acme", window, cx);
            assert_eq!(input.marked_text_range(window, cx), None);
        });
        window.render_frame(cx);
    })
    .expect("commit simulated IME composition");
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-acme-stripe")
    );
}

#[gpui_kit::test]
fn ui_quick_search_reveals_keyboard_selection_in_compact_window(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(480.0), px(440.0)));
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.set_language(LanguagePreference::ZhCn);
        for thread in &mut s.threads {
            if thread.id == "th-acme-stripe" {
                thread.last_activity_ms = 1;
            } else {
                thread.last_activity_ms = 2;
            }
        }
    });

    ui.click(cx, "sb-search-toggle");
    let card = ui.bounds(cx, "cmd-palette-card");
    assert!(card.left() >= px(0.0) && card.right() <= px(480.0), "{card:?}");
    assert!(card.top() >= px(0.0) && card.bottom() <= px(440.0), "{card:?}");
    assert!(!ui.find(cx, "cp-th-th-acme-stripe").visible());

    // Up wraps from the first action to the final result, below the initial fold.
    ui.press(cx, "up");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    let result = ui.bounds(cx, "cp-th-th-acme-stripe");
    let list = ui.bounds(cx, "cmd-pal-scroll");
    assert!(result.top() >= list.top() - px(1.0), "{result:?} above {list:?}");
    assert!(result.bottom() <= list.bottom() + px(1.0), "{result:?} below {list:?}");

    // Down wraps back to the first action, scrolling back rather than leaving it hidden.
    ui.press(cx, "down");
    ui.assert_visible(cx, "act-new-thread");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);

    // A query after scrolling resets both selection and scroll position.
    ui.press(cx, "up");
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-acme-stripe")
    );
}

#[gpui_kit::test]
fn ui_settings_sidebar_toggles_have_localized_accessible_names(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_empty_thread(cx);
    ui.click(cx, "rail-mode-Settings");
    for (language, hide, show) in [
        (LanguagePreference::EnUs, "Hide sidebar", "Show sidebar"),
        (LanguagePreference::ZhCn, "隐藏侧边栏", "显示侧边栏"),
    ] {
        ui.store_update(cx, |s| s.set_language(language));
        assert_eq!(ui.find(cx, "sb-collapse").label(), Some(hide));
        ui.click(cx, "sb-collapse");
        assert_eq!(ui.find(cx, "hdr-open-sb").label(), Some(show));
        ui.click(cx, "hdr-open-sb");
        ui.assert_visible(cx, "sb-collapse");
        assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    }
}

#[gpui_kit::test]
fn ui_settings_back_button_has_comfortable_hit_area(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
    });
    ui.click(cx, "rail-mode-Settings");
    let back = ui.bounds(cx, "settings-nav-back");
    assert!(back.size.height >= px(34.0) && back.size.width >= px(84.0), "{back:?}");
    assert!(back.origin.x >= px(0.0) && back.origin.x + back.size.width <= px(1024.0));
    ui.click(cx, "settings-nav-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
}

#[gpui_kit::test]
fn ui_quick_search_wheel_isolates_background_timeline(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, InputEvent as _, ScrollDelta, ScrollEvent, point};

    let ui = UiDriver::launch_with_size(cx, size(px(1040.0), px(560.0)));
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.clear_toasts();
    });
    let mut last_user = String::new();
    for turn in 0..10 {
        (last_user, _) = ui.seed_completed_turn(
            cx,
            &format!("Review note {turn}"),
            "The first line of the review.\n\nThe second paragraph has more detail.",
        );
    }
    let marker = ElementId::Name(format!("usr-bubble-{last_user}").into());
    // Guarantee a known timeline position that can scroll upward.
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    let bottom_y = ui.bounds(cx, marker.clone()).top();
    let wheel_x = f32::from(ui.bounds(cx, marker.clone()).center().x);
    let wheel_y = f32::from(ui.bounds(cx, marker.clone()).bottom()).max(180.0);
    ui.scroll_at(cx, wheel_x, wheel_y, 55.0);
    let unchanged_y = ui.bounds(cx, marker.clone()).top();
    assert!(unchanged_y > bottom_y, "fixture must leave timeline bottom");
    ui.click(cx, "sb-search-toggle");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);

    // First entry is at the top: this upward wheel cannot move the results
    // list, and must not hand off to the scrollable conversation behind it.
    ui.scroll(cx, "cmd-pal-scroll", 700.0);
    assert_eq!(
        ui.bounds(cx, marker.clone()).top(), unchanged_y,
        "scrolling past the top of search results moved the conversation",
    );

    let first_y = ui.bounds(cx, "act-new-thread").top();
    ui.scroll(cx, "cmd-pal-scroll", -250.0);
    assert!(ui.bounds(cx, "act-new-thread").top() < first_y,
        "the modal must not swallow its own results scroll");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);

    // Continue past the results bottom while the conversation behind it is
    // not at its own bottom; a leaked downward wheel would move that marker.
    ui.scroll(cx, "cmd-pal-scroll", -5_000.0);
    let results_bottom_y = ui.bounds(cx, "act-new-thread").top();
    ui.scroll(cx, "cmd-pal-scroll", -700.0);
    assert_eq!(ui.bounds(cx, "act-new-thread").top(), results_bottom_y);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);

    // Wheel directly over the dimmed timeline outside the search card.
    let card = ui.bounds(cx, "cmd-palette-card");
    let at = point(card.right() + px(20.0), card.top() + px(170.0));
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.0), px(700.0))),
                modifiers: window.modifiers(),
                ..Default::default()
            }.to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    }).expect("wheel on search backdrop");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);
    ui.assert_visible(cx, "cmd-palette-card");

    // Filtering after overscroll can leave the children non-scrollable.
    // Wheel in the empty-results body in both directions while the chat
    // is still deliberately away from its own scroll boundaries.
    ui.input(cx, "zz-no-matching-session-8419");
    ui.assert_absent(cx, "act-new-thread");
    ui.assert_absent(cx, "cp-th-th-daemon-ws");
    let card = ui.bounds(cx, "cmd-palette-card");
    let empty_body = ui.bounds(cx, "cmd-pal-scroll").center();
    assert!(card.contains(&empty_body), "wheel fixture must be inside the search card");
    for dy in [700., -700.] {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                ScrollEvent {
                    position: empty_body,
                    delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                    ..Default::default()
                }.to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        }).expect("wheel in the empty search results");
        assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);
        ui.assert_visible(cx, "cmd-palette-card");
    }

    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), unchanged_y);
    ui.scroll(cx, marker.clone(), -55.0);
    assert_ne!(ui.bounds(cx, marker).top(), unchanged_y,
        "conversation wheel scrolling must resume after dismissal");
}

#[gpui_kit::test]
fn ui_sidebar_secondary_pages_keep_the_rail_and_restore_the_workspace(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let rail = ui.bounds(cx, "sb-rail");
    let home = ui.bounds(cx, "rail-mode-Workspace");
    let gear = ui.bounds(cx, "rail-mode-Settings");
    let filter = ui.bounds(cx, "sb-project-filter");
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.set_composer_text(cx, "Keep this draft");
    for (button, mode) in [
        ("rail-mode-Settings", PrimaryMode::Settings),
        ("sb-assets", PrimaryMode::Assets),
        ("sb-schedules", PrimaryMode::Schedules),
        ("rail-mode-Settings", PrimaryMode::Settings),
        ("settings-nav-back", PrimaryMode::Schedules),
    ] {
        ui.click(cx, button);
        assert_eq!(ui.store_read(cx, |s| s.primary_mode), mode);
        assert_eq!(ui.bounds(cx, "sb-rail"), rail);
        assert_eq!(ui.bounds(cx, "rail-mode-Workspace"), home);
        assert_eq!(ui.bounds(cx, "rail-mode-Settings"), gear);
        ui.assert_absent(cx, "sb-project-filter");
        ui.assert_absent(cx, "sidebar-scroll-list");
        if mode == PrimaryMode::Settings {
            assert!(ui.bounds(cx, "settings-nav-search").left() >= rail.right());
            ui.assert_visible(cx, "settings-nav-back");
        } else {
            ui.assert_absent(cx, "settings-nav-search");
            if !qioqio_desktop::ui::window_drag::use_unified_top_titlebar() {
                assert!((ui.bounds(cx, "title-bar").left() - rail.right()).abs() <= px(1.0));
            }
        }
    }
    ui.click(cx, "sb-projects");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert!(ui.store_read(cx, |s| s.page_nav_stack.is_empty()));
    assert_eq!(ui.bounds(cx, "sb-project-filter"), filter);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), thread);
    assert_eq!(ui.composer_text(cx), "Keep this draft");
}

#[gpui_kit::test]
fn ui_sidebar_views_restore_scope_scroll_and_draft(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1120.), px(540.)));
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        for n in 0..14 {
            s.create_thread(Some("proj-qioqio".into()), Some(format!("Long project {n}")));
        }
        s.select_thread("th-desktop-ui");
        s.clear_toasts();
    });
    ui.set_composer_text(cx, "未发送的草稿");
    let active = ui.store_read(cx, |s| s.active_thread_id.clone());
    let filter = |cx: &mut TestAppContext| ui.store_read(cx, |s| s.sidebar_project_filter.clone());
    let toolbar = ui.bounds(cx, "sb-organize-btn");
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-proj-qioqio");
    ui.click(cx, "sb-inbox-toggle");
    let before = ui.bounds(cx, "sb-resolved-toggle").top();
    ui.scroll_at(cx, 184., 330., -110.);
    let home_y = ui.bounds(cx, "sb-resolved-toggle").top();
    assert!(home_y < before);
    assert_eq!(ui.bounds(cx, "sb-organize-btn"), toolbar);

    ui.click(cx, "sb-projects");
    assert_eq!(filter(cx), None);
    assert_eq!(ui.bounds(cx, "sb-organize-btn"), toolbar);
    ui.click(cx, "sb-proj-hdr-proj-control");
    ui.click(cx, "sb-proj-more-proj-qioqio");
    let before = ui.bounds(cx, "sb-proj-hdr-proj-qioqio").top();
    ui.scroll_at(cx, 184., 330., -58.);
    let projects_y = ui.bounds(cx, "sb-proj-hdr-proj-qioqio").top();
    assert!(projects_y < before);
    ui.click(cx, "rail-mode-Workspace");
    assert_eq!(filter(cx).as_deref(), Some("proj-qioqio"));
    assert_eq!(ui.bounds(cx, "sb-resolved-toggle").top(), home_y);
    ui.assert_absent(cx, "wb-card-recent-th-daemon-ws");
    ui.click(cx, "sb-projects");
    assert_eq!(ui.bounds(cx, "sb-proj-hdr-proj-qioqio").top(), projects_y);
    ui.assert_absent(cx, "wb-card-recent-th-ctrl-diff");
    // The oldest row of the expanded folder is below this short viewport.
    ui.scroll_at(cx, 184., 330., -980.);
    ui.assert_visible(cx, "wb-card-recent-th-hitl-guard");
    assert_eq!(ui.bounds(cx, "sb-organize-btn"), toolbar);
    ui.click(cx, "sb-project-filter");
    ui.click(cx, "sb-proj-opt-proj-acme");
    ui.click(cx, "rail-mode-Workspace");
    assert_eq!(filter(cx).as_deref(), Some("proj-qioqio"));
    ui.click(cx, "sb-projects");
    assert_eq!(filter(cx).as_deref(), Some("proj-acme"));
    ui.assert_visible(cx, "sb-proj-hdr-proj-acme");
    ui.assert_absent(cx, "sb-proj-hdr-proj-qioqio");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), active);
    assert_eq!(ui.composer_text(cx), "未发送的草稿");
}

/// Verifies All Projects sidebar grouping, collapsible project folders, per-project `Show more`
/// pagination (> 5 threads), quick `+` new thread in project, and the shared sort menu.
#[gpui_kit::test]
fn ui_sidebar_project_grouping_organize_and_show_more(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{SidebarOrganizeMode, SidebarSortOrder};

    let ui = UiDriver::launch_with_size(
        cx,
        gpui_kit::size(gpui_kit::px(1280.0), gpui_kit::px(900.0)),
    );
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.clear_toasts();
    });
    ui.render(cx);

    // Home and Projects share the existing persisted organization preference.
    ui.assert_visible(cx, "sb-rail");
    let active = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "rail-mode-Workspace");
    ui.assert_absent(cx, "sb-proj-hdr-proj-qioqio");
    let home_height = ui.bounds(cx, "wb-card-recent-th-daemon-ws").size.height;
    ui.click(cx, "sb-projects");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), active);
    assert_eq!(ui.store_read(cx, |s| s.config.sidebar_organize_mode), SidebarOrganizeMode::ByProject);
    assert!(home_height > ui.bounds(cx, "wb-card-recent-th-daemon-ws").size.height);

    // 1. Projects groups threads under collapsible project folder headers
    ui.assert_visible(cx, "sb-proj-hdr-proj-qioqio");
    ui.assert_visible(cx, "sb-proj-hdr-proj-control");
    ui.assert_visible(cx, "sb-proj-hdr-proj-acme");
    let hdr_bounds = ui.bounds(cx, "sb-proj-hdr-proj-qioqio");
    ui.assert_absent(cx, "sb-pinned-toggle");
    let pin = ui.bounds(cx, "wb-card-pinned-th-desktop-ui");
    assert!(pin.top() >= hdr_bounds.bottom() - px(1.0));
    assert!(pin.bottom() <= ui.bounds(cx, "wb-card-recent-th-daemon-ws").top());
    let thread_bounds = ui.bounds(cx, "wb-card-recent-th-daemon-ws");
    assert!(
        f32::from(thread_bounds.top()) >= f32::from(hdr_bounds.bottom()) - 1.0,
        "grouped thread must appear below its project header: hdr={hdr_bounds:?}, row={thread_bounds:?}"
    );

    // 2. Clicking project folder header collapses/expands its threads and persists collapsed state
    ui.click(cx, "sb-proj-hdr-proj-control");
    ui.assert_absent(cx, "wb-card-recent-th-ctrl-diff");
    ui.assert_absent(cx, "wb-card-recent-th-ctrl-term");
    assert!(ui.store_read(cx, |s| {
        s.projects
            .iter()
            .find(|p| p.id == "proj-control")
            .is_some_and(|p| p.collapsed)
    }));
    ui.click(cx, "sb-proj-hdr-proj-control");
    ui.assert_visible(cx, "wb-card-recent-th-ctrl-diff");

    // 3. Per-project `Show more` / `Show less` when a project has > 5 non-pinned threads
    let mut created_extra: Vec<String> = Vec::new();
    ui.store_update(cx, |s| {
        for i in 1..=5 {
            let tid = s.create_thread(Some("proj-qioqio".to_owned()), Some(format!("Extra task #{i}")));
            created_extra.push(tid);
        }
        // Keep active thread pinned so pagination cleanly hides threads beyond top 5
        s.select_thread("th-desktop-ui");
    });
    ui.render(cx);
    ui.assert_visible(cx, "sb-proj-more-proj-qioqio");
    // Oldest non-pinned thread in proj-qioqio (`th-hitl-guard`) is beyond top 5 -> hidden until expanded
    ui.assert_absent(cx, "wb-card-recent-th-hitl-guard");
    ui.click(cx, "sb-proj-more-proj-qioqio");
    ui.assert_visible(cx, "wb-card-recent-th-hitl-guard");
    ui.click(cx, "sb-proj-more-proj-qioqio");
    ui.assert_absent(cx, "wb-card-recent-th-hitl-guard");

    // 4. Navigation lives exclusively in the rail. The fixed toolbar sorts either list.
    let toolbar = |cx: &mut TestAppContext| {
        ["sb-project-filter", "sb-organize-btn", "sb-add-project-btn"]
            .map(|id| ui.bounds(cx, id).origin)
    };
    let positions = toolbar(cx);
    let sort = ui.bounds(cx, "sb-organize-btn");
    ui.click(cx, "sb-organize-btn");
    ui.assert_visible(cx, "sb-organize-menu");
    assert!(ui.bounds(cx, "sb-organize-menu").top() >= sort.bottom() - px(1.0));
    ui.assert_absent(cx, "sb-org-by-project");
    ui.assert_absent(cx, "sb-org-chronological");
    ui.click(cx, "sb-sort-updated");
    ui.assert_absent(cx, "sb-organize-menu");
    ui.click(cx, "rail-mode-Workspace");
    assert_eq!(toolbar(cx), positions);
    assert_eq!(ui.store_read(cx, |s| s.config.sidebar_organize_mode), SidebarOrganizeMode::ChronologicalList);
    ui.assert_absent(cx, "sb-proj-hdr-proj-qioqio");

    ui.click(cx, "sb-organize-btn");
    ui.click(cx, "sb-sort-created");
    assert_eq!(ui.store_read(cx, |s| s.config.sidebar_sort_order), SidebarSortOrder::Created);
    ui.click(cx, "sb-projects");
    assert_eq!(toolbar(cx), positions);
    ui.assert_visible(cx, "sb-proj-hdr-proj-qioqio");

    // 5. Add Project (`+`) popover opens cleanly below its trigger
    let add_trigger = ui.bounds(cx, "sb-add-project-btn");
    ui.click(cx, "sb-add-project-btn");
    ui.assert_visible(cx, "sb-add-project-menu");
    let add_menu = ui.bounds(cx, "sb-add-project-menu");
    assert!(
        f32::from(add_menu.top()) >= f32::from(add_trigger.bottom()) - 1.0,
        "sb-add-project-menu must open below sb-add-project-btn"
    );
    ui.assert_visible(cx, "sb-add-standalone-chat");
    ui.assert_visible(cx, "sb-add-proj-folder");
    ui.assert_visible(cx, "sb-add-proj-new");
    ui.assert_visible(cx, "sb-add-proj-clone");

    // 6. Clicking "New general chat" places the standalone session in the "Recent" section above Projects (never under Projects)
    ui.click(cx, "sb-add-standalone-chat");
    ui.assert_visible(cx, "sb-no-project-grp");
    ui.assert_visible(cx, "sb-no-project-hdr");
    let recent_hdr_bounds = ui.bounds(cx, "sb-no-project-hdr");
    let projects_hdr_bounds = ui.bounds(cx, "sb-group-recent");
    assert!(ui.bounds(cx, "sb-project-filter").bottom() <= recent_hdr_bounds.top());
    assert!(
        f32::from(recent_hdr_bounds.bottom()) <= f32::from(projects_hdr_bounds.top()) + 1.0,
        "Recent section (standalone chats) must render above Projects section: recent={recent_hdr_bounds:?}, projects={projects_hdr_bounds:?}"
    );
    let (standalone_tid, standalone_wd) = ui.store_read(cx, |s| {
        assert!(s.is_active_thread_no_project());
        assert!(s.active_project().is_none());
        (
            s.active_thread_id.clone().expect("active standalone thread"),
            s.active_workdir().expect("clean scratch dir"),
        )
    });
    let standalone_row_id = format!("wb-card-recent-{standalone_tid}");
    let standalone_row_bounds = ui.bounds(cx, gpui_kit::ElementId::Name(standalone_row_id.into()));
    assert!(
        f32::from(standalone_row_bounds.bottom()) <= f32::from(projects_hdr_bounds.top()) + 1.0,
        "standalone thread row must live inside Recent above Projects, never under Projects"
    );
    // Unbound threads render the leading MessageCircle icon; project-bound threads do not.
    ui.assert_visible(
        cx,
        gpui_kit::ElementId::Name(format!("wb-unbound-icon-recent-{standalone_tid}").into()),
    );
    ui.assert_absent(cx, "wb-unbound-icon-pinned-th-desktop-ui");
    ui.assert_absent(cx, "wb-unbound-icon-recent-th-daemon-ws");
    // Pinning an unbound thread preserves its icon at the top of the standalone list.
    ui.store_update(cx, |s| s.toggle_pin_thread(&standalone_tid));
    ui.assert_visible(
        cx,
        gpui_kit::ElementId::Name(format!("wb-unbound-icon-pinned-{standalone_tid}").into()),
    );
    assert!(
        standalone_wd.is_dir(),
        "standalone session must create its clean workspace directory on disk"
    );
    ui.store_update(cx, |s| s.delete_thread(&standalone_tid));
}

#[gpui_kit::test]
fn ui_escape_cancels_shift_batch_archive_without_hiding_threads(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    use qioqio_desktop::domain::{SessionStatus, SidebarOrganizeMode, SidebarSortOrder};

    let ui = UiDriver::launch_with_size(cx, size(px(1280.0), px(900.0)));
    let primary = "th-daemon-ws";
    let secondary = "th-hitl-guard";
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.config.sidebar_organize_mode = SidebarOrganizeMode::ChronologicalList;
        s.config.sidebar_sort_order = SidebarSortOrder::RecentlyUpdated;
        for thread in &mut s.threads {
            if thread.id == primary || thread.id == secondary {
                thread.status = SessionStatus::Idle;
                thread.last_activity_ms = i64::MAX - i64::from(thread.id == secondary);
            }
        }
        s.clear_toasts();
    });
    let bulk_archive = "ctx-item-thread-batch-archive";
    let is_archived = |cx: &mut TestAppContext, id: &str| {
        ui.store_read(cx, |s| s.threads.iter().find(|t| t.id == id).map(|t| t.archived))
    };
    let mouse = |cx: &mut TestAppContext, row: &'static str, button, shift| {
        let pos = ui.bounds(cx, row).center();
        let modifiers = Modifiers { shift, ..Default::default() };
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                button, position: pos, modifiers, click_count: 1, first_mouse: false,
            }), cx);
            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                button, position: pos, modifiers, click_count: 1,
            }), cx);
        }).expect("dispatch mouse events to sidebar");
        ui.render(cx);
    };

    let first = "wb-card-recent-th-daemon-ws";
    let last = "wb-card-recent-th-hitl-guard";
    ui.click(cx, first);
    mouse(cx, last, MouseButton::Left, true);
    ui.assert_visible(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-hitl-guard");
    ui.assert_absent(cx, "wb-multi-selected-pinned-th-desktop-ui");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(), Some(primary));

    let draft = "归档前的草稿🙂";
    ui.set_composer_text(cx, draft);
    let count = ui.store_read(cx, |s| s.threads.len());

    // Dismissing the batch menu itself is separate from cancelling confirmation.
    let bulk_delete = "ctx-item-thread-batch-delete";
    mouse(cx, last, MouseButton::Right, false);
    ui.assert_visible(cx, bulk_archive);
    ui.assert_visible(cx, bulk_delete);
    ui.press(cx, "down");
    ui.press(cx, "escape");
    ui.assert_absent(cx, bulk_archive);
    ui.assert_absent(cx, bulk_delete);
    ui.assert_absent(cx, "thread-action-dialog");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-hitl-guard");

    mouse(cx, last, MouseButton::Right, false);
    ui.click(cx, bulk_archive);
    ui.assert_visible(cx, "thread-action-dialog");
    ui.assert_visible(cx, "thread-action-target-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-target-th-hitl-guard");
    ui.press(cx, "escape");

    ui.assert_absent(cx, "thread-action-dialog");
    ui.assert_visible(cx, first);
    ui.assert_visible(cx, last);
    ui.assert_visible(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-hitl-guard");
    assert_eq!(is_archived(cx, primary), Some(false));
    assert_eq!(is_archived(cx, secondary), Some(false));
    assert_eq!(ui.store_read(cx, |s| s.threads.len()), count);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(), Some(primary));
    assert_eq!(ui.composer_text(cx), draft);

    // A normal click after cancellation must not leave a stale batch armed.
    ui.click(cx, first);
    ui.assert_absent(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_absent(cx, "wb-multi-selected-recent-th-hitl-guard");
    mouse(cx, first, MouseButton::Right, false);
    ui.assert_visible(cx, "ctx-item-thread-delete");
    ui.assert_absent(cx, bulk_delete);
    ui.press(cx, "escape");
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_thread_batch_archive_and_delete_from_sidebar_shift_selection(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    use qioqio_desktop::domain::{SessionStatus, SidebarOrganizeMode, SidebarSortOrder};

    let ui = UiDriver::launch_with_size(cx, size(px(1280.0), px(900.0)));
    let primary = "th-daemon-ws";
    let secondary = "th-hitl-guard";
    let untouched = "th-desktop-ui";
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.config.sidebar_organize_mode = SidebarOrganizeMode::ChronologicalList;
        s.config.sidebar_sort_order = SidebarSortOrder::RecentlyUpdated;
        for thread in &mut s.threads {
            if thread.id == primary || thread.id == secondary {
                thread.status = SessionStatus::Idle;
                thread.last_activity_ms = i64::MAX - i64::from(thread.id == secondary);
            }
        }
        s.clear_toasts();
    });
    let confirm = "thread-action-confirm";
    let bulk_archive = "ctx-item-thread-batch-archive";
    let bulk_delete = "ctx-item-thread-batch-delete";
    let is_archived = |cx: &mut TestAppContext, id: &str| {
        ui.store_read(cx, |s| s.threads.iter().find(|t| t.id == id).map(|t| t.archived))
    };
    let mouse = |cx: &mut TestAppContext, row: &'static str, button, shift| {
        let pos = ui.bounds(cx, row).center();
        let modifiers = Modifiers { shift, ..Default::default() };
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                button, position: pos, modifiers, click_count: 1, first_mouse: false,
            }), cx);
            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                button, position: pos, modifiers, click_count: 1,
            }), cx);
        }).expect("dispatch mouse events to sidebar");
        ui.render(cx);
    };

    let first = "wb-card-recent-th-daemon-ws";
    let last = "wb-card-recent-th-hitl-guard";
    ui.click(cx, first);
    mouse(cx, last, MouseButton::Left, true);
    ui.assert_visible(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-hitl-guard");
    ui.assert_absent(cx, "wb-multi-selected-pinned-th-desktop-ui");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(), Some(primary));

    // A right-click outside the selection acts on that row only and clears the range.
    mouse(cx, "wb-card-pinned-th-desktop-ui", MouseButton::Right, false);
    ui.assert_visible(cx, "ctx-item-thread-delete");
    ui.assert_absent(cx, bulk_delete);
    ui.assert_absent(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.press(cx, "escape");

    ui.click(cx, last);
    mouse(cx, first, MouseButton::Left, true);
    mouse(cx, last, MouseButton::Right, false);
    ui.assert_visible(cx, bulk_archive);
    ui.assert_visible(cx, bulk_delete);
    ui.assert_absent(cx, "ctx-item-thread-delete");
    ui.click(cx, bulk_archive);
    ui.assert_visible(cx, "thread-action-target-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-target-th-hitl-guard");
    ui.assert_absent(cx, "thread-action-batch");
    ui.assert_absent(cx, "thread-action-target-th-desktop-ui");
    assert_eq!(is_archived(cx, primary), Some(false));
    assert_eq!(is_archived(cx, secondary), Some(false));

    // Cancel the batch without losing the selected range or changing the active thread.
    let active_before = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "thread-action-cancel");
    ui.assert_absent(cx, "thread-action-dialog");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-recent-th-hitl-guard");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), active_before);
    assert!(ui.store_read(cx, |s| s.toasts.is_empty()));
    assert_eq!(is_archived(cx, primary), Some(false));
    assert_eq!(is_archived(cx, secondary), Some(false));

    mouse(cx, last, MouseButton::Right, false);
    ui.click(cx, bulk_archive);
    ui.assert_visible(cx, "thread-action-target-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-target-th-hitl-guard");
    ui.click(cx, confirm);
    assert_eq!(is_archived(cx, primary), Some(true));
    assert_eq!(is_archived(cx, secondary), Some(true));
    assert_eq!(is_archived(cx, untouched), Some(false));
    assert_eq!(ui.store_read(cx, |s| s.toasts.len()), 1);

    ui.click(cx, "sb-archived-toggle");
    let archived_first = "wb-card-archived-th-daemon-ws";
    let archived_last = "wb-card-archived-th-hitl-guard";
    ui.click(cx, archived_first);
    mouse(cx, archived_last, MouseButton::Left, true);
    mouse(cx, archived_first, MouseButton::Right, false);
    ui.assert_absent(cx, bulk_archive);
    ui.click(cx, bulk_delete);
    ui.assert_visible(cx, "thread-action-dialog");
    ui.press(cx, "enter");
    assert_eq!(is_archived(cx, primary), Some(true));
    assert_eq!(is_archived(cx, secondary), Some(true));
    if !ui.exists(cx, "thread-action-dialog") {
        // gpui-component 1.2+ auto-focuses the safe Close/Cancel control on open so Enter
        // safely dismisses without deleting; re-open to verify Escape also preserves selection.
        ui.assert_visible(cx, "wb-multi-selected-archived-th-daemon-ws");
        mouse(cx, archived_first, MouseButton::Right, false);
        ui.click(cx, bulk_delete);
        ui.assert_visible(cx, "thread-action-dialog");
    }
    ui.press(cx, "escape");
    ui.assert_absent(cx, "thread-action-dialog");
    assert_eq!(is_archived(cx, secondary), Some(true));
    ui.assert_visible(cx, "wb-multi-selected-archived-th-daemon-ws");
    ui.assert_visible(cx, "wb-multi-selected-archived-th-hitl-guard");

    mouse(cx, archived_last, MouseButton::Right, false);
    ui.click(cx, bulk_delete);
    ui.assert_visible(cx, "thread-action-target-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-target-th-hitl-guard");
    // Work may resume after the confirmation opens. The whole delete must
    // be rejected, not merely skip the item that is now running.
    ui.store_update(cx, |s| {
        s.threads.iter_mut().find(|t| t.id == secondary).unwrap().status =
            SessionStatus::RunningTools;
    });
    assert_eq!(
        ui.find(cx, confirm).disabled(),
        Some(true),
        "A running target must disable the entire batch before another click",
    );
    ui.click(cx, confirm);
    ui.assert_visible(cx, "thread-action-dialog");
    assert_eq!(is_archived(cx, primary), Some(true));
    assert_eq!(is_archived(cx, secondary), Some(true));
    assert_eq!(is_archived(cx, untouched), Some(false));

    ui.click(cx, "thread-action-cancel");
    ui.assert_absent(cx, "thread-action-dialog");
    ui.store_update(cx, |s| {
        s.threads.iter_mut().find(|t| t.id == secondary).unwrap().status =
            SessionStatus::Idle;
    });
    mouse(cx, archived_last, MouseButton::Right, false);
    ui.click(cx, bulk_delete);
    ui.assert_visible(cx, "thread-action-target-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-target-th-hitl-guard");
    ui.click(cx, confirm);
    assert_eq!(is_archived(cx, primary), None);
    assert_eq!(is_archived(cx, secondary), None);
    assert_eq!(is_archived(cx, untouched), Some(false));
}

/// Verifies non-destructive Thread Archiving end-to-end plus restored right-side Agent icons:
/// - Quick Archive button on sidebar row stops running thread, hides it from active groups,
///   and reveals collapsible bottom `已归档` section
/// - Quick Search hides archived threads on empty query and surfaces them when typing a query
/// - Quick Unarchive restores thread to its parent project and hides `已归档` when empty
/// - `···` popover archive + Settings → Workspace Archived Chats section restore cleanly
#[gpui_kit::test]
fn ui_thread_archive_restore_and_animated_agent_icon(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_size(
        cx,
        gpui_kit::size(gpui_kit::px(1280.0), gpui_kit::px(900.0)),
    );
    ui.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.clear_toasts();
    });
    ui.render(cx);

    // 1. Initially 0 archived threads -> bottom Archived section is hidden; semantic status dots
    // appear ONLY on active/attention rows (idle rows stay uncluttered).
    ui.assert_absent(cx, "sb-group-archived");
    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws");
    ui.assert_visible(cx, "wb-status-recent-th-hitl-guard");
    ui.assert_absent(cx, "wb-status-pinned-th-desktop-ui");

    // 2. Quick-archive the running thread `th-daemon-ws`
    ui.click(cx, "wb-archive-recent-th-daemon-ws");
    ui.assert_visible(cx, "thread-action-dialog");
    assert!(!ui.store_read(cx, |s| s.threads.iter().find(|t| t.id == "th-daemon-ws").unwrap().archived));
    ui.press(cx, "escape");
    ui.assert_absent(cx, "thread-action-dialog");
    assert!(!ui.store_read(cx, |s| s.threads.iter().find(|t| t.id == "th-daemon-ws").unwrap().archived));
    ui.click(cx, "wb-archive-recent-th-daemon-ws");
    ui.click(cx, "thread-action-confirm");
    assert!(ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == "th-daemon-ws")
            .is_some_and(|t| t.archived && !t.status.is_active_work())
    }));
    ui.assert_absent(cx, "wb-card-recent-th-daemon-ws");
    ui.assert_visible(cx, "sb-group-archived");
    ui.assert_visible(cx, "sb-archived-toggle");
    // Collapsed by default
    ui.assert_absent(cx, "wb-card-archived-th-daemon-ws");

    // 3. Expand bottom Archived section -> archived row becomes visible (stopped -> no active dot)
    ui.click(cx, "sb-archived-toggle");
    ui.assert_visible(cx, "wb-card-archived-th-daemon-ws");
    ui.assert_absent(cx, "wb-status-archived-th-daemon-ws");

    // 4. Quick Search hides archived thread on empty query, surfaces it when typing a matching query
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_absent(cx, "cp-th-th-daemon-ws");
    ui.input(cx, "WebSocket");
    ui.assert_visible(cx, "cp-th-th-daemon-ws");
    ui.click(cx, "cp-th-th-daemon-ws");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-daemon-ws")
    );

    // 5. Quick-unarchive from Archived group -> returns to project group & hides empty Archived section
    ui.click(cx, "wb-archive-archived-th-daemon-ws");
    assert!(ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == "th-daemon-ws")
            .is_some_and(|t| !t.archived)
    }));
    ui.assert_visible(cx, "wb-card-recent-th-daemon-ws");
    ui.assert_absent(cx, "sb-group-archived");

    // 6. Archive via `···` popover menu, then restore from Settings → Workspace Archived Chats
    ui.click(cx, "wb-more-recent-th-ctrl-diff");
    ui.assert_visible(cx, "wb-act-archive-th-ctrl-diff");
    ui.click(cx, "wb-act-archive-th-ctrl-diff");
    ui.assert_visible(cx, "thread-action-dialog");
    ui.click(cx, "thread-action-confirm");
    assert!(ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == "th-ctrl-diff")
            .is_some_and(|t| t.archived)
    }));

    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::GitWorktrees;
    });
    ui.render(cx);
    ui.scroll(cx, "set-proj-add", -480.0);
    ui.assert_visible(cx, "set-archived-section");
    ui.assert_visible(cx, "set-arch-row-th-ctrl-diff");
    ui.click(cx, "set-arch-del-th-ctrl-diff");
    ui.assert_visible(cx, "thread-action-dialog");
    assert!(ui.store_read(cx, |s| s.threads.iter().any(|t| t.id == "th-ctrl-diff" && t.archived)));
    ui.click(cx, "thread-action-cancel");
    ui.click(cx, "set-arch-restore-th-ctrl-diff");
    assert!(ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == "th-ctrl-diff")
            .is_some_and(|t| !t.archived)
    }));
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
        Some("th-ctrl-diff")
    );
}

#[gpui_kit::test]
fn settings_modules_three_scope_inheritance_presets_filters_and_expand(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::ElementId;
    use qioqio_desktop::domain::{ModuleScope, ModuleValueOrigin};

    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
    });
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.click(cx, ElementId::Name("subnav-Settings-Modules".into()));
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Modules);
    ui.assert_visible(cx, "set-modules-scope-seg");
    ui.assert_visible(cx, "set-mod-row-m01_exact_search");

    // 1. Toggle M01 ON in Global -> overrides Global and inherits to Project & Session
    ui.click(cx, "set-mod-sw-hit-m01_exact_search");
    assert_eq!(
        ui.store_read(cx, |s| s.config.module_overrides.get("m01_exact_search").copied()),
        Some(true)
    );
    ui.assert_visible(cx, "set-mod-reset-m01_exact_search");

    // 2. Switch to Project scope -> M01 inherits ON from Global; override M01 OFF in Project
    ui.click(cx, "set-modules-scope-project");
    assert_eq!(ui.store_read(cx, |s| s.modules_scope), ModuleScope::Project);
    let m01_proj_before = ui.store_read(cx, |s| {
        s.resolve_modules_for_context(ModuleScope::Project, None, None)
            .into_iter()
            .find(|m| m.spec.id == "m01_exact_search")
            .unwrap()
    });
    assert!(m01_proj_before.effective);
    assert_eq!(m01_proj_before.origin, ModuleValueOrigin::Global);
    assert!(!m01_proj_before.is_overridden_in_scope);

    ui.click(cx, "set-mod-sw-hit-m01_exact_search");
    let m01_proj_after = ui.store_read(cx, |s| {
        s.resolve_modules_for_context(ModuleScope::Project, None, None)
            .into_iter()
            .find(|m| m.spec.id == "m01_exact_search")
            .unwrap()
    });
    assert!(!m01_proj_after.effective);
    assert_eq!(m01_proj_after.origin, ModuleValueOrigin::Project);
    assert!(m01_proj_after.is_overridden_in_scope);
    ui.assert_visible(cx, "set-mod-reset-m01_exact_search");

    // 3. Switch to Session scope -> filter to Capability (M08 visible) -> override M08 ON only in Session
    ui.click(cx, "set-modules-scope-session");
    assert_eq!(ui.store_read(cx, |s| s.modules_scope), ModuleScope::Session);
    ui.click(cx, "set-modules-flt-2");
    ui.assert_visible(cx, "set-mod-row-m08_clean_critic");
    ui.click(cx, "set-mod-sw-hit-m08_clean_critic");
    ui.click(cx, "set-modules-flt-0");
    let (sess_m01, sess_m08) = ui.store_read(cx, |s| {
        let all = s.resolve_modules_for_context(ModuleScope::Session, None, None);
        (
            all.iter().find(|m| m.spec.id == "m01_exact_search").copied().unwrap(),
            all.iter().find(|m| m.spec.id == "m08_clean_critic").copied().unwrap(),
        )
    });
    assert!(!sess_m01.effective);
    assert_eq!(sess_m01.origin, ModuleValueOrigin::Project);
    assert!(sess_m08.effective);
    assert_eq!(sess_m08.origin, ModuleValueOrigin::Session);
    assert!(sess_m08.is_overridden_in_scope);

    // 4. Filter by "Overridden" -> shows only M08 in Session; clicking info expands 4-layer detail
    ui.click(cx, "set-modules-only-overridden");
    ui.assert_visible(cx, "set-mod-row-m08_clean_critic");
    ui.assert_absent(cx, "set-mod-row-m01_exact_search");
    ui.click(cx, "set-mod-info-m08_clean_critic");
    ui.assert_visible(cx, "set-mod-detail-m08_clean_critic");

    // 5. One-click restore inheritance clears Session override cleanly
    ui.click(cx, "set-mod-reset-m08_clean_critic");
    ui.assert_visible(cx, "set-modules-clear-filters");
    ui.click(cx, "set-modules-clear-filters");
    ui.assert_visible(cx, "set-mod-row-m01_exact_search");

    // 6. Durability filter (Scaffold -> M12 only)
    ui.click(cx, "set-modules-flt-3");
    ui.assert_visible(cx, "set-mod-row-m12_temporary_scaffolds");
    ui.assert_absent(cx, "set-mod-row-m01_exact_search");
}

#[gpui_kit::test]
fn sidebar_thread_right_click_opens_modules_popup_and_jumps_to_settings(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::{AppContext as _, ElementId, Modifiers, MouseButton, MouseDownEvent};
    use qioqio_desktop::domain::ModuleScope;
    use qioqio_desktop::state::ModulesPopupTarget;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
    });

    let tid = ui.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| !t.pinned && !t.archived)
            .expect("sidebar thread")
            .id
            .clone()
    });
    let row_id = ElementId::Name(format!("wb-card-recent-{tid}").into());
    let row_pos = ui.bounds(cx, row_id).center();
    let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position: row_pos,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    });
    ui.render(cx);

    // Context menu exposes "Modules…" item
    ui.assert_visible(cx, "qioqio-context-menu");
    ui.assert_visible(cx, "ctx-item-thread-modules");
    ui.click(cx, "ctx-item-thread-modules");

    // Floating Session Modules popup opens scoped to that exact thread
    ui.assert_visible(cx, "modules-popup-dialog");
    assert_eq!(
        ui.store_read(cx, |s| s.modules_popup_target.clone()),
        Some(ModulesPopupTarget::Session(tid.clone()))
    );

    // Toggle M01 directly inside popup -> persists to that thread's session overrides
    ui.assert_visible(cx, "mod-pop-row-m01_exact_search");
    ui.click(cx, "mod-pop-sw-hit-m01_exact_search");
    assert_eq!(
        ui.store_read(cx, |s| s
            .thread_module_overrides(&tid)
            .and_then(|m| m.get("m01_exact_search").copied())),
        Some(true)
    );

    // Clicking "Open in Settings" navigates to Settings -> Modules pre-focused on Session(tid)
    ui.click(cx, "modules-popup-open-settings");
    ui.assert_absent(cx, "modules-popup-dialog");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Modules);
    assert_eq!(ui.store_read(cx, |s| s.modules_scope), ModuleScope::Session);
    assert_eq!(
        ui.store_read(cx, |s| s.modules_selected_thread_id.clone()),
        Some(tid)
    );
}

#[gpui_kit::test]
fn settings_modules_master_detail_inspector_configures_m11_communication_options(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::ElementId;
    use qioqio_desktop::domain::{ModuleScope, ModuleValueOrigin};

    const SUB_TO_LEAD_KEY: &str = "m11_multi_agent_orchestrator.subagent_to_leader_messaging";
    const LEAD_TO_SUB_KEY: &str = "m11_multi_agent_orchestrator.leader_to_subagent_steering";

    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
    });
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.click(cx, ElementId::Name("subnav-设置-模块".into()));
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Modules);

    // 1. Filter to Capability tier so M11 is above the fold; verify option pill and open right-hand Inspector
    ui.click(cx, "set-modules-flt-2");
    ui.assert_visible(cx, "set-mod-row-m11_multi_agent_orchestrator");
    ui.assert_visible(cx, "set-mod-opts-m11_multi_agent_orchestrator");
    ui.click(cx, "set-mod-info-m11_multi_agent_orchestrator");
    ui.assert_visible(cx, "set-mod-detail-m11_multi_agent_orchestrator");
    ui.assert_visible(cx, ElementId::Name(format!("set-mod-opt-row-{SUB_TO_LEAD_KEY}").into()));
    ui.assert_visible(cx, ElementId::Name(format!("set-mod-opt-row-{LEAD_TO_SUB_KEY}").into()));

    // Both M11 subagent communication capabilities default to ON
    let defaults = ui.store_read(cx, |s| {
        s.resolve_module_options_for_context(
            "m11_multi_agent_orchestrator",
            ModuleScope::Global,
            None,
            None,
        )
    });
    let sub_def = defaults.iter().find(|o| o.spec.key == SUB_TO_LEAD_KEY).unwrap();
    let lead_def = defaults.iter().find(|o| o.spec.key == LEAD_TO_SUB_KEY).unwrap();
    assert!(sub_def.effective && sub_def.origin == ModuleValueOrigin::Default);
    assert!(lead_def.effective && lead_def.origin == ModuleValueOrigin::Default);

    // 2. Toggle leader_to_subagent_steering OFF in Global -> persisted + reset button visible
    ui.click(
        cx,
        ElementId::Name(format!("set-mod-opt-sw-hit-{LEAD_TO_SUB_KEY}").into()),
    );
    assert_eq!(
        ui.store_read(cx, |s| s.config.module_option_overrides.get(LEAD_TO_SUB_KEY).copied()),
        Some(false)
    );
    ui.assert_visible(
        cx,
        ElementId::Name(format!("set-mod-opt-reset-{LEAD_TO_SUB_KEY}").into()),
    );

    // 3. Switch to Project scope -> inherits OFF from Global; override ON in Project; then reset
    ui.click(cx, "set-modules-scope-project");
    let proj_inherited = ui.store_read(cx, |s| {
        s.resolve_module_options_for_context(
            "m11_multi_agent_orchestrator",
            ModuleScope::Project,
            None,
            None,
        )
        .into_iter()
        .find(|o| o.spec.key == LEAD_TO_SUB_KEY)
        .unwrap()
    });
    assert!(!proj_inherited.effective);
    assert_eq!(proj_inherited.origin, ModuleValueOrigin::Global);

    ui.click(
        cx,
        ElementId::Name(format!("set-mod-opt-sw-hit-{LEAD_TO_SUB_KEY}").into()),
    );
    let proj_overridden = ui.store_read(cx, |s| {
        s.resolve_module_options_for_context(
            "m11_multi_agent_orchestrator",
            ModuleScope::Project,
            None,
            None,
        )
        .into_iter()
        .find(|o| o.spec.key == LEAD_TO_SUB_KEY)
        .unwrap()
    });
    assert!(proj_overridden.effective);
    assert_eq!(proj_overridden.origin, ModuleValueOrigin::Project);
    assert!(proj_overridden.is_overridden_in_scope);

    // Reset Project option override restores inherited Global value (false)
    ui.click(
        cx,
        ElementId::Name(format!("set-mod-opt-reset-{LEAD_TO_SUB_KEY}").into()),
    );
    let proj_after_reset = ui.store_read(cx, |s| {
        s.resolve_module_options_for_context(
            "m11_multi_agent_orchestrator",
            ModuleScope::Project,
            None,
            None,
        )
        .into_iter()
        .find(|o| o.spec.key == LEAD_TO_SUB_KEY)
        .unwrap()
    });
    assert!(!proj_after_reset.effective);
    assert_eq!(proj_after_reset.origin, ModuleValueOrigin::Global);

    // 4. Closing Inspector via X button hides the right-hand pane cleanly
    ui.click(cx, "set-mod-inspector-close");
    ui.assert_absent(cx, "set-mod-detail-m11_multi_agent_orchestrator");
}

#[gpui_kit::test]
fn sidebar_thread_right_click_copy_submenu_and_call_trace_full_page(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::{AppContext as _, ElementId, Modifiers, MouseButton, MouseDownEvent};
    use qioqio_desktop::domain::{
        CallTraceDetailTab, CallTraceFilter, EVENTS_LOG_FILE_NAME, LLM_TRACE_FILE_NAME,
    };

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
    });

    let (tid, targets) = ui.store_read(cx, |s| {
        let tid = s
            .threads
            .iter()
            .find(|t| !t.pinned && !t.archived)
            .expect("sidebar thread")
            .id
            .clone();
        let targets = s.thread_copy_targets(&tid);
        (tid, targets)
    });

    let open_row_menu = |cx: &mut gpui_kit::TestAppContext| {
        let row_id = ElementId::Name(format!("wb-card-recent-{tid}").into());
        let row_pos = ui.bounds(cx, row_id).center();
        let _ = cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: row_pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        });
        ui.render(cx);
    };

    // 1. Open right-click menu -> click "Copy" submenu -> verify cascading items & clipboard copies
    let expected_cases: &[(&str, String)] = &[
        (
            "ctx-item-thread-copy-project-path",
            targets.project_path.clone().expect("project path"),
        ),
        (
            "ctx-item-thread-copy-session-path",
            targets.session_path.display().to_string(),
        ),
        (
            "ctx-item-thread-copy-log-path",
            targets.log_path.display().to_string(),
        ),
        ("ctx-item-thread-copy-session-id", targets.session_id.clone()),
        (
            "ctx-item-thread-copy-trace-path",
            targets.trace_path.display().to_string(),
        ),
    ];

    for (item_id, expected_clip) in expected_cases {
        open_row_menu(cx);
        ui.assert_visible(cx, "ctx-sub-thread-copy");
        ui.click(cx, "ctx-sub-thread-copy");
        ui.assert_visible(cx, "qioqio-context-submenu");
        ui.assert_visible(cx, *item_id);
        let toasts_before = ui.store_read(cx, |s| s.toasts.len());
        ui.click(cx, *item_id);
        if *item_id == "ctx-item-thread-copy-session-id" {
            assert_eq!(ui.store_read(cx, |s| s.toasts.len()), toasts_before);
        }
        ui.assert_absent(cx, "qioqio-context-menu");
        let clip = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert_eq!(clip, *expected_clip, "clipboard mismatch for {item_id}");
    }

    // 2. Seed realistic llm_trace.jsonl + events.jsonl in this thread's session_dir
    std::fs::create_dir_all(&targets.session_path).expect("mkdir session_dir");
    let t0 = "2026-12-09T09:10:00Z";
    let t1 = "2026-12-09T09:10:02Z";
    let trace_line = serde_json::json!({
        "schema_version": 1,
        "seq": 1,
        "call_id": "call-ui-1",
        "started_at": t0,
        "finished_at": t1,
        "duration_ms": 1820,
        "ttft_ms": 340,
        "role": "worker",
        "provider_id": "anthropic",
        "stream": true,
        "request": {
            "model": "claude-sonnet-4",
            "prefix_hash": "a1b2c3d4e5",
            "static_system_prefix": "You are QioQio desktop harness assistant.",
            "messages": [
                {"role": "user", "content": "Inspect sidebar context menu."}
            ],
            "tools": [
                {
                    "name": "read",
                    "description": "Read a file from workspace",
                    "parameters_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
                }
            ],
            "visible_tools": ["read"],
            "reasoning_effort": "medium",
            "temperature": 0.2,
            "max_tokens": 4096
        },
        "response": {
            "model": "claude-sonnet-4",
            "content": "I will read thread_row.rs next.",
            "reasoning_content": "Locate right-click context menu handler.",
            "tool_calls": [
                {
                    "call_id": "tc-ui-1",
                    "name": "read",
                    "arguments": {"path": "crates/desktop/src/ui/sidebar/thread_row.rs"}
                }
            ],
            "usage": {
                "input_tokens": 2400,
                "output_tokens": 310,
                "cached_tokens": 1680,
                "cache_creation_tokens": 0,
                "reasoning_tokens": 90
            },
            "finish_reason": "tool_calls"
        }
    });
    std::fs::write(
        targets.session_path.join(LLM_TRACE_FILE_NAME),
        format!("{}\n", serde_json::to_string(&trace_line).unwrap()),
    )
    .expect("write llm_trace.jsonl");
    let ev_tool = qioqio_core::EventEnvelope::new(
        None,
        qioqio_core::AgentId::from_string("worker"),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::ToolCall {
            call_id: qioqio_core::ToolCallId::from_string("tc-ui-1"),
            tool_name: "read".to_owned(),
            arguments: serde_json::json!({"path": "crates/desktop/src/ui/sidebar/thread_row.rs"}),
        },
    );
    std::fs::write(
        targets.session_path.join(EVENTS_LOG_FILE_NAME),
        format!("{}\n", serde_json::to_string(&ev_tool).unwrap()),
    )
    .expect("write events.jsonl");

    // 3. Right-click thread -> click "查看调用轨迹" -> opens full-page PrimaryMode::CallTrace
    open_row_menu(cx);
    ui.assert_visible(cx, "ctx-item-thread-trace");
    ui.click(cx, "ctx-item-thread-trace");

    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::CallTrace);
    ui.assert_visible(cx, "call-trace-view-root");
    ui.assert_visible(cx, "trace-view-source-badge");

    // 4. Default view is Conversation Stream (CallTraceViewMode::Stream)
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.view_mode)),
        Some(qioqio_desktop::domain::CallTraceViewMode::Stream)
    );
    ui.assert_visible(cx, "trace-stream-scroll");

    // Inline full-trace search bar + next/prev match + close
    ui.click(cx, "trace-toggle-search");
    ui.assert_visible(cx, "trace-search-bar");
    ui.store_update(cx, |s| {
        s.set_call_trace_search_query("thread_row".to_owned());
    });
    let total_hits = ui.store_read(cx, |s| {
        s.trace_inspector
            .as_ref()
            .map_or(0, |t| t.search_index.total_hits())
    });
    assert!(total_hits >= 1, "expected search hit for thread_row");
    ui.click(cx, "trace-search-next");
    ui.click(cx, "trace-search-prev");
    ui.click(cx, "trace-search-close");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.search_open)),
        Some(false)
    );

    // Display options strip & collapse-all toggle
    ui.click(cx, "trace-toggle-display-opts");
    ui.assert_visible(cx, "trace-display-opts-bar");
    ui.click(cx, "trace-opt-thinking");
    assert_eq!(
        ui.store_read(cx, |s| s
            .trace_inspector
            .as_ref()
            .map(|t| t.display_opts.show_thinking)),
        Some(false)
    );
    ui.click(cx, "trace-opt-thinking");
    ui.click(cx, "trace-toggle-display-opts");

    ui.click(cx, "trace-toggle-collapse-all");
    assert_eq!(
        ui.store_read(cx, |s| s
            .trace_inspector
            .as_ref()
            .map(|t| t.all_blocks_collapsed)),
        Some(true)
    );
    ui.click(cx, "trace-toggle-collapse-all");

    // 5. Switch to Single-Call Inspector (Detail mode), select LLM call in rail & verify tabs
    ui.click(cx, "trace-view-mode-Detail");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.view_mode)),
        Some(qioqio_desktop::domain::CallTraceViewMode::Detail)
    );
    ui.click(cx, "trace-item-llm-call-ui-1");

    // Expand System Prefix in Request tab
    ui.click(cx, "trace-sys-prefix-toggle");
    ui.assert_visible(cx, "trace-sys-prefix-body");
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::clear_toasts);
    ui.click(cx, "trace-copy-sys-prefix");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
        Some("You are QioQio desktop harness assistant.")
    );
    ui.assert_visible(cx, "trace-sys-prefix-body");
    assert!(ui.store_read(cx, |s| s.toasts.is_empty()), "copy feedback belongs on the button");

    // Switch through Response, Tools, Raw JSON tabs
    ui.click(cx, "trace-detail-tab-1");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.detail_tab)),
        Some(CallTraceDetailTab::Response)
    );
    // Copy A, change the clipboard elsewhere, and immediately recopy A via the
    // still-focused native button while its success mark is visible.
    let copy = "trace-copy-resp-content";
    let clipboard = |cx: &mut gpui_kit::TestAppContext| {
        cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default()
    };
    ui.store_update(cx, qioqio_desktop::state::DesktopStore::clear_toasts);
    let original = ui.bounds(cx, copy);
    ui.click(cx, copy);
    assert_eq!(clipboard(cx), "I will read thread_row.rs next.");
    assert_eq!(ui.bounds(cx, copy), original);
    let focus = cx.update_window(ui.handle.into(), |_, window, cx| window.focused(cx))
        .expect("read copy focus").expect("native copy button has focus");
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("B".into())));
    assert_eq!(clipboard(cx), "B");
    // A quiet recopy must neither stack a success notification nor clear a real warning.
    ui.store_update(cx, |s| {
        s.push_toast(ToastLevel::Warning, "Sample warning remains visible", None);
    });
    let warnings_before_copy = ui.store_read(cx, |s| format!("{:?}", s.toasts));
    assert_eq!(ui.find(cx, copy).focused(), Some(true));
    cx.update_window(ui.handle.into(), |_, window, cx| {
        use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};
        let keystroke = Keystroke::parse("enter").unwrap();
        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }), cx);
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    }).expect("activate focused button with Enter");
    ui.render(cx);
    assert_eq!(clipboard(cx), "I will read thread_row.rs next.");
    assert!(cx.update_window(ui.handle.into(), |_, window, _| focus.is_focused(window))
        .expect("copy focus remains after feedback"));
    assert_eq!(ui.store_read(cx, |s| format!("{:?}", s.toasts)), warnings_before_copy);

    ui.click(cx, "trace-detail-tab-2");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.detail_tab)),
        Some(CallTraceDetailTab::Tools)
    );
    ui.click(cx, "trace-detail-tab-3");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.detail_tab)),
        Some(CallTraceDetailTab::RawJson)
    );
    ui.assert_visible(cx, "trace-raw-json-body");

    // Raw JSON tri-mode viewer: Pretty/Compact, Tree, Copy Path, and direct Dialogue rendering
    let raw_card_id = ui
        .store_read(cx, |s| {
            s.trace_inspector
                .as_ref()
                .and_then(|t| t.selected_item_id.clone())
        })
        .expect("selected trace item");
    let raw_cid = format!("raw-{raw_card_id}");
    let eid = |s: String| gpui_kit::ElementId::Name(s.into());
    ui.click(cx, eid(format!("jv-compact-{raw_cid}")));
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.json_compact)),
        Some(true)
    );
    ui.click(cx, eid(format!("jv-compact-{raw_cid}")));
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.json_compact)),
        Some(false)
    );
    ui.click(cx, eid(format!("jv-mode-{raw_cid}-Tree")));
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.json_view_mode)),
        Some(qioqio_desktop::domain::JsonViewMode::Tree)
    );
    ui.assert_visible(cx, eid(format!("json-tree-root-{raw_cid}")));
    // Toggle collapse/expand on root node & test Copy Path
    ui.click(cx, eid(format!("jtree-node-{raw_cid}:$")));
    assert!(ui.store_read(cx, |s| {
        s.trace_inspector
            .as_ref()
            .is_some_and(|t| t.json_tree_toggled_paths.contains(&format!("{raw_cid}:$")))
    }));
    ui.click(cx, eid(format!("jv-expand-{raw_cid}")));
    ui.click(cx, eid(format!("jtree-cp-path-{raw_cid}-$")));
    assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()), Some("$".to_owned()));

    // Direct JSON -> Dialogue rendering inside Raw JSON tab
    ui.click(cx, eid(format!("raw-json-mode-{raw_card_id}-Dialogue")));
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.json_view_mode)),
        Some(qioqio_desktop::domain::JsonViewMode::Dialogue)
    );
    ui.assert_visible(cx, eid(format!("raw-json-dialogue-{raw_card_id}")));

    // Filter to Tools -> selects tool item; Back button returns to Workspace
    ui.click(cx, "trace-flt-2");
    assert_eq!(
        ui.store_read(cx, |s| s.trace_inspector.as_ref().map(|t| t.filter)),
        Some(CallTraceFilter::ToolsOnly)
    );
    ui.assert_absent(cx, "trace-view-back");
    ui.assert_visible(cx, "hdr-page-back");
    ui.click(cx, "hdr-page-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);

    let _ = std::fs::remove_dir_all(&targets.session_path);
}

#[gpui_kit::test]
fn ui_composer_file_suggestions_scroll_to_a_clickable_last_row(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.workspace_files = (0..24).map(|n| format!("notes-{n:02}.md")).collect();
    });
    let before = ui.store_read(cx, |s| s.active_timeline().len());
    ui.focus_composer(cx);
    ui.input(cx, "Review @notes");
    let popup = "composer-autocomplete-popup";
    let first = "mf-notes-00.md";
    let last = "mf-notes-23.md";
    ui.assert_visible(cx, first);
    assert!(ui.bounds(cx, last).top() >= ui.bounds(cx, popup).bottom());

    ui.scroll(cx, popup, -1800.0);
    ui.assert_visible(cx, last);
    assert!(ui.bounds(cx, last).bottom() <= ui.bounds(cx, popup).bottom());
    ui.click(cx, last);

    ui.assert_absent(cx, popup);
    assert_eq!(ui.composer_text(cx), "Review ");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), before);
    assert!(ui.store_read(cx, |s| s.composer_chips.iter().any(|c| c.detail == "notes-23.md")));
}

#[gpui_kit::test]
fn ui_composer_file_suggestions_reveal_keyboard_selection_before_accepting(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.workspace_files = (0..24).map(|n| format!("notes-{n:02}.md")).collect();
    });
    let before = ui.store_read(cx, |s| s.active_timeline().len());
    ui.focus_composer(cx);
    ui.input(cx, "Review @notes");
    let popup = "composer-autocomplete-popup";
    let first = "mf-notes-00.md";
    let last = "mf-notes-23.md";
    assert!(ui.bounds(cx, last).top() >= ui.bounds(cx, popup).bottom());

    ui.press(cx, "up");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 23);
    assert!(ui.bounds(cx, last).bottom() <= ui.bounds(cx, popup).bottom());
    assert!(ui.bounds(cx, last).top() >= ui.bounds(cx, popup).top());

    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 0);
    assert!(ui.bounds(cx, first).top() >= ui.bounds(cx, popup).top());

    ui.press(cx, "up");
    ui.press(cx, "tab");
    ui.assert_absent(cx, popup);
    assert_eq!(ui.composer_text(cx), "Review ");
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), before);
    assert!(ui.store_read(cx, |s| s.composer_chips.iter().any(|c| c.detail == "notes-23.md")));
}

#[gpui_kit::test]
fn ui_composer_file_suggestions_do_not_accept_during_ime_composition(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, EntityInputHandler as _, test::TestWindowExt as _};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.workspace_files = vec!["notes.md".into(), "other.md".into()];
    });
    let before = ui.store_read(cx, |s| s.active_timeline().len());
    ui.focus_composer(cx);
    ui.input(cx, "Review @notes");
    ui.assert_visible(cx, "mf-notes.md");

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).composer_input();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(13..13), "中", Some(1..1), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(13..14));
        });
        window.render_frame(cx);
    }).expect("start simulated IME composition");

    ui.press(cx, "enter");
    ui.assert_visible(cx, "composer-autocomplete-popup");
    assert!(ui.store_read(cx, |s| s.composer_chips.is_empty()));
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), before);

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).composer_input();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(13..14), "", window, cx);
            assert!(input.marked_text_range(window, cx).is_none());
        });
        window.render_frame(cx);
    }).expect("finish simulated IME composition");

    ui.press(cx, "enter");
    ui.assert_absent(cx, "composer-autocomplete-popup");
    assert_eq!(ui.composer_text(cx), "Review ");
    assert!(ui.store_read(cx, |s| s.composer_chips.iter().any(|c| c.detail == "notes.md")));
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), before);
}

/// Verifies the redesigned Codex-style Composer `@` / `/` / `$` / `#` autocomplete popups:
/// - `/` popup with 16+ commands is strictly height-capped (`<= 300px`) so it never covers the window
/// - Fuzzy subsequence filtering ranks `/compare`, `/compact`, `/commit` for `/cm` and basename hits for `@`
/// - Keyboard `down` / `up` / `ctrl-n` / `ctrl-p` / `pagedown` / `pageup` move & wrap selection
/// - `Tab` completes arg-taking slash commands (`"/compare "`) without submitting
/// - `Enter` on `@` attaches the file chip, removes only the active `@token`, and preserves prefix text
/// - Trailing whitespace and `Esc` dismiss the popup cleanly while preserving typed text
#[gpui_kit::test]
fn ui_composer_autocomplete_popups_height_cap_fuzzy_and_keyboard_navigation(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.workspace_files = vec![
            "crates/shell_utils/src/helper.rs".to_owned(),
            "crates/desktop/src/ui/shell.rs".to_owned(),
            "crates/desktop/src/ui/composer/popups.rs".to_owned(),
            "crates/core/src/engine.rs".to_owned(),
            "crates/daemon/src/server.rs".to_owned(),
            "crates/sandbox/src/worktree.rs".to_owned(),
            "Cargo.toml".to_owned(),
            "README.md".to_owned(),
        ];
        // Isolate slash autocomplete from host-installed ~/.claude/skills so `/cm` deterministically
        // matches only the 3 built-in commands (/compare, /compact, /commit).
        s.local_skills.clear();
    });

    // 1. Type `/` to open slash popup (16 commands) and verify strict height cap (`<= 300px`)
    ui.focus_composer(cx);
    ui.input(cx, "/");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup),
        Some(qioqio_desktop::state::ComposerPopupKind::SlashCommand)
    );
    ui.assert_visible(cx, "composer-autocomplete-popup");
    let popup_bounds = ui.bounds(cx, "composer-autocomplete-popup");
    let popup_h = f32::from(popup_bounds.size.height);
    assert!(
        popup_h > 100.0 && popup_h <= 300.0,
        "expected `/` popup height capped <= 300px (Codex-style scrollable), got {popup_h:.1}px"
    );

    // 2. Continue typing `cm` -> `/cm` fuzzy-filters compare / compact / commit; keyboard Up/Down wraps cleanly
    ui.input(cx, "cm");
    ui.assert_visible(cx, "sc-/compare");
    ui.assert_visible(cx, "sc-/compact");
    ui.assert_visible(cx, "sc-/commit");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 0);

    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 1);
    ui.press(cx, "ctrl-n");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 2);
    ui.press(cx, "down");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup_selected),
        0,
        "down past last item must wrap to 0"
    );
    ui.press(cx, "up");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup_selected),
        2,
        "up from 0 must wrap to last item"
    );
    ui.press(cx, "ctrl-p");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 1);

    // Move back to first match and press Tab -> completes `"/cmd "` without submitting
    ui.press(cx, "up");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup_selected), 0);
    let timeline_before_tab = ui.store_read(cx, |s| s.active_timeline().len());
    ui.press(cx, "tab");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup), None);
    assert_eq!(
        ui.store_read(cx, |s| s.active_timeline().len()),
        timeline_before_tab,
        "Tab completion must not submit the prompt"
    );
    let completed_val = ui.composer_text(cx);
    assert!(
        completed_val.starts_with("/c") && completed_val.ends_with(' '),
        "Tab must insert slash command with trailing space, got {completed_val:?}"
    );

    // 3. `@` fuzzy search mid-sentence + Enter attaches file chip & preserves prefix text without submitting
    ui.set_composer_text(cx, "");
    ui.focus_composer(cx);
    ui.input(cx, "请检查 @shell");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup),
        Some(qioqio_desktop::state::ComposerPopupKind::MentionFile)
    );
    ui.assert_visible(cx, "mf-crates/desktop/src/ui/shell.rs");
    ui.press(cx, "enter");

    assert_eq!(ui.store_read(cx, |s| s.composer_popup), None);
    assert_eq!(
        ui.store_read(cx, |s| s.active_timeline().len()),
        timeline_before_tab,
        "Enter while `@` popup is open must attach chip instead of sending half-typed prompt"
    );
    assert!(ui.store_read(cx, |s| {
        s.composer_chips.iter().any(|c| {
            c.label == "@crates/desktop/src/ui/shell.rs"
                && c.detail == "crates/desktop/src/ui/shell.rs"
        })
    }));
    assert_eq!(ui.composer_text(cx), "请检查 ");

    // 4. Trailing space immediately dismisses popup; Esc dismisses popup while keeping typed text
    ui.set_composer_text(cx, "");
    ui.focus_composer(cx);
    ui.input(cx, "look @pop");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup),
        Some(qioqio_desktop::state::ComposerPopupKind::MentionFile)
    );
    ui.input(cx, " ");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup), None);

    ui.set_composer_text(cx, "");
    ui.focus_composer(cx);
    ui.input(cx, "look @pop");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_popup),
        Some(qioqio_desktop::state::ComposerPopupKind::MentionFile)
    );
    ui.press(cx, "escape");
    assert_eq!(ui.store_read(cx, |s| s.composer_popup), None);
    assert_eq!(ui.composer_text(cx), "look @pop");
}

#[gpui_kit::test]
fn ui_composer_ghost_suggestion_tab_accepts_without_stealing_focus(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, Focusable as _, test::TestWindowExt as _};
    use qioqio_desktop::state::ComposerNextSuggestion;

    let suggestion = "排查并修复刚才失败的步骤，然后重新运行验证确保通过。";
    let ui = UiDriver::launch_empty_thread(cx);
    let seed_suggestion = |ui: &UiDriver, cx: &mut TestAppContext| {
        ui.store_update(cx, |s| {
            let tid = s.active_thread_id.clone().expect("active thread");
            s.timelines.insert(
                tid.clone(),
                vec![
                    TimelineItem::UserMessage {
                        id: "u1".into(),
                        text: "运行目录检查".into(),
                        chips: Vec::new(),
                        timestamp: "16:30".into(),
                        target_member_handles: Vec::new(),
                    },
                    TimelineItem::AssistantTurn {
                        id: "a1".into(),
                        model_id: "claude-sonnet-4-5".into(),
                        agent_backend: Some(AgentBackend::Native),
                        participant: None,
                        task_worktree_id: None,
                        thinking: None,
                        work_log: Vec::new(),
                        work_log_collapsed: true,
                        markdown: "刚才的命令执行失败了。".into(),
                        segments: Vec::new(),
                        is_streaming: false,
                        duration_ms: 800,
                        tokens_in: 50,
                        tokens_out: 20,
                        cached_tokens: 0,
                        cost_usd: 0.0,
                    },
                ],
            );
            s.composer_next_suggestions.insert(
                tid,
                ComposerNextSuggestion {
                    anchor_item_id: "a1".into(),
                    text: suggestion.into(),
                    dismissed: false,
                },
            );
        });
    };
    let composer_is_focused = |ui: &UiDriver, cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            ui.shell
                .read(cx)
                .composer_input()
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
        .expect("check composer focus")
    };

    // 1. Focused composer with visible ghost suggestion: Tab accepts text & preserves composer focus.
    seed_suggestion(&ui, cx);
    ui.focus_composer(cx);
    ui.assert_visible(cx, "cmp-ghost-suggestion");
    ui.assert_visible(cx, "cmp-suggestion-accept");
    assert!(composer_is_focused(&ui, cx));

    ui.press(cx, "tab");
    assert_eq!(ui.composer_text(cx), suggestion);
    ui.assert_absent(cx, "cmp-ghost-suggestion");
    assert!(
        composer_is_focused(&ui, cx),
        "Tab must accept the ghost suggestion instead of moving focus to another UI control"
    );
    ui.input(cx, " OK");
    assert_eq!(ui.composer_text(cx), format!("{suggestion} OK"));

    // 2. Focused composer with visible ghost suggestion: Esc dismisses it while keeping composer focus.
    ui.set_composer_text(cx, "");
    seed_suggestion(&ui, cx);
    ui.focus_composer(cx);
    ui.assert_visible(cx, "cmp-ghost-suggestion");

    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-ghost-suggestion");
    assert!(ui.composer_text(cx).is_empty());
    assert!(
        composer_is_focused(&ui, cx),
        "Esc must dismiss the ghost suggestion while keeping composer focus"
    );

    // 3. Shell-level focus with visible ghost suggestion: Tab accepts & focuses the composer.
    seed_suggestion(&ui, cx);
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let fh = ui.shell.read(cx).focus_handle(cx);
        fh.focus(window, cx);
        window.render_frame(cx);
    })
    .expect("focus shell");
    ui.assert_visible(cx, "cmp-ghost-suggestion");

    ui.press(cx, "tab");
    assert_eq!(ui.composer_text(cx), suggestion);
    ui.assert_absent(cx, "cmp-ghost-suggestion");
    assert!(
        composer_is_focused(&ui, cx),
        "Tab from shell focus must accept the ghost suggestion and focus the composer"
    );

    // 4. Blocking modal open: Tab stays inside the modal and does not accept the hidden ghost suggestion.
    ui.set_composer_text(cx, "");
    seed_suggestion(&ui, cx);
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.press(cx, "tab");
    assert!(ui.composer_text(cx).is_empty());
}

#[gpui_kit::test]
fn ui_delegations_are_not_created_from_the_composer(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.focus_composer(cx);
    ui.input(cx, "/sp");
    ui.assert_absent(cx, "sc-/spawn");
    ui.press(cx, "escape");
    ui.set_composer_text(cx, "/spawn review the index");
    ui.press(cx, "enter");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[cfg(unix)]
#[path = "ui_harness/delegations.rs"]
mod delegations;
#[cfg(unix)]
#[path = "ui_harness/child_interactions.rs"]
mod child_interactions;
#[path = "ui_harness/schedule_interactions.rs"]
mod schedule_interactions;

#[gpui_kit::test]
fn ui_remove_dropped_attachment_preserves_other_file_and_draft(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, ExternalPaths, FileDropEvent, InputEvent as _};

    let ui = UiDriver::launch_empty_thread(cx);
    let tmp = tempfile::tempdir().unwrap();
    let name = "项目资料-需要移除的临时版本-草稿.txt";
    let path = tmp.path().join(name);
    let keep = tmp.path().join("保留🙂.txt");
    for file in [&path, &keep] {
        std::fs::write(file, "synthetic attachment").unwrap();
    }
    let position = ui.bounds(cx, "cmp-card").center();
    let paths = ExternalPaths([path, keep].into_iter().collect());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(FileDropEvent::Entered { position, paths }.to_platform_input(), cx);
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    ui.render(cx);
    let removed_id = ui.store_read(cx, |s| {
        assert_eq!(s.composer_chips.len(), 2);
        let chip = s.composer_chips.iter().find(|c| c.label == name).unwrap();
        ElementId::Name(format!("chip-rm-{}", chip.id).into())
    });
    ui.focus_composer(cx);
    ui.input(cx, "未发🙂");
    ui.click(cx, removed_id.clone());
    ui.assert_absent(cx, removed_id);
    ui.assert_absent(cx, "att-preview-modal");
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "未发🙂继续");
    ui.store_read(cx, |s| {
        assert_eq!(s.composer_chips.len(), 1);
        assert_eq!(s.composer_chips[0].label, "保留🙂.txt");
        assert!(s.active_timeline().is_empty());
    });
}

#[gpui_kit::test]
fn ui_same_name_dropped_attachments_preview_independently(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, ExternalPaths, FileDropEvent, InputEvent as _};

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let tmp = tempfile::tempdir().unwrap();
    let paths = ["first", "second"].map(|folder| {
        let dir = tmp.path().join(folder);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("笔记.rs");
        std::fs::write(&path, format!("// {folder} synthetic notes")).unwrap();
        path
    });
    let draft = "未发送的草稿🙂";
    ui.set_composer_text(cx, draft);
    let position = ui.bounds(cx, "cmp-card").center();
    let dropped = ExternalPaths(paths.iter().cloned().collect());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered { position, paths: dropped }.to_platform_input(), cx,
        );
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .expect("drop two same-name synthetic files");
    cx.run_until_parked();
    ui.render(cx);

    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    assert_eq!(chips.len(), 2);
    assert_ne!(chips[0].id, chips[1].id);
    for path in &paths {
        let chip = chips.iter().find(|chip| chip.detail == path.to_string_lossy())
            .expect("each distinct file path remains attached");
        assert_eq!(chip.label, "笔记.rs");
        ui.click(cx, ElementId::Name(format!("cmp-att-{}", chip.id).into()));
        ui.assert_visible(cx, "att-preview-code");
        ui.store_read(cx, |s| {
            let preview = s.attachment_preview.as_ref().expect("preview target");
            assert_eq!(preview.chip.detail, chip.detail);
            assert_eq!(preview.removable_composer_chip_id.as_deref(), Some(chip.id.as_str()));
        });
        ui.press(cx, "escape");
        ui.assert_absent(cx, "att-preview-modal");
    }
    assert_eq!(ui.composer_text(cx), draft);
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.clone()), chips);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_dropped_attachment_stays_with_its_research_draft(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, ExternalPaths, FileDropEvent, InputEvent as _};

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    ui.click(cx, "wb-card-recent-th-daemon-ws");
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("notes.txt");
    std::fs::write(&path, "synthetic attachment").unwrap();
    let position = ui.bounds(cx, "cmp-card").center();
    let paths = ExternalPaths([path].into_iter().collect());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(FileDropEvent::Entered { position, paths }.to_platform_input(), cx);
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    ui.render(cx);
    let chip = ui.store_read(cx, |s| {
        assert_eq!(s.composer_chips.len(), 1);
        assert_eq!(s.composer_chips[0].label, "notes.txt");
        ElementId::Name(format!("cmp-att-{}", s.composer_chips[0].id).into())
    });
    ui.assert_visible(cx, chip.clone());
    ui.focus_composer(cx);
    ui.set_composer_text(cx, "/deep-research 比较两份摘要");
    ui.press(cx, "enter");
    assert_eq!(ui.composer_text(cx), "比较两份摘要");
    ui.assert_visible(cx, chip.clone());

    ui.click(cx, "wb-card-pinned-th-merge-queue");
    ui.assert_absent(cx, chip.clone());
    assert!(ui.store_read(cx, |s| s.composer_chips.is_empty()));
    assert!(ui.composer_text(cx).is_empty());

    ui.click(cx, "wb-card-recent-th-daemon-ws");
    ui.assert_visible(cx, chip);
    assert_eq!(ui.composer_text(cx), "比较两份摘要");
}

#[gpui_kit::test]
fn ui_quick_search_ime_keeps_navigation_and_escape_in_search(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, EntityInputHandler as _, Focusable as _, test::TestWindowExt as _};

    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let original = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.click(cx, "sb-search-toggle");
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..4), "项目", Some(2..2), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..2));
        });
        window.render_frame(cx);
    })
    .expect("start simulated IME composition");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_query.clone()), "acme");

    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    ui.press(cx, "up");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        input.update(cx, |input, cx| {
            assert_eq!(input.marked_text_range(window, cx), Some(0..2));
        });
    })
    .expect("arrows leave the composition intact");
    ui.press(cx, "escape");
    ui.assert_visible(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), original);

    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        input.update(cx, |input, cx| {
            assert!(input.focus_handle(cx).is_focused(window));
            assert_eq!(input.value().as_ref(), "acme");
            assert_eq!(input.marked_text_range(window, cx), None);
        });
        window.render_frame(cx);
    })
    .expect("end simulated IME composition");
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
}

#[gpui_kit::test]
fn ui_composer_escape_dismisses_file_suggestions_without_losing_draft(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let dir = tempfile::tempdir().unwrap();
    let attachment = dir.path().join("notes.txt");
    std::fs::write(&attachment, "Synthetic attachment").unwrap();
    ui.store_update(cx, |s| {
        s.workspace_files = vec!["draft-plan.md".into(), "draft-notes.md".into()];
        assert_eq!(s.add_composer_files(&[attachment]), 1);
    });
    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    let timeline_len = ui.store_read(cx, |s| s.active_timeline().len());
    ui.focus_composer(cx);
    ui.input(cx, "保留🙂 @draft");
    ui.assert_visible(cx, "composer-autocomplete-popup");
    ui.press(cx, "down");

    ui.press(cx, "escape");
    ui.assert_absent(cx, "composer-autocomplete-popup");
    assert_eq!(ui.composer_text(cx), "保留🙂 @draft");
    ui.render(cx);
    ui.assert_absent(cx, "composer-autocomplete-popup");

    ui.input(cx, " 继续");
    assert_eq!(ui.composer_text(cx), "保留🙂 @draft 继续");
    ui.assert_absent(cx, "composer-autocomplete-popup");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.clone()), chips);
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), timeline_len);
}

#[gpui_kit::test]
fn ui_quick_search_keyboard_switch_keeps_two_session_drafts_separate(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let first = "th-daemon-ws";
    let second = "th-acme-stripe";
    ui.store_update(cx, |s| {
        for t in &mut s.threads {
            match t.id.as_str() {
                "th-daemon-ws" => t.title = "draft-fixture-alpha".into(),
                "th-acme-stripe" => t.title = "draft-fixture-beta".into(),
                _ => continue,
            }
            t.status = qioqio_desktop::domain::SessionStatus::Idle;
        }
        s.select_thread(first);
    });
    let open = |cx: &mut TestAppContext, query: &str, row: &'static str, thread: &str| {
        ui.click(cx, "sb-search-toggle");
        ui.input(cx, query);
        ui.assert_visible(cx, row);
        ui.press(cx, "enter");
        ui.assert_absent(cx, "cmd-palette-card");
        assert_eq!(
            ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(),
            Some(thread)
        );
    };

    ui.set_composer_text(cx, "会话 A🙂\n草稿");
    open(cx, "draft-fixture-beta", "cp-th-th-acme-stripe", second);
    assert!(ui.composer_text(cx).is_empty());
    ui.set_composer_text(cx, "会话 B🌿\n草稿");
    open(cx, "draft-fixture-alpha", "cp-th-th-daemon-ws", first);
    assert_eq!(ui.composer_text(cx), "会话 A🙂\n草稿");
    open(cx, "draft-fixture-beta", "cp-th-th-acme-stripe", second);
    assert_eq!(ui.composer_text(cx), "会话 B🌿\n草稿");
}

#[gpui_kit::test]
fn ui_quick_search_resize_while_typing_at_max_scale_keeps_focus_and_draft(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cx.update(|cx| cx.set_reduce_motion(true));
    let wide = size(px(1360.), px(880.));
    let narrow = size(px(1024.), px(680.));
    let ui = UiDriver::launch_with_size(cx, wide);
    let (target, original) = ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.sidebar_open = true;
        let target = s.create_thread(None, Some("温标查找回归示例".into()));
        let original = s.create_thread(None, Some("原始草稿夹具".into()));
        (target, original)
    });
    let draft = "原始草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.set_composer_cursor(cx, 0, draft.encode_utf16().count() as u32);
    ui.focus_composer(cx);
    let shortcut = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
    ui.press(cx, shortcut);
    ui.input(cx, "温标");
    let result = ElementId::Name(format!("cp-th-{target}").into());
    ui.assert_visible(cx, result.clone());
    let original_card = ui.bounds(cx, "cmd-palette-card");

    cx.simulate_window_resize(ui.handle.into(), narrow);
    ui.render(cx);
    ui.render(cx);
    let card = ui.bounds(cx, "cmd-palette-card");
    assert!(
        card.left() < original_card.left() - px(100.),
        "test must resize the dialog"
    );
    let close = ui.bounds(cx, "cmd-pal-back");
    assert!(
        close.left() >= card.left()
            && close.right() <= card.right()
            && close.top() >= card.top()
            && close.bottom() <= card.bottom()
            && card.right() <= narrow.width
            && card.bottom() <= narrow.height,
        "dialog close should remain reachable at max scale: {close:?} in {card:?}"
    );
    ui.input(cx, "查找");
    assert_eq!(
        ui.store_read(cx, |s| s.command_palette_query.clone()),
        "温标查找"
    );
    ui.assert_visible(cx, result);
    assert_eq!(ui.composer_text(cx), draft);

    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(original)
    );
    ui.input(cx, "续写");
    assert_eq!(ui.composer_text(cx), "原始草稿🙂续写");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_input_edit_menu_shortcuts_only_show_while_modifier_held(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Capslock, Modifiers, ModifiersChangedEvent, PlatformInput};
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let draft = "不改动的草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    cx.update_window(ui.handle.into(), |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.right_click("cmp-textarea-wrap", cx);
    }).unwrap();
    cx.run_until_parked();
    ui.render(cx);
    ui.assert_visible(cx, "ctx-item-edit-copy");

    let set_modifiers = |cx: &mut TestAppContext, modifiers| {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            assert!(window.is_window_active());
            window.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers,
                    capslock: Capslock { on: false },
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    let hints = [
        "ctx-shortcut-edit-cut",
        "ctx-shortcut-edit-copy",
        "ctx-shortcut-edit-paste",
        "ctx-shortcut-edit-select-all",
    ];
    for id in hints {
        ui.assert_absent(cx, id);
    }
    let copy = ui.bounds(cx, "ctx-item-edit-copy");
    let held = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Modifiers::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Modifiers::default()
        }
    };
    set_modifiers(cx, held);
    let column_right = ui.bounds(cx, "ctx-shortcut-edit-copy").right();
    for id in hints {
        ui.assert_visible(cx, id);
        assert!((ui.bounds(cx, id).right() - column_right).abs() < px(1.));
    }
    assert_eq!(
        ui.bounds(cx, "ctx-item-edit-copy"),
        copy,
        "hint reveal must not move an open row"
    );
    set_modifiers(cx, Modifiers::default());
    for id in hints {
        ui.assert_absent(cx, id);
    }
    ui.press(cx, "escape");
    ui.assert_absent(cx, "qioqio-context-menu");
    assert_eq!(ui.composer_text(cx), draft);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_composer_edit_menu_escape_restores_selection_and_typing(cx: &mut TestAppContext) {
    use gpui_kit::test::{ClickOptions, TestWindowExt as _};
    use gpui_kit::{AppContext as _, MouseButton, point};

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    cx.update_window(ui.handle.into(), |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let draft = "选中的中文草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    ui.press(cx, select_all);
    let selected = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            ui.shell
                .read(cx)
                .composer_input()
                .read(cx)
                .selected_text()
                .to_string()
        })
    };
    assert_eq!(selected(cx), draft);

    // Open from inside the selected first line, not its trailing whitespace.
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_with_options(
            "cmp-textarea-wrap",
            ClickOptions::new()
                .with_button(MouseButton::Right)
                .with_offset(point(px(20.), px(12.))),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    ui.render(cx);
    ui.assert_visible(cx, "ctx-item-edit-copy");
    assert_eq!(selected(cx), draft);
    ui.press(cx, "down");
    assert!(ui.store_read(cx, |s| {
        s.active_context_menu
            .as_ref()
            .unwrap()
            .selected_index
            .is_some()
    }));
    ui.press(cx, "escape");
    ui.assert_absent(cx, "qioqio-context-menu");
    assert_eq!(selected(cx), draft);
    assert_eq!(ui.composer_text(cx), draft);

    // No manual refocus: if focus or selection was lost, this cannot be a
    // full replacement of the original draft.
    ui.input(cx, "替换后的草稿✨");
    assert_eq!(ui.composer_text(cx), "替换后的草稿✨");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_composer_undo_redo_does_not_cross_conversations(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let a = ui.store_read(cx, |s| s.active_thread_id.clone()).expect("first test conversation");
    let b = ui.store_update(cx, |s| s.create_thread(None, Some("Second undo fixture".into())));
    ui.store_update(cx, |s| s.select_thread(&a));
    ui.focus_composer(cx);
    let old_draft = "第一条草稿🙂";
    ui.set_composer_text(cx, old_draft);
    let (select_all, undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-a", "ctrl-z", "ctrl-y")
    };
    let new_draft = "🐈";
    ui.press(cx, select_all);
    ui.input(cx, new_draft);
    assert_eq!(ui.composer_text(cx), new_draft);
    ui.press(cx, undo);
    assert_eq!(ui.composer_text(cx), old_draft);
    ui.press(cx, redo);
    assert_eq!(ui.composer_text(cx), new_draft);
    ui.press(cx, undo);
    assert_eq!(ui.composer_text(cx), old_draft);

    ui.store_update(cx, |s| s.select_thread(&b));
    ui.focus_composer(cx);
    for key in [undo, redo] {
        ui.press(cx, key);
        assert!(ui.composer_text(cx).is_empty(), "{key} restored text from another chat");
    }
    ui.input(cx, "🙂");
    ui.press(cx, undo);
    assert!(ui.composer_text(cx).is_empty());
    ui.press(cx, redo);
    assert_eq!(ui.composer_text(cx), "🙂");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));

    ui.store_update(cx, |s| s.select_thread(&a));
    assert_eq!(ui.composer_text(cx), old_draft);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_quick_search_settings_roundtrip_restores_scrolled_conversation(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1040.), px(560.)));
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    let thread = ui.store_update(cx, |s| s.create_thread(None, Some("Scroll fixture".into())));
    let mut last_user = String::new();
    for turn in 0..10 {
        (last_user, _) = ui.seed_completed_turn(
            cx,
            &format!("Review item {turn}"),
            "First line.\n\nSecond paragraph for the offline fixture.",
        );
    }
    let marker = ElementId::Name(format!("usr-bubble-{last_user}").into());
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    let bottom = ui.bounds(cx, marker.clone()).top();
    ui.scroll(cx, marker.clone(), 55.);
    let original = ui.bounds(cx, marker.clone()).top();
    assert!(original > bottom, "fixture must scroll away from the bottom");
    let draft = "保留草稿🙂";
    ui.set_composer_text(cx, draft);

    let (search, back) = if cfg!(target_os = "macos") {
        ("cmd-k", "cmd-[")
    } else {
        ("ctrl-k", "alt-left")
    };
    ui.press(cx, search);
    ui.input(cx, "settings");
    ui.assert_visible(cx, "act-settings");
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    ui.press(cx, back);
    ui.render(cx);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), Some(thread));
    assert_eq!(ui.composer_text(cx), draft);
    let returned = ui.bounds(cx, marker).top();
    assert!((returned - original).abs() <= px(2.), "expected {original:?}, got {returned:?}");
}

#[gpui_kit::test]
fn ui_copy_long_reply_keeps_full_markdown_and_unsent_draft(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    let reply = format!(
        "# 回复开头🙂\n\n{}\n```text\n  缩进示例\n```\n\n回复结尾🐈",
        (0..26).map(|i| format!("段落 {i}  \n第二行\n\n")).collect::<String>(),
    );
    let (_, turn) = ui.seed_completed_turn(cx, "Synthetic long reply", &reply);
    let draft = "未发送草稿🙂";
    ui.set_composer_text(cx, draft);

    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    ui.hover(cx, ElementId::Name(format!("turn-meta-{turn}").into()));
    let copy = ElementId::Name(format!("copy-turn-{turn}").into());
    ui.assert_visible(cx, copy.clone());
    ui.click(cx, copy);
    assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some(reply.as_str()));
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_file_dock_search_mode_switch_reuses_query_without_stale_results(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().expect("isolated workspace");
    std::fs::write(root.path().join("marker-name.md"), "Unrelated file body").unwrap();
    std::fs::write(root.path().join("other.md"), "A marker in the file body").unwrap();
    let ui = UiDriver::launch_live_workdir(cx, root.path());
    ui.store_update(cx, |s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.workspace_files = vec!["marker-name.md".into(), "other.md".into()];
    });
    let draft = "不要改这条草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.click(cx, "ft-search-wrap");
    ui.input(cx, "marker");

    for (mode, expected) in [
        ("ft-mode-name", "marker-name.md"),
        ("ft-mode-content", "other.md"),
        ("ft-mode-name", "marker-name.md"),
    ] {
        ui.click(cx, mode);
        assert_eq!(ui.store_read(cx, |s| s.file_tree_search.clone()), "marker");
        ui.assert_visible(cx, "ft-file-0");
        ui.assert_absent(cx, "ft-file-1");
        ui.click(cx, "ft-file-0");
        assert_eq!(ui.find(cx, ElementId::Name(format!("dock-tab-file-{expected}").into())).selected(), Some(true));
        ui.click(cx, ElementId::Name(format!("dock-tab-close-file-{expected}").into()));
        assert_eq!(ui.find(cx, "dock-tab-files").selected(), Some(true));
    }
    ui.click(cx, "clean");
    ui.assert_visible(cx, "ft-file-1");
    ui.input(cx, "nothing-matches");
    ui.assert_visible(cx, "ft-no-matches");
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_sidebar_wait_and_error_badges_stay_with_their_conversations(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::SessionStatus;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.threads.iter_mut().find(|t| t.id == "th-daemon-ws").unwrap().status =
            SessionStatus::WaitingUserInput;
        s.threads.iter_mut().find(|t| t.id == "th-hitl-guard").unwrap().status =
            SessionStatus::Error;
    });
    let wait_row = "wb-card-recent-th-daemon-ws";
    let error_row = "wb-card-recent-th-hitl-guard";
    let assert_badges = |cx: &mut TestAppContext| {
        ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-waiting");
        ui.assert_visible(cx, "wb-status-recent-th-hitl-guard-error");
        ui.assert_absent(cx, "wb-status-recent-th-daemon-ws-error");
        ui.assert_absent(cx, "wb-status-recent-th-hitl-guard-waiting");
        assert!(ui.find(cx, wait_row).description().is_some_and(|s| s.ends_with("正在等你输入")));
        assert!(ui.find(cx, error_row).description().is_some_and(|s| s.ends_with("执行失败")));
    };
    ui.click(cx, wait_row);
    assert_badges(cx);
    let draft = "等待中的草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.click(cx, error_row);
    assert_badges(cx);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(), Some("th-hitl-guard"));
    ui.click(cx, wait_row);
    assert_badges(cx);
    assert_eq!(ui.composer_text(cx), draft);

    ui.store_update(cx, |s| {
        s.threads.iter_mut().find(|t| t.id == "th-hitl-guard").unwrap().status =
            SessionStatus::Completed;
    });
    ui.assert_absent(cx, "wb-status-recent-th-hitl-guard-error");
    ui.assert_visible(cx, "wb-status-recent-th-daemon-ws-waiting");
    assert!(ui.find(cx, error_row).description().is_some_and(|s| s.ends_with("已完成")));
}

#[gpui_kit::test]
fn ui_settings_overflow_scroll_keeps_back_and_search_reachable(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(465.)));
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
    });
    let draft = "查看关于时保留🙂";
    ui.set_composer_text(cx, draft);
    ui.click(cx, "rail-mode-Settings");
    let about = "subnav-设置-关于";
    let search = ui.bounds(cx, "settings-nav-search");
    let back = ui.bounds(cx, "settings-nav-back");
    assert!(ui.bounds(cx, about).bottom() > px(465.), "fixture must overflow");

    ui.scroll(cx, "subnav-设置-通用", -1400.);
    let about_bounds = ui.bounds(cx, about);
    assert!(about_bounds.top() > search.bottom() && about_bounds.bottom() <= px(465.), "{about_bounds:?}");
    assert_eq!(ui.bounds(cx, "settings-nav-search"), search);
    assert_eq!(ui.bounds(cx, "settings-nav-back"), back);
    ui.click(cx, about);
    ui.assert_visible(cx, "set-about-version");
    ui.click(cx, "settings-nav-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_missing_pending_attachment_recovers_without_losing_draft(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("moved.md");
    let kept = root.path().join("kept.md");
    for path in [&missing, &kept] {
        std::fs::write(path, "# Synthetic attachment").unwrap();
    }
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| assert_eq!(s.add_composer_files(&[missing.clone(), kept]), 2));
    let target = ui.store_read(cx, |s| s.composer_chips[0].id.clone());
    let chip = ElementId::Name(format!("cmp-att-{target}").into());
    let draft = "原草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    ui.press(cx, "end");
    std::fs::remove_file(missing).unwrap();

    ui.click(cx, chip.clone());
    ui.assert_visible(cx, "att-preview-missing");
    ui.assert_absent(cx, "att-preview-document");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "att-preview-modal");
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "原草稿🙂继续");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 2);

    ui.click(cx, chip.clone());
    ui.click(cx, "att-preview-remove");
    ui.assert_absent(cx, "att-preview-modal");
    ui.assert_absent(cx, chip);
    ui.store_read(cx, |s| {
        assert_eq!(s.composer_chips.len(), 1);
        assert_eq!(s.composer_chips[0].label, "kept.md");
        assert!(s.active_timeline().is_empty());
    });
    assert_eq!(ui.composer_text(cx), "原草稿🙂继续");
}

#[gpui_kit::test]
fn ui_composer_suggestion_wheel_does_not_scroll_the_conversation(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, InputEvent as _, ScrollDelta, ScrollEvent, point};
    use gpui_kit::test::TestWindowExt as _;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1040.), px(560.)));
    let mut last_user = String::new();
    for turn in 0..10 {
        (last_user, _) = ui.seed_completed_turn(
            cx, &format!("Review note {turn}"), "First paragraph.\n\nSecond paragraph.",
        );
    }
    let marker = ElementId::Name(format!("usr-bubble-{last_user}").into());
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    let bottom = ui.bounds(cx, marker.clone()).top();
    let wheel_x = f32::from(ui.bounds(cx, marker.clone()).center().x);
    let wheel_y = f32::from(ui.bounds(cx, marker.clone()).bottom()).max(180.0);
    ui.scroll_at(cx, wheel_x, wheel_y, 80.);
    assert!(ui.bounds(cx, marker.clone()).top() > bottom);
    ui.store_update(cx, |s| {
        s.workspace_files = (0..24).map(|n| format!("fixture-notes-{n:02}.md")).collect();
    });
    ui.focus_composer(cx);
    let draft = "检查🙂 @fixture-notes";
    ui.input(cx, draft);
    let popup = "composer-autocomplete-popup";
    let first = "mf-fixture-notes-00.md";
    let last = "mf-fixture-notes-23.md";
    let original = ui.bounds(cx, marker.clone()).top();
    ui.assert_visible(cx, first);
    ui.scroll(cx, popup, 200.);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original, "top edge wheel leaked");
    let first_top = ui.bounds(cx, first).top();
    ui.scroll(cx, popup, -70.);
    assert!(ui.bounds(cx, first).top() < first_top, "the popup must scroll before its edge");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original);
    ui.scroll(cx, popup, -1600.);
    ui.assert_visible(cx, last);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original, "popup scrolling leaked");
    ui.scroll(cx, popup, -200.);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original, "bottom edge wheel leaked");
    let bounds = ui.bounds(cx, popup);
    let outside = point(bounds.center().x, bounds.top() - px(20.));
    assert!(outside.y > px(45.) && !bounds.contains(&outside));
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(ScrollEvent {
            position: outside,
            delta: ScrollDelta::Pixels(point(px(0.), px(45.))),
            ..Default::default()
        }.to_platform_input(), cx);
        window.render_frame(cx);
    }).expect("wheel on the timeline above the popup");
    assert!(ui.bounds(cx, marker).top() > original, "wheel outside popup must reach timeline");
    ui.assert_visible(cx, last);
    ui.press(cx, "escape");
    ui.assert_absent(cx, popup);
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_long_composer_selection_survives_rapid_short_resize(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1360.), px(880.)));
    ui.store_update(cx, |s| {
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.create_thread(None, Some("Long draft resize fixture".into()));
    });
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let prefix = (0..38)
        .map(|i| format!("草稿第 {i} 行🙂\n"))
        .collect::<String>();
    let draft = format!("{prefix}继续🙂TEMP");
    ui.set_composer_text(cx, &draft);
    ui.focus_composer(cx);
    ui.set_composer_cursor(cx, 38, 0);
    ui.press(cx, "end");
    assert_eq!(ui.composer_text(cx), draft);
    for _ in 0..4 {
        ui.press(cx, "shift-left");
    }

    for (width, height) in [(1024., 680.), (1360., 880.), (1024., 680.)] {
        cx.simulate_window_resize(ui.handle.into(), size(px(width), px(height)));
        ui.render(cx);
        ui.render(cx);
        let send = ui.bounds(cx, "cmp-send-circle");
        assert!(send.left() >= px(0.) && send.right() <= px(width));
        assert!(send.top() >= px(0.) && send.bottom() <= px(height), "{send:?}");
        assert_eq!(ui.composer_text(cx), draft);
    }
    ui.input(cx, "替换");
    assert_eq!(ui.composer_text(cx), format!("{prefix}继续🙂替换"));
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(thread)
    );
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_long_composer_draft_wheel_keeps_conversation_position(cx: &mut TestAppContext) {
    use gpui_kit::AppContext as _;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1040.), px(680.)));
    let mut user = String::new();
    for turn in 0..10 {
        (user, _) = ui.seed_completed_turn(
            cx, &format!("Synthetic note {turn}"), "First paragraph.\n\nSecond paragraph.",
        );
    }
    let draft = (0..38).map(|i| format!("草稿第 {i} 行🙂")).collect::<Vec<_>>().join("\n");
    ui.set_composer_text(cx, &draft);
    let marker = ElementId::Name(format!("usr-bubble-{user}").into());
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    let end = ui.bounds(cx, marker.clone()).top();
    ui.scroll(cx, marker.clone(), 65.);
    let original = ui.bounds(cx, marker.clone()).top();
    assert!(original > end, "fixture must leave the timeline bottom");
    let editor = "cmp-textarea-wrap";
    let offset = |cx: &mut TestAppContext| {
        cx.update_window(ui.handle.into(), |_, _, cx| {
            ui.shell.read(cx).composer_input().read(cx).scroll_offset().y
        }).expect("read draft scroll position")
    };
    ui.scroll(cx, editor, 1600.);
    let top = offset(cx);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original);
    ui.scroll(cx, editor, -120.);
    assert_ne!(offset(cx), top, "the long draft itself must scroll");
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original);
    ui.scroll(cx, editor, -1600.);
    let bottom = offset(cx);
    ui.scroll(cx, editor, -200.);
    assert_eq!(offset(cx), bottom);
    assert_eq!(ui.bounds(cx, marker).top(), original);
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_escape_from_quick_search_allows_resuming_a_file_reference(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.workspace_files = vec!["notes.md".into(), "notes-long.md".into()]);
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone());
    let draft = "继续检查🙂 @notes";
    ui.focus_composer(cx);
    ui.input(cx, draft);
    ui.assert_visible(cx, "mf-notes.md");
    let shortcut = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
    ui.press(cx, shortcut);
    ui.input(cx, "no-result-test-495");
    ui.assert_visible(cx, "cmd-palette-card");
    assert_eq!(ui.composer_text(cx), draft);

    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    ui.input(cx, "-long");
    ui.assert_visible(cx, "mf-notes-long.md");
    ui.assert_absent(cx, "mf-notes.md");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), thread);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "composer-autocomplete-popup");
    assert_eq!(ui.composer_text(cx), format!("{draft}-long"));
    assert!(ui.store_read(cx, |s| s.composer_chips.is_empty() && s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn ui_narrow_sidebar_copy_submenu_keyboard_dismissal_keeps_conversation(cx: &mut TestAppContext) {
    check_narrow_sidebar_copy_submenu(cx, false);
}

#[gpui_kit::test]
fn ui_narrow_sidebar_copy_submenu_bottom_item_is_clickable(cx: &mut TestAppContext) {
    check_narrow_sidebar_copy_submenu(cx, true);
}

fn check_narrow_sidebar_copy_submenu(cx: &mut TestAppContext, copy: bool) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use gpui_kit::{AppContext as _, test::TestWindowExt as _};

    cx.update(|cx| cx.set_reduce_motion(true));
    let size = size(px(1024.), px(680.));
    let ui = UiDriver::launch_with_size(cx, size);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    let active = ui.store_read(cx, |s| s.active_thread_id.clone());
    let draft = "右键菜单旁的草稿🙂";
    ui.set_composer_text(cx, draft);
    let target = "wb-card-recent-th-hitl-guard";
    assert_ne!(active.as_deref(), Some("th-hitl-guard"));
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.right_click(target, cx);
        window.render_frame(cx);
    }).expect("open inactive conversation's context menu");
    let menu = "qioqio-context-menu";
    let submenu = "qioqio-context-submenu";
    ui.click(cx, "ctx-sub-thread-copy");
    ui.assert_visible(cx, "ctx-item-thread-copy-session-id");
    for id in [menu, submenu] {
        let b = ui.bounds(cx, id);
        assert!(b.left() >= px(0.) && b.top() >= px(0.) && b.right() <= size.width && b.bottom() <= size.height, "{id}: {b:?}");
    }
    if copy {
        let item = "ctx-item-thread-copy-trace-path";
        ui.assert_visible(cx, item);
        let expected = ui.store_read(cx, |s| {
            s.thread_copy_targets("th-hitl-guard").trace_path.display().to_string()
        });
        ui.click(cx, item);
        let copied = cx.read_from_clipboard().and_then(|value| value.text());
        assert_eq!(copied.as_deref(), Some(expected.as_str()));
        assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    } else {
        ui.press(cx, "left");
        ui.assert_absent(cx, submenu);
        ui.assert_visible(cx, menu);
        ui.press(cx, "escape");
    }
    ui.assert_absent(cx, menu);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), active);
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_sidebar_hover_details_require_fresh_dwell_on_another_row(cx: &mut TestAppContext) {
    use std::time::Duration;

    let ui = UiDriver::launch_empty_thread(cx);
    let tip = "sidebar-thread-hover-details";
    let first = "wb-card-recent-th-daemon-ws";
    let second = "wb-card-recent-th-hitl-guard";
    let wait = |cx: &mut TestAppContext, ms| {
        cx.background_executor.advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        ui.render(cx);
    };
    let active = ui.store_read(cx, |s| s.active_thread_id.clone());
    ui.hover(cx, first);
    wait(cx, 650);
    ui.assert_absent(cx, tip);
    ui.hover(cx, second);
    wait(cx, 450);
    ui.assert_absent(cx, tip);
    wait(cx, 650);
    ui.assert_visible(cx, tip);
    ui.hover(cx, "sb-new-thread");
    wait(cx, 300);
    ui.assert_absent(cx, tip);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), active);
}

#[gpui_kit::test]
fn ui_quick_search_keyboard_reopen_resets_query_and_selection(cx: &mut TestAppContext) {
    use gpui_kit::AppContext as _;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_preset(cx, PresetId::IdleWorkspace);
    let thread = ui.store_read(cx, |s| s.active_thread_id.clone()).expect("initial chat");
    assert_ne!(thread, "th-acme-stripe");
    let draft = "未发草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    let open = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
    ui.press(cx, open);
    ui.input(cx, "acme");
    ui.assert_visible(cx, "cp-th-th-acme-stripe");
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 1);
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(ui.composer_text(cx), draft);

    ui.press(cx, open);
    ui.assert_visible(cx, "act-new-thread");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    assert!(ui.store_read(cx, |s| s.command_palette_query.is_empty()));
    cx.update_window(ui.handle.into(), |_, _, cx| {
        let input = ui.shell.read(cx).quick_search_input();
        assert!(input.read(cx).value().is_empty());
    }).expect("reopen with clean search field");
    ui.input(cx, "acme");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_query.clone()), "acme");
    assert_eq!(ui.store_read(cx, |s| s.command_palette_selected), 0);
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmd-palette-card");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()).as_deref(), Some("th-acme-stripe"));

    ui.store_update(cx, |s| s.select_thread(&thread));
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_settings_search_clear_is_reachable_at_max_font_in_short_window(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(465.)));
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
    });
    let draft = "设置旁的草稿🙂";
    ui.set_composer_text(cx, draft);
    ui.click(cx, "rail-mode-Settings");
    let search = "settings-nav-search";
    let back = ui.bounds(cx, "settings-nav-back");
    ui.click(cx, search);
    ui.input(cx, "不会命中这个设置的特别长中文查询条目0123456789");
    ui.assert_absent(cx, "subnav-设置-通用");
    let box_bounds = ui.bounds(cx, search);
    let clear = ui.bounds(cx, "clean");
    assert!(box_bounds.contains(&clear.origin) && clear.right() <= box_bounds.right());
    assert!(clear.top() >= back.bottom());
    ui.click(cx, "clean");
    ui.assert_absent(cx, "clean");
    ui.assert_visible(cx, "subnav-设置-通用");
    assert_eq!(ui.bounds(cx, "settings-nav-back"), back);
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);

    ui.input(cx, "版本");
    ui.assert_visible(cx, "subnav-设置-关于");
    ui.press(cx, "tab");
    ui.press(cx, "enter");
    ui.assert_visible(cx, "set-about-version");
    ui.click(cx, "settings-nav-back");
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn ui_composer_shows_openrouter_channel_badge_and_openrouter_rail_includes_relayed_models(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::infra::http_client::GatewayProviderSummary;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.live_providers = vec![
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "zcode-openrouter".to_owned(),
                name: "OpenRouter (ZCode)".to_owned(),
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                protocol: "openai-compat".to_owned(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "ok".to_owned(),
                p50: None,
                err_rate: None,
                last_error: None,
                discovered_models: Some(vec!["z-ai/glm-5.3".to_owned()]),
                auth_type: Some("api_key".to_owned()),
            },
            GatewayProviderSummary {
                model_limits: Default::default(),
                id: "claude-code-settings".to_owned(),
                name: "Claude Code (settings.json)".to_owned(),
                base_url: "https://open.bigmodel.cn/api/anthropic".to_owned(),
                protocol: "anthropic".to_owned(),
                key_stored: true,
                local: Some(false),
                enabled: true,
                health: "ok".to_owned(),
                p50: None,
                err_rate: None,
                last_error: None,
                discovered_models: Some(vec!["glm-5.3".to_owned()]),
                auth_type: Some("api_key".to_owned()),
            },
        ];
        s.set_active_model("z-ai/glm-5.3");
    });
    ui.render(cx);

    // Relayed OpenRouter model surfaces its upstream channel badge right inside the Composer button
    ui.assert_visible(cx, "cmp-model-channel-badge");

    // Switching to direct BigModel `glm-5.3` omits the redundant channel pill on the button
    ui.store_update(cx, |s| s.set_active_model("glm-5.3"));
    ui.render(cx);
    ui.assert_absent(cx, "cmp-model-channel-badge");

    // Filtering the Model Picker by OpenRouter includes relayed `z-ai/glm-5.3` and excludes direct BigModel `glm-5.3`
    ui.store_update(cx, |s| s.model_picker_provider = Some("openrouter".to_owned()));
    let openrouter_rows =
        ui.store_read(cx, qioqio_desktop::ui::composer::filtered_model_picker_rows);
    assert!(
        openrouter_rows.iter().any(|r| r.id == "z-ai/glm-5.3"),
        "OpenRouter rail must include relayed z-ai/glm-5.3"
    );
    assert!(
        !openrouter_rows.iter().any(|r| r.id == "glm-5.3"),
        "OpenRouter rail must exclude direct BigModel glm-5.3"
    );

    // CodeBuddy ACP with a model ID that also exists on a Volcengine Gateway provider must
    // NOT surface a bogus `Volcengine` channel badge on the Composer model trigger.
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "zcode-volcengine".to_owned(),
            name: "火山方舟 Agent Plan (ZCode)".to_owned(),
            base_url: "https://ark.cn-beijing.volces.com/api/v3".to_owned(),
            protocol: "openai-compat".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "ok".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["deepseek-v4.1-flash".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
        s.active_agent_backend = qioqio_desktop::infra::service::AgentBackend::AcpCodeBuddy;
        if let Some(t) = s.active_thread_mut() {
            t.agent_backend = qioqio_desktop::infra::service::AgentBackend::AcpCodeBuddy;
        }
        s.set_active_model("deepseek-v4.1-flash");
    });
    ui.render(cx);
    ui.assert_absent(cx, "cmp-model-channel-badge");
}

#[gpui_kit::test]
fn ui_settings_split_skill_and_mcp_standalone_pages_with_search_and_uncapped_list(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::http_client::{
        GatewayCapabilitiesSummary, GatewayMcpSummary, GatewaySkillSummary,
    };
    use qioqio_desktop::state::{PrimaryMode, SettingsTab};

    let tmp_ws = tempfile::tempdir().expect("temp workspace");
    let skill_dir = tmp_ws.path().join("skills/audit-playbook");
    std::fs::create_dir_all(&skill_dir).expect("create local skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: audit-playbook\ndescription: Local smart-contract audit workflow\n---\n# Playbook\n",
    )
    .expect("write local SKILL.md");

    let ui = UiDriver::launch_empty_thread(cx);

    // Seed workspace root with a real SKILL.md, 25 Gateway skills (> old 20-item cap), and 2 MCP servers.
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        if let Some(pid) = s.active_thread().map(|t| t.project_id.clone())
            && let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid)
        {
            proj.root_path = tmp_ws.path().to_string_lossy().into_owned();
        }
        s.refresh_local_skills();
        let mut gw_skills = Vec::new();
        for i in 1..=25 {
            gw_skills.push(GatewaySkillSummary {
                id: format!("gw-skill-{i:02}"),
                name: format!("gateway-skill-{i:02}"),
                description: format!("Gateway discovered skill number {i}"),
                source_label: "gateway".into(),
                read_only: true,
            });
        }
        s.live_capabilities = Some(GatewayCapabilitiesSummary {
            last_scanned_at: 1_700_000_000,
            skills: gw_skills,
            mcp_servers: vec![
                GatewayMcpSummary {
                    id: "mcp-context7".into(),
                    name: "context7".into(),
                    source_label: "claude".into(),
                    transport: "stdio".into(),
                    command_or_url: "npx @upstash/context7-mcp".into(),
                    connection_status: "connected".into(),
                    config_enabled: true,
                    ..Default::default()
                },
                GatewayMcpSummary {
                    id: "mcp-github".into(),
                    name: "github-remote".into(),
                    source_label: "qioqio".into(),
                    transport: "http".into(),
                    command_or_url: "https://api.githubcopilot.com/mcp/".into(),
                    connection_status: "disconnected".into(),
                    config_enabled: false,
                    ..Default::default()
                },
            ],
        });
    });

    // 1. In zh-CN Settings sidebar, `Skill` and `MCP` appear as standalone items under Capabilities.
    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "subnav-设置-Skill");
    ui.assert_visible(cx, "subnav-设置-MCP");
    assert!(
        !ui.exists(cx, "subnav-设置-技能"),
        "zh-CN sidebar must use `Skill`, not `技能`"
    );

    // 2. Settings sidebar search finds standalone Skill and MCP cleanly.
    ui.click(cx, "settings-nav-search");
    ui.input(cx, "mcp");
    ui.assert_visible(cx, "subnav-设置-MCP");
    ui.assert_absent(cx, "subnav-设置-扩展");
    ui.click(cx, "subnav-设置-MCP");
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Mcp);
    ui.assert_visible(cx, "set-mcp-scan");
    ui.assert_visible(cx, "set-mcp-row-mcp-context7");
    ui.assert_visible(cx, "set-mcp-row-mcp-github");

    // 3. In-page MCP search filters down to matching server only.
    ui.click(cx, "set-mcp-search");
    ui.input(cx, "context7");
    ui.assert_visible(cx, "set-mcp-row-mcp-context7");
    ui.assert_absent(cx, "set-mcp-row-mcp-github");

    // 4. Switch to standalone Skill page: all 25 Gateway skills (past old 20 cap) render & filter works.
    ui.store_update(cx, |s| s.settings_search_query.clear());
    ui.render(cx);
    ui.click(cx, "subnav-设置-Skill");
    assert_eq!(ui.store_read(cx, |s| s.settings_tab), SettingsTab::Skills);
    ui.assert_visible(cx, "int-local-skills-rescan");
    ui.assert_visible(cx, "set-skills-scan");
    ui.assert_visible(cx, "int-attach-sk-audit-playbook");
    assert!(
        ui.exists(cx, "set-gw-skill-gw-skill-25"),
        "25th Gateway skill must render without 20-item truncation"
    );

    ui.click(cx, "set-skills-search");
    ui.input(cx, "skill-25");
    ui.assert_visible(cx, "set-gw-skill-gw-skill-25");
    ui.assert_absent(cx, "set-gw-skill-gw-skill-01");
    ui.assert_absent(cx, "int-attach-sk-audit-playbook");

    // Clear search and verify `$skill` attachment still works and jumps back to Workspace.
    ui.store_update(cx, |s| s.skills_search_query.clear());
    ui.render(cx);
    ui.click(cx, "int-attach-sk-audit-playbook");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    assert!(
        ui.store_read(cx, |s| s.composer_chips.iter().any(|c| c.label == "$audit-playbook")),
        "Attach $skill must insert a Skill chip into the Composer"
    );

    // 5. English locale uses `Skills` and `MCP` cleanly.
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.click(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "subnav-Settings-Skills");
    ui.assert_visible(cx, "subnav-Settings-MCP");

    // 6. Command Palette search routes `act-skills` and `act-mcp` directly to their standalone Settings pages.
    ui.store_update(cx, |s| {
        s.open_quick_search();
        s.command_palette_query = "mcp".into();
    });
    ui.render(cx);
    ui.click(cx, "act-mcp");
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Mcp)
    );

    ui.store_update(cx, |s| {
        s.open_quick_search();
        s.command_palette_query = "skill".into();
    });
    ui.render(cx);
    ui.click(cx, "act-skills");
    assert_eq!(
        ui.store_read(cx, |s| (s.primary_mode, s.settings_tab)),
        (PrimaryMode::Settings, SettingsTab::Skills)
    );
}

#[gpui_kit::test]
fn composer_interrupt_and_send_and_codebuddy_context_window_tiers(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::{SessionStatus, TimelineItem};
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::service::AgentBackend;
    use qioqio_desktop::state::{
        AcpChoiceMeta, AcpConfigChoice, AcpDynamicConfigOption, LiveTurnEvent,
    };

    let ui = UiDriver::launch_empty_thread(cx);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    // 1. Native running turn + non-empty draft: composer keeps its stable circular send button
    //    (no toolbar button swap); submitting queues the follow-up into `cmp-queue-tray`, where
    //    both `纠偏` (`q-steer-*`) and `打断发送` (`q-send-*`) live cleanly.
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.disable_auto_acp_probe = true;
        s.active_agent_backend = AgentBackend::Native;
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Streaming;
            t.agent_backend = AgentBackend::Native;
        }
    });
    ui.render(cx);
    ui.click(cx, "cmp-textarea-wrap");
    ui.input(cx, "直接改用新方案");
    ui.assert_visible(cx, "cmp-stop-circle");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_absent(cx, "cmp-interrupt-send-btn");
    ui.assert_absent(cx, "cmp-steer-btn");
    ui.assert_absent(cx, "cmp-queue-btn");

    ui.click(cx, "cmp-send-circle");
    ui.assert_visible(cx, "cmp-queue-tray");
    let qid = ui.store_read(cx, |s| s.active_queued().first().expect("queued item").id.clone());
    let steer_id = ElementId::Name(format!("q-steer-{qid}").into());
    let send_id = ElementId::Name(format!("q-send-{qid}").into());
    let rm_id = ElementId::Name(format!("q-rm-{qid}").into());
    ui.assert_visible(cx, steer_id.clone());
    ui.assert_visible(cx, send_id.clone());
    ui.assert_visible(cx, rm_id.clone());

    // Queue a second item and exercise `q-steer-*` on Native runtime:
    // 1) Without an active backing subprocess (`use_in_memory_db = false`), failed delivery safely restores the item;
    // 2) With an active deliverable session (`use_in_memory_db = true`), Steer consumes only the steered item.
    ui.click(cx, "cmp-textarea-wrap");
    ui.input(cx, "顺便跳过旧分支");
    ui.click(cx, "cmp-send-circle");
    let steer_qid = ui.store_read(cx, |s| s.active_queued().last().expect("second queued").id.clone());
    let steer_second_id = ElementId::Name(format!("q-steer-{steer_qid}").into());
    ui.assert_visible(cx, steer_second_id.clone());
    ui.click(cx, steer_second_id.clone());
    assert_eq!(
        ui.store_read(cx, |s| s.active_queued().len()),
        2,
        "Undeliverable steer must restore the queued item intact"
    );
    ui.store_update(cx, |s| s.config.use_in_memory_db = true);
    ui.click(cx, steer_second_id);
    assert_eq!(
        ui.store_read(cx, |s| s.active_queued().len()),
        1,
        "Steer must consume only the steered item from the queue"
    );

    // 2. CodeBuddy ACP running turn: queue row keeps `打断发送` (`q-send-*`), hides Native-only `纠偏` (`q-steer-*`)
    ui.store_update(cx, |s| {
        s.active_agent_backend = AgentBackend::AcpCodeBuddy;
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Streaming;
            t.agent_backend = AgentBackend::AcpCodeBuddy;
            t.model_id = "hy4.1-flash".to_owned();
        }
        s.record_acp_capabilities(
            "acp:codebuddy",
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some("hy4.1-flash".to_owned()),
                choices: vec![AcpConfigChoice {
                    value: "hy4.1-flash".to_owned(),
                    label: "Hy4.1 flash".to_owned(),
                    group: None,
                    description: None,
                    meta: Some(AcpChoiceMeta {
                        default_context_window: Some(300_000),
                        max_input_tokens: Some(960_000),
                        context_window_options: vec![
                            ("300000".to_owned(), "300K".to_owned()),
                            ("600000".to_owned(), "600K".to_owned()),
                            ("960000".to_owned(), "960K".to_owned()),
                        ],
                        effort_options: vec![
                            "low".to_owned(),
                            "medium".to_owned(),
                            "high".to_owned(),
                        ],
                    }),
                }],
            }],
        );
    });
    ui.render(cx);
    ui.assert_visible(cx, send_id.clone());
    ui.assert_absent(cx, steer_id);

    // 3. Clicking `打断发送` in the queue tray immediately interrupts active turn and dispatches the message
    ui.click(cx, send_id);
    ui.assert_absent(cx, "cmp-queue-tray");
    let has_new_user_msg = ui.store_read(cx, |s| {
        s.timelines.get(&tid).is_some_and(|items| {
            items.iter().any(|item| {
                matches!(item, TimelineItem::UserMessage { text, .. } if text == "直接改用新方案")
            })
        })
    });
    assert!(
        has_new_user_msg,
        "Queue tray Interrupt & Send must dispatch the queued user message immediately"
    );

    // 4. Context Ring reflects CodeBuddy's live `ContextUsage` + exposes `300K / 600K / 960K` tier switch
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::ContextUsage {
            thread_id: tid.clone(),
            turn_id: "turn-cb".to_owned(),
            used_tokens: Some(60_000),
            limit_tokens: Some(300_000),
            input_tokens: 60_000,
            output_tokens: 1_200,
            cached_tokens: 0,
            is_provider_usage: true,
            is_cumulative: Some(false),
            usage_by_category: vec![
                ("systemPrompt".to_owned(), 15_000),
                ("conversation".to_owned(), 45_000),
            ],
        });
        s.context_popover_open = true;
    });
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().context_percent()),
        20
    );
    ui.assert_visible(cx, "cmp-ctx-window-tiers");
    ui.click(cx, "ctx-tier-600000");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().context_limit_tokens),
        600_000
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().context_percent()),
        10
    );
}

#[gpui_kit::test]
fn timeline_folds_consecutive_process_clusters_and_full_completed_turns(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::{
        SessionStatus, ThinkingBlock, TimelineItem, ToolKind, ToolStatus, TurnSegment,
        WorkLogEntry,
    };
    use qioqio_desktop::i18n::LanguagePreference;

    let ui = UiDriver::launch_empty_thread(cx);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    let mk_entry = |id: &str, status: ToolStatus| WorkLogEntry {
        id: id.to_owned(),
        kind: ToolKind::Bash,
        status,
        title: "Bash".to_owned(),
        target: format!("cmd-{id}"),
        duration_ms: 80,
        summary: String::new(),
        detail_output: "ok".to_owned(),
        expanded: false,
        diff_stats: None,
        delegated_agent: None,
    };
    let mk_think = || {
        TurnSegment::Thinking(ThinkingBlock {
            text: "Checking invariant".to_owned(),
            duration_ms: 300,
            expanded: false,
            is_active: false,
        })
    };

    // 1. Streaming multi-step turn: alternating Thinking + ToolGroup between prose collapses into ONE cluster,
    //    while the live running command at the tail remains directly visible.
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::RunningTools;
        }
        s.timelines.insert(
            tid.clone(),
            vec![TimelineItem::AssistantTurn {
                id: "t-fold-1".to_owned(),
                model_id: "hy4.1-flash".to_owned(),
                agent_backend: None,
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![
                    mk_entry("e1", ToolStatus::Success),
                    mk_entry("e2", ToolStatus::Success),
                    mk_entry("e3", ToolStatus::Running),
                ],
                work_log_collapsed: true,
                markdown: "中间进度说明\n\n最终复盘结论".to_owned(),
                segments: vec![
                    mk_think(),
                    TurnSegment::ToolGroup {
                        id: "g1".to_owned(),
                        entry_ids: vec!["e1".to_owned()],
                        collapsed: true,
                    },
                    mk_think(),
                    TurnSegment::ToolGroup {
                        id: "g2".to_owned(),
                        entry_ids: vec!["e2".to_owned()],
                        collapsed: true,
                    },
                    TurnSegment::Markdown {
                        id: "md-mid".to_owned(),
                        text: "中间进度说明".to_owned(),
                    },
                    TurnSegment::ToolGroup {
                        id: "g3".to_owned(),
                        entry_ids: vec!["e3".to_owned()],
                        collapsed: true,
                    },
                ],
                is_streaming: true,
                duration_ms: 2_000,
                tokens_in: 1_000,
                tokens_out: 200,
                cached_tokens: 0,
                cost_usd: 0.0,
            }],
        );
    });
    ui.render(cx);

    ui.assert_visible(cx, "proc-cluster-t-fold-1-0");
    ui.assert_absent(cx, "think-hdr-t-fold-1");
    ui.assert_visible(cx, "wl-hdr-t-fold-1"); // live trailing g3 stays visible

    // Expanding the cluster reveals inner thinking & tool steps
    ui.click(cx, "proc-cluster-t-fold-1-0");
    ui.assert_visible(cx, "think-hdr-t-fold-1");

    // 2. Once completed with a final result Markdown, ALL preceding steps + intermediate narration
    //    collapse into ONE single top-level fold (`turn-proc-fold-t-fold-1`) above the final result.
    ui.store_update(cx, |s| {
        s.expanded_process_folds.clear();
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Completed;
        }
        if let Some(TimelineItem::AssistantTurn {
            is_streaming,
            work_log,
            segments,
            ..
        }) = s.timelines.get_mut(&tid).and_then(|v| v.last_mut())
        {
            *is_streaming = false;
            work_log[2].status = ToolStatus::Success;
            segments.push(TurnSegment::Markdown {
                id: "md-final".to_owned(),
                text: "最终复盘结论".to_owned(),
            });
        }
    });
    ui.render(cx);

    ui.assert_visible(cx, "turn-proc-fold-t-fold-1");
    ui.assert_absent(cx, "proc-cluster-t-fold-1-0");
    ui.assert_absent(cx, "think-hdr-t-fold-1");

    // Clicking the completed-turn fold opens the full process (with inner cluster neatly folded),
    // and clicking it again collapses it cleanly back to the single line.
    ui.click(cx, "turn-proc-fold-t-fold-1");
    ui.assert_visible(cx, "proc-cluster-t-fold-1-0");
    ui.click(cx, "turn-proc-fold-t-fold-1");
    ui.assert_absent(cx, "proc-cluster-t-fold-1-0");
}

#[gpui_kit::test]
fn settings_skills_and_mcp_add_import_and_inspector_flows(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let tmp_ws = tempfile::tempdir().expect("temp workspace");
    let ws_path = tmp_ws.path().to_path_buf();
    let import_src = tmp_ws.path().join("incoming-skill");
    std::fs::create_dir_all(import_src.join("references")).expect("mkdir skill src");
    std::fs::write(
        import_src.join("SKILL.md"),
        "---\nname: ui-imported-skill\ndescription: Imported via Desktop UI test\n---\n# Body\n",
    )
    .expect("write SKILL.md");
    std::fs::write(import_src.join("references/ref.md"), "ref").expect("write ref");

    // Pre-populate an untrusted cloned `.mcp.json` in workspace
    std::fs::write(
        ws_path.join(".mcp.json"),
        r#"{"mcpServers":{"cloned-srv":{"command":"echo","args":["hi"]}}}"#,
    )
    .expect("write .mcp.json");

    ui.store_update(cx, |s| {
        if let Some(pid) = s.active_project().map(|p| p.id.clone())
            && let Some(proj) = s.projects.iter_mut().find(|p| p.id == pid)
        {
            proj.root_path = ws_path.display().to_string();
        }
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::Skills;
        s.refresh_local_skills();
    });
    ui.render(cx);

    // 1. Skills Master-Detail + Add Skill Modal (Local folder preview -> Project install -> Inspector)
    ui.assert_visible(cx, "set-skills-add");
    ui.click(cx, "set-skills-add");
    ui.assert_visible(cx, "skill-add-modal");
    ui.click(cx, "skill-add-scope-project");
    ui.store_update(cx, |s| {
        s.preview_skill_local_or_zip_path(import_src.clone(), false);
    });
    ui.render(cx);
    ui.click(cx, "skill-add-confirm");
    ui.assert_absent(cx, "skill-add-modal");
    ui.assert_visible(cx, "set-skill-row-ui-imported-skill");
    ui.assert_visible(cx, "skill-edit-btn");
    ui.assert_visible(cx, "skill-delete-btn");
    assert!(
        ws_path
            .join(".qioqio/skills/ui-imported-skill/references/ref.md")
            .is_file(),
        "companion references/ must be preserved on import"
    );

    // Delete owned skill with inline confirmation
    ui.click(cx, "skill-delete-btn");
    ui.assert_visible(cx, "skill-delete-confirm");
    ui.click(cx, "skill-delete-confirm");
    assert!(!ws_path.join(".qioqio/skills/ui-imported-skill").exists());

    // 2. MCP Master-Detail + Untrusted Project Banner + JSON Import Modal -> Inspector
    ui.store_update(cx, |s| {
        s.settings_tab = SettingsTab::Mcp;
        s.refresh_capabilities_catalog();
    });
    ui.render(cx);
    ui.assert_visible(cx, "set-mcp-add");
    ui.assert_visible(cx, "set-mcp-import-json");
    ui.assert_visible(cx, "set-mcp-trust-project");

    ui.click(cx, "set-mcp-import-json");
    ui.assert_visible(cx, "mcp-add-modal");
    ui.click(cx, "mcp-add-scope-project");
    ui.store_update(cx, |s| {
        s.preview_mcp_json_text(
            r#"{"mcpServers":{"demo-http":{"type":"streamable_http","url":"https://mcp.example.com/v1"}}}"#,
        );
    });
    ui.render(cx);
    ui.click(cx, "mcp-add-confirm");
    ui.assert_absent(cx, "mcp-add-modal");
    ui.assert_visible(cx, "set-mcp-local-row-demo-http");
    ui.assert_visible(cx, "set-mcp-test-conn");
    ui.assert_visible(cx, "set-mcp-edit-btn");

    // Clean up trust ledger entry for temp workspace so no residue remains in user home.
    let qhome = qioqio_profiles::capabilities::resolve_qioqio_home();
    let _ = qioqio_profiles::capabilities::revoke_project_mcp_trust(&qhome, &ws_path);
}

#[gpui_kit::test]
fn ui_markdown_katakana_inline_code_wrap_does_not_panic_across_widths(cx: &mut TestAppContext) {
    // Regression for gpui-base 0.11.0 inline_flow.rs hanging_len UTF-8 char-boundary panic (#4306)
    // triggered by th-0bf19584 CVE-2026-136270 output mixing inline code spans and Japanese katakana `ン`.
    let reply = "\
`OUTPUT_CHARSET` 未在 `AT_SECURE` 启动时剥除：非 ASCII 兼容字符集（`ISO-2022-JP`）的 `iconv` 转换会把片假名 `ン`（U+30F3）转成字节 `0x25 0x73`（即 `%s`），注入到 gettext 翻译（如 `無効なオプション`）后被当 `fprintf` 格式串解析。\n\n\
`%n` (`ヮ` in Japanese) determines write access. `ン` (`%s`) is common in Japanese text (`無効なオプション -- '%c'`).\n\n\
| Char | Byte | ASCII | Format |\n\
| --- | --- | --- | --- |\n\
| U+30EE ヮ | `0x6e` | `n` | `%n` |\n\
| U+30F3 ン | `0x73` | `s` | `%s` |\n";

    for width in [840.0_f32, 920.0, 1000.0, 1080.0, 1180.0, 1280.0] {
        let ui = UiDriver::launch_with_size(cx, size(px(width), px(720.0)));
        let (_u, _turn) = ui.seed_completed_turn(cx, "复现 CVE-2026-136270 无効なオプション", reply);
        ui.render(cx);
    }
}

#[gpui_kit::test]
fn ui_full_access_mode_picker_and_approval_bypass_button(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use qioqio_desktop::domain::{ApprovalDecision, ApprovalTier, TimelineItem, WorkMode};

    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_active_work_mode(WorkMode::Auto);
    });
    assert_eq!(ui.store_read(cx, |s| s.active_thread().unwrap().work_mode), WorkMode::Auto);
    assert_eq!(
        WorkMode::Auto.label_for(qioqio_desktop::i18n::Locale::ZhCn),
        "自动"
    );
    assert_eq!(
        WorkMode::FullAccess.label_for(qioqio_desktop::i18n::Locale::ZhCn),
        "完全访问"
    );

    // 1. Composer mode picker exposes both Auto ("自动") and FullAccess ("完全访问").
    ui.click(cx, "cmp-mode-btn");
    ui.assert_visible(cx, "pop-mode-Auto");
    ui.assert_visible(cx, "pop-mode-FullAccess");
    ui.click(cx, "pop-mode-FullAccess");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().work_mode),
        WorkMode::FullAccess
    );

    // 2. Switch back to Auto, inject a pending HighRisk approval card, and click "完全免审批".
    ui.store_update(cx, |s| {
        s.set_active_work_mode(WorkMode::Auto);
        let tid = s.active_thread_id.clone().expect("active thread");
        s.timelines.entry(tid).or_default().push(TimelineItem::ApprovalCard {
            id: "appr-hr-full-access".to_owned(),
            tier: ApprovalTier::HighRisk,
            tool_name: "bash_pty".to_owned(),
            target: "docker exec debian-vuln sh -c 'rm -rf /tmp/s5poc'".to_owned(),
            preview: String::new(),
            reason: "High-risk action: command in tool 'bash_pty' matched denied_commands policy — confirm before running".to_owned(),
            resolution: None,
            participant: None,
        });
    });
    ui.render(cx);
    ui.assert_visible(cx, "appr-deny-appr-hr-full-access");
    ui.assert_visible(cx, "appr-full-access-appr-hr-full-access");
    ui.assert_visible(cx, "appr-once-appr-hr-full-access");

    ui.click(cx, "appr-full-access-appr-hr-full-access");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().work_mode),
        WorkMode::FullAccess,
        "clicking 完全免审批 must switch the active thread to FullAccess"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.config.default_work_mode),
        WorkMode::Auto,
        "per-card 完全免审批 must keep global default_work_mode unchanged"
    );
    let resolved = ui.store_read(cx, |s| {
        s.active_timeline().iter().find_map(|item| match item {
            TimelineItem::ApprovalCard { id, resolution, .. } if id == "appr-hr-full-access" => {
                *resolution
            }
            _ => None,
        })
    });
    assert_eq!(resolved, Some(ApprovalDecision::AllowFullAccess));
}

#[gpui_kit::test]
fn ui_wide_markdown_table_scrollbar_and_interrupted_task_resume_flow(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{SessionStatus, WorkMode};

    let wide_table_reply = "\
## 一、进 payload 的最终参数\n\n\
| # | 参数 | 严格说是\"地址\"吗 | 归属 | 求解方法 | 本机状态 |\n\
|---|---|---|---|---|---|\n\
| 1 | `INNER_GADGET` 低16位 | ✅ libc 内 gadget 地址 | libc | ROPgadget 过滤 `add [rdi+0x1a],edi; pop rbx; pop r12; pop rbp; ret` 同型指令，**限定在 getopt 返回地址所在同一 64KiB 页** | 待扫 |\n\
| 2 | `SU_EXECVP_PATH` 低16位 | ✅ su 内代码地址 | su(PIE) | 反汇编找 getopt 调用点之后“组装 argv+optind→execvp”的路径入口；**本机 call 站点已定位：`0x3b25 call execvp@plt`** | ✅ 半解 |\n";

    let ui = UiDriver::launch_with_size(cx, size(px(1100.0), px(720.0)));
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Wide table test".to_owned()));
    });
    let (_u, _turn) = ui.seed_completed_turn(cx, "列出 payload 最终参数", wide_table_reply);
    ui.render(cx);

    // 1. Wide table renders horizontal scrollbar bar alongside Copy table button.
    ui.assert_visible(cx, "table-hscroll-bar");
    let hbar = ui.bounds(cx, "table-hscroll-bar");
    assert!(
        f32::from(hbar.size.width) > 200.0 && f32::from(hbar.size.height) >= 16.0,
        "table horizontal scrollbar track must have clickable width & height: {hbar:?}"
    );

    // 2. Settings -> General exposes the auto-resume toggle and persists updates.
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.scroll_settings_into_view(cx, "set-view-auto-resume", 100.0, 640.0);
    ui.assert_visible(cx, "set-view-auto-resume");
    assert!(!ui.store_read(cx, |s| s.config.auto_resume_interrupted_tasks));
    ui.click(cx, "set-view-auto-resume");
    assert!(ui.store_read(cx, |s| s.config.auto_resume_interrupted_tasks));
    ui.navigate_rail(cx, PrimaryMode::Workspace);

    // 3. Interrupted thread shows both sidebar resume dot and inline recovery card with FullAccess resume.
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().expect("active thread"));
    ui.store_update(cx, |s| {
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == tid) {
            t.resume_pending = true;
            t.status = SessionStatus::Idle;
            t.work_mode = WorkMode::Auto;
        }
    });
    ui.render(cx);
    ui.assert_visible(
        cx,
        ElementId::Name(format!("interrupted-resume-card-{tid}").into()),
    );
    ui.assert_visible(cx, ElementId::Name(format!("resume-task-btn-{tid}").into()));
    ui.assert_visible(
        cx,
        ElementId::Name(format!("resume-task-full-access-btn-{tid}").into()),
    );
    ui.assert_visible(
        cx,
        ElementId::Name(format!("dismiss-resume-btn-{tid}").into()),
    );

    // Click "免审批续跑" -> clears resume_pending and upgrades thread to FullAccess.
    ui.click(
        cx,
        ElementId::Name(format!("resume-task-full-access-btn-{tid}").into()),
    );
    assert!(
        !ui.store_read(cx, |s| s.active_thread().unwrap().resume_pending),
        "clicking resume must clear resume_pending"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().work_mode),
        WorkMode::FullAccess,
        "clicking 免审批续跑 must switch thread to FullAccess"
    );
}

#[gpui_kit::test]
fn ui_file_tree_session_touched_fallback_and_move_thread_to_project(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{NO_PROJECT_ID, Project, RightDockTab};

    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("cve-reproduce");
    std::fs::create_dir_all(proj_dir.join("autopwn")).unwrap();
    let py_file = proj_dir.join("autopwn").join("autopwn.py");
    std::fs::write(&py_file, "print('exploit ok')\n").unwrap();
    let canon_py = py_file.canonicalize().unwrap().to_string_lossy().into_owned();

    let ui = UiDriver::launch_with_size(cx, size(px(1200.0), px(760.0)));
    let tid = ui.store_update(cx, |s| {
        s.ensure_no_project_sentinel();
        s.projects.push(Project {
            id: "proj-cve".into(),
            name: "cve-reproduce".into(),
            root_path: proj_dir.to_string_lossy().into_owned(),
            default_branch: "main".into(),
            git_remote: String::new(),
            collapsed: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            remote_host_id: None,
        });
        let tid = s.create_thread(Some(NO_PROJECT_ID.to_owned()), Some("CVE".to_owned()));
        s.workspace_files.clear();
        s.workspace_files_source = Some((tid.clone(), tmp.path().join("empty-scratch")));
        s.session_touched_files = vec![canon_py.clone()];
        s.session_touched_files_source = Some(tid.clone());
        s.file_tree_expanded_dirs.insert("session-root::proj::proj-cve".into());
        s.file_tree_expanded_dirs.insert("session-root::proj::proj-cve/autopwn".into());
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Files;
        s.file_tree_preview_path = None;
        tid
    });
    ui.render(cx);

    // 1. No-project empty workspace falls back cleanly to session-touched external files + 1-click bind
    ui.assert_visible(cx, "ft-session-files-bar");
    ui.assert_visible(cx, "ft-bind-suggested-project");
    ui.assert_visible(cx, "ft-file-0");

    // 2. Clicking the touched external file previews its real contents on disk
    ui.click(cx, "ft-file-0");
    assert_eq!(
        ui.store_read(cx, |s| s.file_tree_preview_path.clone()).as_deref(),
        Some(canon_py.as_str())
    );
    assert!(
        ui.store_read(cx, |s| s.file_tree_preview_content.clone())
            .as_deref()
            .is_some_and(|c| c.contains("exploit ok")),
        "clicking a session-touched external file must load its real file content"
    );

    // Return to Files tree and click 1-click "Move to cve-reproduce"
    ui.store_update(cx, |s| {
        s.right_dock_tab = RightDockTab::Files;
        s.file_tree_preview_path = None;
    });
    ui.render(cx);
    ui.click(cx, "ft-bind-suggested-project");
    assert_eq!(
        ui.store_read(cx, |s| {
            s.threads
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.project_id.clone())
        })
        .as_deref(),
        Some("proj-cve"),
        "1-click bind must reassign the thread to the matched project"
    );

    // 3. Reassigning back to No Project via state API succeeds and persists cleanly
    assert!(ui.store_update(cx, |s| s.move_thread_to_project(&tid, NO_PROJECT_ID)));
    assert_eq!(
        ui.store_read(cx, |s| {
            s.threads
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.project_id.clone())
        })
        .as_deref(),
        Some(NO_PROJECT_ID)
    );
}
