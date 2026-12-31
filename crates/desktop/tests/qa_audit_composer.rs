//! QA audit — Composer interactions (toolbar, pickers, input states, send/stop, context ring).
//!
//! Verified element-ID ground truth at HEAD `192dd91` (probed on an empty 1360x900 thread):
//! - Toolbar: `cmp-card`, `cmp-attach-btn`, `cmp-backend-btn`, `cmp-effort-btn`, `cmp-mode-btn`,
//!   `cmp-model-btn`, `cmp-ctx-ring-btn`, `cmp-send-circle` (32x32), `cmp-history-prev`
//!   (only when prompt history exists), `strip-ws-toggle`. `cmp-stop-circle` replaces the send
//!   circle only while streaming (preset `PresetId::ActiveStreamingTurn`).
//! - Agent rows `pop-backend-{Native|AcpClaudeCode|AcpCodex|AcpAntigravity|AcpZcode|AcpPi}` +
//!   `cmp-manage-agents-btn` (`cmp-backend-popover` itself is NOT registered).
//! - Permission rows `pop-mode-{Act|Plan|Auto}` + `mdl-route-standard` / `mdl-route-adaptive`
//!   (`cmp-mode-popover` itself is NOT registered).
//! - Model picker: `cmp-model-panel`, `mdl-rail-*`, rows `pop-cat-mdl-{i}`, favorites
//!   `mdl-fav-pop-cat-mdl-{i}`, `mdl-search-clear` (only when search text is non-empty).
//! - Context ring: `cmp-ctx-popover-body`, `cmp-ctx-*` labels + exactly one compaction card
//!   (`ctx-compact-btn|unsupported|probe-failed|unknown`). Scrollable containers register only
//!   `NamedChild` paths — assert row anchors, never bare container ids.

mod qa_harness;
mod ui_harness;

use qioqio_desktop::domain::{PresetId, SessionStatus, TimelineItem, WorkMode};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::service::AgentBackend;
use qioqio_desktop::state::{IntegrationsTab, PrimaryMode};
use qa_harness::{QaCase, assert_in_viewport};
use ui_harness::UiDriver;

const VP: (f32, f32) = ui_harness::DEFAULT_VIEWPORT;

fn launch_en_empty(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

/// Seeds one healthy Anthropic provider with two discovered models (sonnet + opus).
fn seed_provider(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext) {
    use qioqio_desktop::infra::http_client::GatewayProviderSummary;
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

/// Layered close: Escape may dismiss only the focused overlay per press; loop up to 3 until
/// the panel id is absent (mirrors the `qa_nav_escape_closes_all_overlays` strategy).
fn close_overlay(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext, absent_id: &str) {
    let absent: gpui_kit::ElementId = absent_id.to_owned().into();
    for _ in 0..3 {
        if !ui.exists(cx, absent.clone()) {
            return;
        }
        ui.press(cx, "escape");
    }
    ui.assert_absent(cx, absent);
}

fn v_center(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext, id: &str) -> f32 {
    let b = ui.bounds(cx, id.to_owned());
    f32::from(b.origin.y) + f32::from(b.size.height) * 0.5
}

#[gpui_kit::test]
fn qa_composer_toolbar_buttons_visible_and_aligned(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_toolbar_buttons_visible_and_aligned");
    let ui = launch_en_empty(cx);

    for id in [
        "cmp-card",
        "cmp-attach-btn",
        "cmp-backend-btn",
        "cmp-effort-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-ctx-ring-btn",
        "cmp-send-circle",
    ] {
        assert_in_viewport(&ui, cx, id, VP, "composer toolbar");
    }
    // Conditional controls are exists-guarded (prompt history / workspace strip).
    if ui.exists(cx, "cmp-history-prev") {
        ui.assert_visible(cx, "cmp-history-prev");
    }
    if ui.exists(cx, "strip-ws-toggle") {
        ui.assert_visible(cx, "strip-ws-toggle");
    }

    let aligned = [
        "cmp-attach-btn",
        "cmp-backend-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-effort-btn",
        "cmp-ctx-ring-btn",
        "cmp-send-circle",
    ];
    let centers: Vec<(String, f32)> = aligned
        .iter()
        .map(|id| ((*id).to_owned(), v_center(&ui, cx, id)))
        .collect();
    let min_c = centers.iter().map(|(_, c)| *c).fold(f32::MAX, f32::min);
    let max_c = centers.iter().map(|(_, c)| *c).fold(f32::MIN, f32::max);
    assert!(
        max_c - min_c <= 3.0,
        "composer toolbar controls must share one vertical center within 3.0px, got spread {:.2}px: {centers:?}",
        max_c - min_c
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_multiline_cjk_emoji_roundtrip(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_multiline_cjk_emoji_roundtrip");
    let ui = launch_en_empty(cx);
    let draft = "修复 login.rs 的空指针\nFix the null deref 🧪 第二行";

    ui.set_composer_text(cx, draft);
    assert_eq!(
        ui.composer_text(cx),
        draft,
        "composer must round-trip multi-line CJK + emoji text verbatim"
    );

    // Multi-line `set_value` resets the caret to 0..0; move it to the end of the last line
    // (character offsets are UTF-16 units, matching the shell's own history helpers).
    let last_line = draft.rsplit('\n').next().unwrap_or("");
    let last_col = last_line.chars().map(char::len_utf16).sum::<usize>() as u32;
    ui.focus_composer(cx);
    ui.set_composer_cursor(cx, 1, last_col);
    ui.press(cx, "backspace");
    ui.press(cx, "backspace");
    ui.press(cx, "backspace");

    let after = ui.composer_text(cx);
    assert_eq!(
        after.chars().count(),
        draft.chars().count() - 3,
        "3 backspaces at end-of-text must delete exactly 3 characters"
    );
    assert!(
        draft.starts_with(after.as_str()),
        "backspaces at the end must leave a strict prefix, got {after:?} of {draft:?}"
    );

    ui.set_composer_text(cx, "");
    assert!(
        ui.composer_text(cx).is_empty(),
        "set_composer_text(\"\") must restore the empty composer"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_long_text_no_toolbar_regression(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_long_text_no_toolbar_regression");
    let ui = launch_en_empty(cx);
    let long = format!("{}{}", "x".repeat(4800), "中文混排".repeat(50));
    assert_eq!(long.chars().count(), 5000, "fixture must be 5000 chars");

    ui.set_composer_text(cx, long);
    assert_eq!(
        ui.composer_text(cx).chars().count(),
        5000,
        "composer must retain all 5000 characters (bytes differ for 中文)"
    );

    for id in [
        "cmp-card",
        "cmp-attach-btn",
        "cmp-backend-btn",
        "cmp-mode-btn",
        "cmp-model-btn",
        "cmp-ctx-ring-btn",
    ] {
        ui.assert_visible(cx, id);
    }
    let send = assert_in_viewport(&ui, cx, "cmp-send-circle", VP, "send circle under long text");
    assert!(
        f32::from(send.size.width) > 0.0 && f32::from(send.size.height) > 0.0,
        "send circle must keep non-zero size under long input"
    );
    ui.assert_absent(cx, "cmp-stop-circle");
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_empty_send_is_noop(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_empty_send_is_noop");
    let ui = launch_en_empty(cx);
    let before = ui.store_read(cx, |s| (s.threads.len(), s.active_thread_has_messages()));

    ui.click(cx, "cmp-send-circle");
    ui.render(cx);

    let after = ui.store_read(cx, |s| (s.threads.len(), s.active_thread_has_messages()));
    assert_eq!(
        after, before,
        "clicking send with an empty composer must not create threads or messages"
    );
    assert!(
        !ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_thread_has_messages),
        "active thread must stay empty after empty send"
    );
    assert!(
        ui.composer_text(cx).is_empty(),
        "composer must stay empty after empty send"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_send_creates_user_turn_and_clears_input(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_send_creates_user_turn_and_clears_input");
    let ui = launch_en_empty(cx);
    seed_provider(&ui, cx);

    ui.set_composer_text(cx, " audit the parser module ");
    ui.click(cx, "cmp-send-circle");

    assert!(
        ui.composer_text(cx).is_empty(),
        "send must clear the composer input immediately"
    );
    let (has_msg, turn_streaming, status) = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread after send");
        let items = s.timelines.get(&tid).expect("timeline after send");
        let has_msg = items
            .iter()
            .any(|i| matches!(i, TimelineItem::UserMessage { text, .. } if text.contains("audit the parser module")));
        let turn_streaming = items
            .iter()
            .any(|i| matches!(i, TimelineItem::AssistantTurn { is_streaming: true, .. }));
        (has_msg, turn_streaming, s.active_thread().map(|t| t.status))
    });
    assert!(
        has_msg,
        "timeline must contain the submitted UserMessage text 'audit the parser module' (trimmed)"
    );
    assert!(
        turn_streaming,
        "submit must open an AssistantTurn with is_streaming=true"
    );
    assert_eq!(
        status,
        Some(SessionStatus::Streaming),
        "active thread must enter Streaming right after send (submit sets it synchronously)"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_stop_visible_during_streaming(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_stop_visible_during_streaming");
    let ui = UiDriver::launch_with_preset(cx, PresetId::ActiveStreamingTurn);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));

    assert!(
        ui.store_read(cx, |s| s
            .active_thread()
            .is_some_and(|t| t.status.is_active_work())),
        "ActiveStreamingTurn preset must put the active thread in an active-work status"
    );
    ui.assert_visible(cx, "cmp-stop-circle");
    ui.assert_absent(cx, "cmp-send-circle");

    ui.store_update(cx, qioqio_desktop::state::DesktopStore::stop_active_stream);

    let (still_streaming, status) = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.clone().expect("active thread");
        let items = s.timelines.get(&tid).expect("timeline");
        let still_streaming = items
            .iter()
            .any(|i| matches!(i, TimelineItem::AssistantTurn { is_streaming: true, .. }));
        (still_streaming, s.active_thread().map(|t| t.status))
    });
    assert!(
        !still_streaming,
        "stop_active_stream must clear is_streaming on every AssistantTurn"
    );
    assert_eq!(status, Some(SessionStatus::Idle), "thread must return to Idle");
    ui.assert_visible(cx, "cmp-send-circle");
    ui.assert_absent(cx, "cmp-stop-circle");
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_agent_picker_lists_all_backends_and_switches(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_agent_picker_lists_all_backends_and_switches");
    let ui = launch_en_empty(cx);

    ui.open_agent_picker(cx);
    for id in [
        "pop-backend-Native",
        "pop-backend-AcpClaudeCode",
        "pop-backend-AcpCodex",
        "pop-backend-AcpAntigravity",
        "pop-backend-AcpZcode",
        "pop-backend-AcpCodeBuddy",
        "pop-backend-AcpPi",
    ] {
        ui.assert_visible(cx, id);
    }

    // Empty thread: request_agent_backend_switch switches immediately (no handoff dialog).
    ui.click(cx, "pop-backend-AcpCodex");
    let (backend, thread_backend) = ui.store_read(cx, |s| {
        (
            s.active_agent_backend,
            s.active_thread().map(|t| t.agent_backend),
        )
    });
    assert_eq!(
        backend,
        AgentBackend::AcpCodex,
        "picking pop-backend-AcpCodex must switch the store's active agent backend"
    );
    assert_eq!(
        thread_backend,
        Some(AgentBackend::AcpCodex),
        "empty-thread switch must also update the active thread's agent_backend"
    );
    close_overlay(&ui, cx, "pop-backend-Native");
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_agent_picker_footer_links_to_integrations(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_agent_picker_footer_links_to_integrations");
    let ui = launch_en_empty(cx);

    ui.open_agent_picker(cx);
    ui.assert_visible(cx, "cmp-manage-agents-btn");
    ui.click(cx, "cmp-manage-agents-btn");

    let (mode, stab, tab) = ui.store_read(cx, |s| (s.primary_mode, s.settings_tab, s.integrations_tab));
    assert_eq!(
        (mode, stab),
        (PrimaryMode::Settings, qioqio_desktop::state::SettingsTab::Extensions),
        "Manage Agents footer must navigate to Settings -> Extensions"
    );
    assert_eq!(
        tab,
        IntegrationsTab::Agents,
        "Manage Agents footer must land on the External Agents sub-tab"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_permission_picker_three_modes_and_routing(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_permission_picker_three_modes_and_routing");
    let ui = launch_en_empty(cx);

    ui.open_permission_picker(cx);
    for id in ["pop-mode-Act", "pop-mode-Plan", "pop-mode-Auto"] {
        ui.assert_visible(cx, id);
    }

    ui.click(cx, "pop-mode-Plan");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().map(|t| t.work_mode)),
        Some(WorkMode::Plan),
        "clicking pop-mode-Plan must set the active thread work_mode to Plan"
    );
    close_overlay(&ui, cx, "pop-mode-Act");

    // Reopen: footer routing toggle (Native backend only) must flip adaptive routing.
    ui.open_permission_picker(cx);
    ui.assert_visible(cx, "mdl-route-standard");
    ui.assert_visible(cx, "mdl-route-adaptive");
    // Route toggles do not dismiss the popover, so both clicks share one session.
    ui.click(cx, "mdl-route-adaptive");
    assert!(
        ui.store_read(cx, |s| s.config.adaptive_plugin_routing),
        "mdl-route-adaptive must enable config.adaptive_plugin_routing"
    );
    ui.click(cx, "mdl-route-standard");
    assert!(
        !ui.store_read(cx, |s| s.config.adaptive_plugin_routing),
        "mdl-route-standard must disable config.adaptive_plugin_routing"
    );
    close_overlay_soft(&ui, cx, "pop-mode-Act", "cmp-mode-btn");
    qa.pass();
}

/// Composer popovers share the QIOQIO-QA-0002 Escape trap. Dismiss ladder:
/// Escape x3 -> click composer body -> re-click the trigger (toggle). Whichever step
/// finally closes it, record the evidence for how many ladders were needed.
fn close_overlay_soft(
    ui: &UiDriver,
    cx: &mut gpui_kit::TestAppContext,
    popover_row: &str,
    trigger_id: &str,
) {
    let row: gpui_kit::ElementId = popover_row.to_owned().into();
    let mut ladders: Vec<&str> = Vec::new();
    for _ in 0..3 {
        if !ui.exists(cx, row.clone()) {
            return;
        }
        ui.press(cx, "escape");
    }
    if ui.exists(cx, row.clone()) {
        ladders.push("escape");
        ui.click(cx, "cmp-card");
    }
    if ui.exists(cx, row.clone()) {
        ladders.push("click-outside");
        ui.click(cx, trigger_id.to_owned());
    }
    if ui.exists(cx, row.clone()) {
        qa_harness::record(
            "qa_def_0002_agent_picker_escape_keyboard_trap",
            "FAIL",
            &format!(
                "composer popover row `{popover_row}` could not be dismissed by Escape, \
                 click-outside, or trigger toggle; ladders tried: {ladders:?}"
            ),
            0,
        );
    } else if !ladders.is_empty() {
        qa_harness::record(
            "qa_def_0002_agent_picker_escape_keyboard_trap",
            "FAIL",
            &format!(
                "composer popover row `{popover_row}` ignored Escape and click-outside; \
                 only the trigger toggle closed it (ladders: {ladders:?})"
            ),
            0,
        );
    }
    ui.assert_absent(cx, row);
}

#[gpui_kit::test]
fn qa_composer_model_picker_browse_select_favorite(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_model_picker_browse_select_favorite");
    let ui = launch_en_empty(cx);
    seed_provider(&ui, cx);

    ui.open_model_picker(cx);
    ui.assert_visible(cx, "mdl-rail-all");
    ui.assert_visible(cx, "mdl-rail-favorites");
    ui.assert_visible(cx, "mdl-rail-claude");
    ui.assert_visible(cx, "mdl-provider-settings");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.assert_visible(cx, "pop-cat-mdl-1");

    // Selection commits immediately and auto-closes the panel (row on_click dismisses).
    ui.click(cx, "pop-cat-mdl-1");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().map(|t| t.model_id.clone())),
        Some("claude-opus-4-5".to_owned()),
        "clicking pop-cat-mdl-1 must select claude-opus-4-5"
    );
    assert!(
        !ui.store_read(cx, |s| s.model_picker_open),
        "model picker must auto-close after selection"
    );
    ui.assert_absent(cx, "cmp-model-panel");

    // Favorite flow: star toggle keeps the picker open; toggling flips config state.
    ui.open_model_picker(cx);
    assert!(ui.exists(cx, "mdl-fav-pop-cat-mdl-1"), "favorite star toggle must exist");
    ui.click(cx, "mdl-fav-pop-cat-mdl-1");
    assert!(
        ui.store_read(cx, |s| s.is_favorite_model("claude-opus-4-5")),
        "first star click must favorite claude-opus-4-5"
    );
    ui.click(cx, "mdl-fav-pop-cat-mdl-1");
    assert!(
        !ui.store_read(cx, |s| s.is_favorite_model("claude-opus-4-5")),
        "second star click must unfavorite claude-opus-4-5"
    );
    close_overlay(&ui, cx, "cmp-model-panel");
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_model_picker_search_empty_state(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_model_picker_search_empty_state");
    let ui = launch_en_empty(cx);
    seed_provider(&ui, cx);

    ui.open_model_picker(cx);
    ui.render(cx);
    ui.assert_absent(cx, "mdl-search-clear");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.assert_visible(cx, "pop-cat-mdl-1");

    ui.input(cx, "zzznomatch");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_query.clone()), "zzznomatch");
    ui.assert_absent(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "pop-cat-mdl-1");
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_focus_index), None);

    ui.click(cx, "mdl-search-clear");
    assert!(ui.store_read(cx, |s| s.model_picker_query.is_empty()));
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.assert_visible(cx, "pop-cat-mdl-1");
    ui.assert_absent(cx, "mdl-search-clear");

    // Clearing must leave typing available without clicking the search field again.
    ui.input(cx, "zzznomatch");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_query.clone()), "zzznomatch");
    ui.close_model_picker(cx);
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_context_ring_and_popover_states(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_composer_context_ring_and_popover_states");
    let ui = launch_en_empty(cx);

    ui.assert_visible(cx, "cmp-ctx-ring-btn");
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.assert_visible(cx, "cmp-ctx-popover-body");
    assert!(
        ui.store_read(cx, |s| s.context_popover_open),
        "clicking the context ring must open the popover store flag"
    );
    ui.assert_visible(cx, "cmp-ctx-pct-label");
    ui.assert_visible(cx, "cmp-ctx-active-est");
    ui.assert_visible(cx, "cmp-ctx-last-input");
    ui.assert_visible(cx, "cmp-ctx-limit-label");
    // Fresh thread has no turn-total accounting yet, so the conditional line is absent.
    ui.assert_absent(cx, "cmp-ctx-last-turn-input");

    let cards = [
        "ctx-compact-btn",
        "ctx-compact-unsupported",
        "ctx-compact-probe-failed",
        "ctx-compact-unknown",
        "ctx-compact-blocked",
    ];
    let rendered: Vec<&str> = cards
        .iter()
        .filter(|id| ui.exists(cx, **id))
        .copied()
        .collect();
    assert!(
        rendered.contains(&"ctx-compact-btn"),
        "compact control must render in the context popover; got {rendered:?}"
    );
    if rendered.len() == 1 {
        qa_harness::record(
            "qa_composer_context_capability_card",
            "NOTE",
            "headless in-memory store renders only the compact control; no capability reason \
             card (unsupported/unknown/probe-failed/blocked) is rendered without a live runtime",
            0,
        );
    }

    close_overlay(&ui, cx, "cmp-ctx-popover-body");
    assert!(
        !ui.store_read(cx, |s| s.context_popover_open),
        "escape-close must reset context_popover_open"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_composer_model_picker_scrolls_keyboard_highlight_into_view(
    cx: &mut gpui_kit::TestAppContext,
) {
    use qioqio_desktop::infra::http_client::GatewayProviderSummary;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en_empty(cx);
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "offline-fixture".into(),
            name: "Offline fixture".into(),
            base_url: "http://127.0.0.1:9".into(),
            protocol: "anthropic".into(),
            key_stored: true,
            local: Some(true),
            enabled: true,
            health: "healthy".into(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some((0..12).map(|i| format!("claude-demo-{i:02}")).collect()),
            auth_type: Some("api_key".into()),
        });
    });
    ui.set_composer_text(cx, "未发送");
    let original = ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone());
    ui.open_model_picker(cx);
    assert!(
        ui.bounds(cx, "pop-cat-mdl-11").bottom()
            > ui.bounds(cx, "mdl-picker-list-viewport").bottom()
    );
    for _ in 0..12 {
        ui.press(cx, "down");
    }
    assert_eq!(ui.store_read(cx, |s| s.model_picker_focus_index), Some(11));
    let row = ui.bounds(cx, "pop-cat-mdl-11");
    let viewport = ui.bounds(cx, "mdl-picker-list-viewport");
    assert!(
        row.top() >= viewport.top() && row.bottom() <= viewport.bottom(),
        "keyboard-highlighted model should be visible: row {row:?}, viewport {viewport:?}",
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        original
    );
    for _ in 0..11 {
        ui.press(cx, "up");
    }
    let first = ui.bounds(cx, "pop-cat-mdl-0");
    assert!(first.top() >= viewport.top() && first.bottom() <= viewport.bottom());
    ui.close_model_picker(cx);
    assert_eq!(ui.composer_text(cx), "未发送");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        original
    );
}

#[gpui_kit::test]
fn qa_composer_long_attachment_controls_fit_narrow_zh_at_large_font(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::{ElementId, px, size};
    use qioqio_desktop::i18n::LanguagePreference;
    use qioqio_desktop::infra::config::UI_FONT_SIZE_MAX;

    let viewport = size(px(1024.), px(680.));
    let ui = UiDriver::launch_with_size(cx, viewport);
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (0..3)
        .map(|i| dir.path().join(format!("周报草稿-{i}-{}.txt", "long-file-name-".repeat(8))))
        .collect();
    for path in &paths {
        std::fs::write(path, "Synthetic attachment").unwrap();
    }
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Attachment fixture".into()));
        s.sidebar_open = true;
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(UI_FONT_SIZE_MAX);
        assert_eq!(s.add_composer_files(&paths), paths.len());
    });
    let draft = "保留这份草稿🙂";
    ui.set_composer_text(cx, draft);
    let ids = ui.store_read(cx, |s| s.composer_chips.iter().map(|c| c.id.clone()).collect::<Vec<_>>());
    let card = ui.bounds(cx, "cmp-card");
    let send = ui.bounds(cx, "cmp-send-circle");
    assert!(send.left() >= card.left() && send.right() <= card.right());
    assert!(send.bottom() <= viewport.height);
    for id in &ids {
        let chip = ui.bounds(cx, ElementId::Name(format!("cmp-att-{id}").into()));
        let close = ui.bounds(cx, ElementId::Name(format!("chip-rm-{id}").into()));
        assert!(chip.left() >= card.left() && chip.right() <= card.right(), "{chip:?} in {card:?}");
        assert!(close.left() >= chip.left() && close.right() <= chip.right(), "{close:?} in {chip:?}");
        assert!(close.bottom() <= send.top());
    }
    let target = ElementId::Name(format!("chip-rm-{}", ids[1]).into());
    ui.click(cx, target.clone());
    ui.assert_absent(cx, target);
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(
        ui.store_read(cx, |s| s.composer_chips.iter().map(|c| c.id.clone()).collect::<Vec<_>>()),
        vec![ids[0].clone(), ids[2].clone()],
    );
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn qa_composer_model_favorites_removal_keeps_keyboard_highlight_on_same_model(
    cx: &mut gpui_kit::TestAppContext,
) {
    use qioqio_desktop::infra::http_client::GatewayProviderSummary;
    use qioqio_desktop::ui::composer::filtered_model_picker_rows;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en_empty(cx);
    let models = [
        "claude-fixture-a",
        "claude-fixture-b",
        "claude-fixture-c",
        "claude-fixture-d",
    ];
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "offline-favorite-fixture".into(),
            name: "Offline fixture".into(),
            base_url: "http://127.0.0.1:9".into(),
            protocol: "anthropic".into(),
            key_stored: true,
            local: Some(true),
            enabled: true,
            health: "healthy".into(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(models.iter().map(|id| (*id).to_owned()).collect()),
            auth_type: Some("api_key".into()),
        });
        for id in models {
            s.toggle_favorite_model(id);
        }
    });
    let draft = "选择模型时保留草稿🙂";
    ui.set_composer_text(cx, draft);
    let original = ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone());
    ui.open_model_picker(cx);
    ui.click(cx, "mdl-rail-favorites");
    let rows = ui.store_read(cx, |s| {
        filtered_model_picker_rows(s)
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert!(models.contains(&row.as_str()));
    }
    ui.click(cx, "cmp-model-panel");
    ui.press(cx, "down");
    ui.press(cx, "down");
    ui.press(cx, "down");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_focus_index), Some(2));

    ui.click(cx, "mdl-fav-pop-cat-mdl-0");
    ui.assert_visible(cx, "cmp-model-panel");
    assert!(!ui.store_read(cx, |s| s.is_favorite_model(&rows[0])));
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        original
    );
    assert_eq!(ui.composer_text(cx), draft);
    let highlighted = ui.store_read(cx, |s| {
        s.model_picker_focus_index.and_then(|index| {
            filtered_model_picker_rows(s)
                .into_iter()
                .nth(index)
                .map(|row| row.id)
        })
    });
    assert_eq!(
        highlighted.as_deref(),
        Some(rows[2].as_str()),
        "removing a favorite before the keyboard highlight must retain its model identity"
    );
    ui.press(cx, "enter");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        rows[2],
        "removing the previous favorite must not change which model Enter selects",
    );
    assert_eq!(ui.composer_text(cx), draft);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}


#[gpui_kit::test]
fn qa_model_picker_wheel_stays_local_at_scroll_edges(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::ElementId;
    use qioqio_desktop::infra::http_client::GatewayProviderSummary;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en_empty(cx);
    ui.store_update(cx, |s| {
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "offline-fixture".into(),
            name: "Offline fixture".into(),
            base_url: "http://127.0.0.1:9".into(),
            protocol: "anthropic".into(),
            key_stored: true,
            local: Some(true),
            enabled: true,
            health: "healthy".into(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some((0..12).map(|i| format!("claude-demo-{i:02}")).collect()),
            auth_type: Some("api_key".into()),
        });
    });
    let mut user = String::new();
    for i in 0..14 {
        (user, _) = ui.seed_completed_turn(cx, &format!("Synthetic note {i}"), "Body.\n\nMore.");
    }
    let marker = ElementId::Name(format!("usr-bubble-{user}").into());
    if ui.exists(cx, "tl-scroll-bottom") {
        ui.click(cx, "tl-scroll-bottom");
    }
    let end = ui.bounds(cx, marker.clone()).top();
    ui.scroll(cx, marker.clone(), 75.);
    let original = ui.bounds(cx, marker.clone()).top();
    assert!(original > end, "fixture must leave the timeline bottom");
    let draft = "模型旁的草稿🙂";
    ui.set_composer_text(cx, draft);
    let model = ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone());
    ui.open_model_picker(cx);
    let viewport = "mdl-picker-list-viewport";
    let first = "pop-cat-mdl-0";
    let last = "pop-cat-mdl-11";
    let first_y = ui.bounds(cx, first).top();
    assert!(ui.bounds(cx, last).bottom() > ui.bounds(cx, viewport).bottom());
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original);

    ui.scroll(cx, viewport, 200.);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original, "top wheel leaked");
    ui.scroll(cx, viewport, -75.);
    assert!(ui.bounds(cx, first).top() < first_y);
    assert_eq!(ui.bounds(cx, marker.clone()).top(), original, "internal wheel leaked");
    ui.scroll(cx, viewport, -1600.);
    ui.assert_visible(cx, last);
    ui.scroll(cx, viewport, -200.);
    assert_eq!(ui.bounds(cx, marker).top(), original, "bottom wheel leaked");
    ui.close_model_picker(cx);
    assert_eq!(ui.composer_text(cx), draft);
    assert_eq!(ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()), model);
}

#[gpui_kit::test]
fn qa_model_picker_search_controls_survive_compact_resize(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{px, size};

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1360.), px(880.)));
    seed_provider(&ui, cx);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::ZhCn);
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
    });
    ui.focus_composer(cx);
    let draft = "保留模型旁的草稿🙂";
    ui.input(cx, draft);
    ui.open_model_picker(cx);
    ui.input(cx, "zzzz-not-a-model");
    let original = ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone());
    let narrow = size(px(1024.), px(465.));
    cx.simulate_window_resize(ui.handle.into(), narrow);
    ui.render(cx);
    ui.render(cx);
    let clear = ui.bounds(cx, "mdl-search-clear");
    assert!(clear.left() >= px(0.) && clear.right() <= narrow.width
        && clear.top() >= px(0.) && clear.bottom() <= narrow.height, "{clear:?}");
    ui.click(cx, "mdl-search-clear");
    ui.assert_visible(cx, "pop-cat-mdl-0");
    ui.input(cx, "still-no-matching-model");
    assert_eq!(ui.store_read(cx, |s| s.model_picker_query.clone()), "still-no-matching-model");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(ui.composer_text(cx), draft);
    assert_eq!(ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()), original);
}
