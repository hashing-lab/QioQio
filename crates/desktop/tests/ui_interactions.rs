//! Headless GPUI UI interaction & layout regression tests for `qioqio-desktop`.
//!
//! Run with:
//! ```bash
//! cargo test -p qioqio-desktop --test ui_interactions
//! ```

mod ui_harness;

use gpui_kit::{ElementId, TestAppContext};

use qioqio_desktop::domain::{PresetId, ReasoningEffort, SidebarViewMode, TimelineItem, WorkMode};
use qioqio_desktop::infra::env_check::{DetectedCredentialKind, DetectedLocalCredential};
use qioqio_desktop::infra::service::AgentBackend;
use qioqio_desktop::state::{LiveTurnEvent, PrimaryMode, ResourcesTab, SettingsTab};

use ui_harness::UiDriver;

/// Verifies the redesigned unified Model + Reasoning + Routing popover:
/// - Clicking Provider rail filter keeps popover open
/// - Clicking a Model selects it live AND keeps popover open (does not kick user out)
/// - Clicking Reasoning effort selects it live AND keeps popover open
/// - Clicking Routing (`Adaptive`) toggles M6 routing AND keeps popover open
/// - Clicking `Done` dismisses the popover cleanly
#[gpui_kit::test]
fn ui_model_picker_stays_open_across_model_effort_routing_and_closes_on_done(
    cx: &mut TestAppContext,
) {
    let ui = UiDriver::launch_empty_thread(cx);

    ui.open_model_picker(cx);
    ui.assert_visible(cx, "mdl-rail-all");
    ui.assert_visible(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "pop-eff-Max");
    ui.assert_visible(cx, "mdl-route-adaptive");

    // 1. Filter by Anthropic / Claude on left brand rail -> stays open
    ui.click(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "mdl-picker-done");
    assert_eq!(
        ui.store_read(cx, |s| s.model_picker_provider.clone()).as_deref(),
        Some("claude")
    );

    // 2. Click second Claude model (Claude Opus 4.5) -> selects model AND stays open
    ui.click(cx, "pop-cat-mdl-1");
    ui.assert_visible(cx, "mdl-picker-done");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "claude-opus-4-5"
    );

    // 3. Click Reasoning effort Max -> updates effort AND stays open
    ui.click(cx, "pop-eff-Max");
    ui.assert_visible(cx, "mdl-picker-done");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().reasoning_effort),
        ReasoningEffort::Max
    );

    // 4. Toggle M6 Adaptive Routing -> updates config AND stays open
    ui.click(cx, "mdl-route-adaptive");
    ui.assert_visible(cx, "mdl-picker-done");
    assert!(ui.store_read(cx, |s| s.config.adaptive_plugin_routing));

    // 5. Explicit Done button dismisses popover cleanly
    ui.close_model_picker(cx);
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

    // 5. Trigger switch again and Confirm -> opens brand-new Codex session with compressed handoff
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

    let first_prompt_in_new_session = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    });
    assert!(
        first_prompt_in_new_session.contains("Claude Code → Codex"),
        "expected handoff header in new session, got: {first_prompt_in_new_session}"
    );
    assert!(
        first_prompt_in_new_session.contains("Inspect the rate limiter middleware"),
        "expected compressed prior user goal in new session"
    );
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
/// - User `[Revert]` button truncates timeline before that message and restores prompt to composer
#[gpui_kit::test]
fn ui_message_actions_fork_and_revert_restore_composer(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let orig_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    let (_u1, t1) = ui.seed_completed_turn(cx, "Step one prompt", "Step one response");
    let (u2, _t2) = ui.seed_completed_turn(cx, "Step two editable prompt", "Step two response");

    // 1. Click Fork on the first assistant turn
    let fork_id = ElementId::Name(format!("fork-turn-{t1}").into());
    ui.assert_visible(cx, fork_id.clone());
    ui.click(cx, fork_id);

    let forked_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(forked_tid, orig_tid);
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 2);

    // 2. Return to original thread and click Revert on second user message
    ui.store_update(cx, |s| s.select_thread(&orig_tid));
    let revert_id = ElementId::Name(format!("usr-revert-btn-{u2}").into());
    ui.assert_visible(cx, revert_id.clone());
    ui.click(cx, revert_id);

    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), 2);
    assert_eq!(ui.composer_text(cx), "Step two editable prompt");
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

/// Verifies Phase 1 Orca layout, bottom status bar alignment & typography invariants:
/// 1. 28px StatusBar controls (`rail-mode-Settings`, `sb-status-gw`, `sb-status-lang`, `sb-status-theme`, `sb-status-dev`)
///    align horizontally and stay inside the status bar
/// 2. Bottom bar quick toggles switch locale, Obsidian/Studio theme, and unlock the Dev Drawer
/// 3. Sidebar search toggle reveals search input and unified font size presets (`14 / 16 / 18 / 20`) apply cleanly
#[gpui_kit::test]
fn ui_layout_alignment_and_unified_font_size_presets(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::{RightDockTab, ThemePreference};
    use qioqio_desktop::i18n::Locale;

    let ui = UiDriver::launch_with_preset(cx, PresetId::MultiFileDiffAndCheckpoints);

    // 1. 28px Global Bottom Status Bar horizontal alignment & containment
    ui.assert_visible(cx, "global-status-bar");
    ui.assert_visible(cx, "rail-mode-Settings");
    ui.assert_visible(cx, "sb-status-gw");
    ui.assert_visible(cx, "sb-status-lang");
    ui.assert_visible(cx, "sb-status-theme");
    ui.assert_visible(cx, "sb-status-dev");
    ui.assert_horizontally_aligned(cx, "rail-mode-Settings", "sb-status-gw", 2.0);
    ui.assert_horizontally_aligned(cx, "rail-mode-Settings", "sb-status-lang", 2.0);
    ui.assert_horizontally_aligned(cx, "rail-mode-Settings", "sb-status-theme", 2.0);
    ui.assert_horizontally_aligned(cx, "rail-mode-Settings", "sb-status-dev", 2.0);

    // 2. Quick Theme & Language toggles in StatusBar
    let before_loc = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    ui.click(cx, "sb-status-lang");
    let after_loc = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(before_loc, after_loc, "sb-status-lang must toggle EN <-> ZH live");
    ui.click(cx, "sb-status-lang");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale), before_loc);

    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Dark
    );
    ui.click(cx, "sb-status-theme");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Light
    );
    ui.click(cx, "sb-status-theme");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Dark
    );
    let _ = Locale::EnUs;

    // 3. Clicking bottom-bar Dev toggles DevPanel and unlocks mock presets cleanly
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

    // 5. Navigate to Settings -> General via StatusBar and test font size presets (14 -> 20 -> 16)
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.store_update(cx, |s| s.settings_tab = SettingsTab::General);

    ui.click(cx, "set-font-preset-14");
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 14.0).abs() < 0.01);

    ui.click(cx, "set-font-preset-20");
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 20.0).abs() < 0.01);

    ui.click(cx, "set-font-preset-16");
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 16.0).abs() < 0.01);
}

/// Verifies Command Palette opens via Sidebar `Add Project` button and dismisses cleanly via back button.
#[gpui_kit::test]
fn ui_command_palette_opens_and_closes_cleanly(cx: &mut TestAppContext) {
    let ui = UiDriver::launch(cx);
    ui.assert_absent(cx, "cmd-palette-card");

    ui.click(cx, "sb-open-project");
    ui.assert_visible(cx, "cmd-palette-card");
    ui.assert_visible(cx, "cmd-pal-back");

    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");
}

/// Verifies Sidebar `Threads / Projects` segmented view switcher and `New Thread` button.
#[gpui_kit::test]
fn ui_sidebar_view_switcher_and_new_thread_flow(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_with_preset(cx, PresetId::MultiFileDiffAndCheckpoints);

    ui.click(cx, "sb-tab-projects");
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_view_mode),
        SidebarViewMode::Projects
    );

    ui.click(cx, "sb-tab-threads");
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_view_mode),
        SidebarViewMode::Workbench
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
    ui.assert_visible(cx, "set-lang-system");
    ui.assert_visible(cx, "set-lang-en");
    ui.assert_visible(cx, "set-lang-zh");

    let row_bounds = ui.find(cx, "set-language-row").bounds();
    for btn_id in ["set-lang-system", "set-lang-en", "set-lang-zh"] {
        let b = ui.find(cx, btn_id).bounds();
        assert!(
            b.left() >= row_bounds.left() && b.right() <= row_bounds.right(),
            "language button '{btn_id}' ({b:?}) overflowed language row ({row_bounds:?})"
        );
    }

    // Switch to Simplified Chinese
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

    // Switch to English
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

    // Switch back to Follow System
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
    assert!(
        ui.store_read(cx, |s| s.toasts.iter().any(|t| t.title.contains("Copied code"))),
        "clicking copy-code button must push info toast"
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

    // Toggle locale via global bottom status bar & inspect Settings Theme cards
    ui.click(cx, "sb-status-lang");
    let loc1 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    ui.navigate_rail(cx, PrimaryMode::Settings);
    ui.assert_visible(cx, "set-theme-system");
    ui.assert_visible(cx, "set-theme-light");
    ui.assert_visible(cx, "set-theme-dark");

    ui.click(cx, "set-theme-light");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::Light
    );
    ui.click(cx, "sb-status-lang");
    let loc2 = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(loc1, loc2, "sb-status-lang must toggle EN<->ZH cleanly");
    assert!(matches!(loc2, Locale::EnUs | Locale::ZhCn));
}
