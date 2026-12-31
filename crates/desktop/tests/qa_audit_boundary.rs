//! QA audit — Boundary states (empty first-run, extreme strings, toast caps, zero-provider
//! send, config extremes, offline truthfulness, unicode paths, overlay churn).
//!
//! Ground truth verified against source at HEAD:
//! - toast.rs: `MAX_VISIBLE_TOASTS = 2`; `push_toast` dedupes identical `(level, title, detail)`
//!   and hard-caps the store queue at 4 entries (oldest dropped).
//! - config.rs: `UI_FONT_SIZE_MIN = 14.0` / `UI_FONT_SIZE_MAX = 20.0`; `config.sidebar_width` /
//!   `config.right_dock_width` are persisted but live layout sizes are hard-coded in
//!   `src/ui/shell/mod.rs` (210..380 sidebar, 300..680 dock, 410 chat dock).
//! - The active composer, not the shell, reports a workspace storage block.
//!   `store.http_client.gateway_config().is_some()` ("Local service online/offline").
//! - model_picker.rs: zero-provider Native empty state CTA is `mdl-empty-open-providers`.
//! - Observability: only `.test_support()`-wrapped ids register in headless snapshots;
//!   `sb-group-recent`, `res-prov-row-{id}`, `mdl-empty-open-providers`, `cmp-ctx-ring-btn`
//!   are unregistered at HEAD — those probes are exists-guarded with NOTE records.

mod qa_harness;
mod ui_harness;

use gpui_kit::ElementId;
use qioqio_desktop::domain::{PresetId, SessionStatus, TimelineItem, ToastLevel};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::config::{UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN};
use qioqio_desktop::infra::http_client::{GatewayEndpointConfig, GatewayProviderSummary};
use qioqio_desktop::state::{LiveTurnEvent, PrimaryMode, ResourcesTab};
use qa_harness::{QaCase, assert_in_viewport, assert_no_overlap, rss_kib};
use ui_harness::UiDriver;

fn name_id(raw: impl std::fmt::Display) -> ElementId {
    ElementId::Name(raw.to_string().into())
}

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

/// Composer/page sanity anchor for config-extreme steps (both ids carry `test_support`).
fn assert_step_intact(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext, step: &str) {
    let vp = ui_harness::DEFAULT_VIEWPORT;
    assert_in_viewport(ui, cx, "cmp-send-circle", vp, &format!("send circle {step}"));
    assert_in_viewport(ui, cx, "shell-content", vp, &format!("shell content {step}"));
}

/// Case 1 — brand-new first-run workspace: shell renders a complete, non-panicking empty
/// state (shell content, composer, empty-thread hero, sidebar recent group, zero threads).
#[gpui_kit::test]
fn qa_boundary_empty_first_run_state(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_empty_first_run_state");
    let ui = UiDriver::launch_with_preset(cx, PresetId::EmptyFirstRun);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));

    ui.assert_visible(cx, "shell-content");
    ui.assert_visible(cx, "cmp-card");
    ui.assert_visible(cx, "hero-start-without-project");
    if ui.exists(cx, "sb-group-recent") {
        ui.assert_visible(cx, "sb-group-recent");
    } else {
        qa_harness::record(
            "qa_boundary_empty_first_run_state",
            "NOTE",
            "sb-group-recent is a plain v_flex id without test-support observation at HEAD",
            0,
        );
    }
    let (threads, active) = ui.store_read(cx, |s| (s.threads.len(), s.active_thread_id.clone()));
    assert_eq!(threads, 0, "EmptyFirstRun preset must leave zero threads");
    assert!(active.is_none(), "EmptyFirstRun must select no thread");
    qa.pass();
}

/// Case 2 — extreme thread titles (CJK, emoji, 120+ ASCII, 10k chars, control-ish chars)
/// created in ONE store batch; the huge one selected and re-rendered 3x without panic.
#[gpui_kit::test]
fn qa_boundary_extreme_thread_titles(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_extreme_thread_titles");
    let ui = launch_en(cx);
    let rss_before = rss_kib();

    let huge = "A".repeat(10_000);
    let titles = [
        qa_harness::fixtures::LONG_EN_NAME.to_owned(),
        qa_harness::fixtures::LONG_ZH_NAME.to_owned(),
        qa_harness::fixtures::MIXED_NAME.to_owned(),
        qa_harness::fixtures::EMOJI_NAME.to_owned(),
        qa_harness::fixtures::HUGE_NAME.to_owned(),
        huge,
        "\t trailing\t".to_owned(),
    ];
    let seeded_before = ui.store_read(cx, |s| s.threads.len());
    let ids = ui.store_update(cx, |s| {
        titles
            .iter()
            .map(|t| s.create_thread(None, Some(t.clone())))
            .collect::<Vec<_>>()
    });
    let seeded = ui.store_read(cx, |s| s.threads.len());
    assert_eq!(
        seeded,
        seeded_before + titles.len(),
        "batch create must append exactly {n} threads",
        n = titles.len()
    );

    ui.store_update(cx, |s| s.select_thread(&ids[5]));
    for _ in 0..3 {
        ui.render(cx);
        ui.assert_visible(cx, "shell-content");
    }
    let (stored_chars, active_matches) = ui.store_read(cx, |s| {
        (
            s.active_thread().map(|t| t.title.chars().count()).unwrap_or_default(),
            s.active_thread_id.as_deref() == Some(ids[5].as_str()),
        )
    });
    qa_harness::record(
        "qa_boundary_extreme_thread_titles",
        "NOTE",
        &format!(
            "7 extreme titles created+selected without panic; 10k-char title stored \
             chars={stored_chars}; rss_kib before={rss_before:?} after={:?}",
            rss_kib()
        ),
        0,
    );
    assert!(active_matches, "huge-title thread must be the active thread");
    qa.pass();
}

/// Case 3 — all four toast levels register; Error is sticky (`auto_dismiss_ms == None`);
/// visible cards respect `MAX_VISIBLE_TOASTS = 2` with Error prioritized.
#[gpui_kit::test]
fn qa_boundary_toast_levels_and_sticky_error(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_toast_levels_and_sticky_error");
    let ui = launch_en(cx);

    ui.store_update(cx, |s| {
        s.clear_toasts();
        s.push_toast(ToastLevel::Info, "info toast", None);
        s.push_toast(ToastLevel::Success, "success toast", None);
        s.push_toast(ToastLevel::Warning, "warning toast", None);
        s.push_toast(ToastLevel::Error, "error toast", Some("boom".to_owned()));
    });
    assert!(ui.exists(cx, "toast-stack"));
    assert_eq!(ui.store_read(cx, |s| s.toasts.len()), 4, "all four levels register");

    // Unit-style truth check straight from src/domain/models.rs semantics.
    assert_eq!(ToastLevel::Info.auto_dismiss_ms(), Some(2_800));
    assert_eq!(ToastLevel::Warning.auto_dismiss_ms(), Some(4_500));
    assert!(
        ToastLevel::Error.auto_dismiss_ms().is_none(),
        "Error toasts must be sticky (no auto-dismiss)"
    );

    let ids = ui
        .store_read(cx, |s| s.toasts.iter().map(|t| (t.id.clone(), t.level)).collect::<Vec<_>>());
    let error_id = ids
        .iter()
        .find(|(_, lvl)| *lvl == ToastLevel::Error)
        .map(|(id, _)| id.clone())
        .expect("error toast present");
    assert!(
        ui.exists(cx, name_id(format!("toast-{error_id}"))),
        "Error toast card must render (top visibility priority)"
    );
    let visible = ids
        .iter()
        .filter(|(id, _)| ui.exists(cx, name_id(format!("toast-{id}"))))
        .count();
    qa_harness::record(
        "qa_boundary_toast_levels_and_sticky_error",
        "NOTE",
        &format!(
            "4 registered, {visible} rendered (MAX_VISIBLE_TOASTS=2: Error + newest non-error); \
             headless clock cannot be advanced, stickiness asserted via auto_dismiss_ms()==None"
        ),
        0,
    );
    assert_eq!(visible, 2, "selection must cap at MAX_VISIBLE_TOASTS");
    qa.pass();
}

/// Case 4 — 10-toast Info burst: store retention follows the REAL cap (4), the stack shows
/// `MAX_VISIBLE_TOASTS` cards with a `+N` overflow badge, and clear-all empties the queue.
#[gpui_kit::test]
fn qa_boundary_toast_overflow_clear_all(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_toast_overflow_clear_all");
    let ui = launch_en(cx);

    ui.store_update(cx, |s| {
        s.clear_toasts();
        for i in 0..10 {
            s.push_toast(ToastLevel::Info, format!("burst toast {i}"), None);
        }
    });
    assert_eq!(
        ui.store_read(cx, |s| s.toasts.len()),
        4,
        "push_toast keeps only the newest 4 entries (oldest dropped past the cap)"
    );
    qa_harness::record(
        "qa_boundary_toast_overflow_clear_all",
        "NOTE",
        "10 pushed / 4 retained in store (hard cap in push_toast, distinct titles avoid dedup); \
         2 rendered + overflow badge (MAX_VISIBLE_TOASTS=2)",
        0,
    );

    ui.assert_visible(cx, "toast-stack");
    assert!(
        ui.exists(cx, "toast-overflow-badge"),
        "+N overflow badge must appear when registered toasts exceed MAX_VISIBLE_TOASTS"
    );
    assert!(ui.exists(cx, "toast-clear-all"));
    ui.click(cx, "toast-clear-all");
    assert_eq!(ui.store_read(cx, |s| s.toasts.len()), 0, "clear-all empties queue");
    ui.assert_absent(cx, "toast-stack");
    qa.pass();
}

/// Case 5 — zero-provider send: store-level `submit_composer_text` is provider-agnostic and
/// accepts the turn silently; the REAL explicit error surface is the later dispatch-layer
/// `TurnError` → `TimelineItem::ErrorBanner` + Error toast + `SessionStatus::Error`.
#[gpui_kit::test]
fn qa_boundary_no_provider_send_error_surface(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_no_provider_send_error_surface");
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    assert_eq!(ui.store_read(cx, |s| s.live_providers.len()), 0);

    ui.set_composer_text(cx, "hello");
    assert_eq!(ui.composer_text(cx), "hello");

    let submitted = ui.store_update(cx, |s| s.submit_composer_text("hello"));
    let (thread_id, turn_id, _prompt) =
        submitted.expect("store-level submit accepts the turn without provider validation");
    let (has_user, streaming, status, toast_count) = ui.store_read(cx, |s| {
        let items = s.timelines.get(&thread_id).cloned().unwrap_or_default();
        (
            items.iter().any(|i| matches!(i, TimelineItem::UserMessage { .. })),
            items.iter().any(|i| {
                matches!(
                    i,
                    TimelineItem::AssistantTurn { id, is_streaming, .. }
                        if *id == turn_id && *is_streaming
                )
            }),
            s.active_thread().map(|t| t.status),
            s.toasts.len(),
        )
    });
    assert!(has_user, "user message must be appended");
    assert!(streaming, "assistant turn must be created optimistically streaming");
    assert_eq!(status, Some(SessionStatus::Streaming));
    assert_eq!(
        toast_count, 0,
        "store-level submit with zero providers is silent — no immediate error toast"
    );

    // The real error surface (dispatch produces exactly this event when no provider can serve
    // the turn, e.g. harness binary missing / route unresolvable).
    ui.store_update(cx, |s| {
        s.apply_live_turn_event(LiveTurnEvent::TurnError {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            message: "503 upstream: no provider available".to_owned(),
        });
    });
    let (banner, err_toast, err_status) = ui.store_read(cx, |s| {
        let items = s.timelines.get(&thread_id).cloned().unwrap_or_default();
        (
            items.iter().any(|i| matches!(i, TimelineItem::ErrorBanner { .. })),
            s.toasts.iter().any(|t| t.level == ToastLevel::Error),
            s.active_thread().map(|t| t.status),
        )
    });
    assert!(banner, "dispatch failure must surface a TimelineItem::ErrorBanner");
    assert!(err_toast, "dispatch failure must surface an Error toast");
    assert_eq!(err_status, Some(SessionStatus::Error));
    qa_harness::record(
        "qa_boundary_no_provider_send_error_surface",
        "NOTE",
        "UX: two-phase — store submit is silent/optimistic (turn + Streaming, no toast); \
         explicit failure appears only at dispatch (ErrorBanner + Error toast + status Error)",
        0,
    );
    qa.pass();
}

/// Case 6 — a provider row carrying `health="error"` + `last_error` registers in the store
/// and the Resources Providers page renders without breaking the shell.
#[gpui_kit::test]
fn qa_boundary_provider_http_error_fields(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_provider_http_error_fields");
    let ui = launch_en(cx);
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
            health: "error".to_owned(),
            p50: None,
            err_rate: None,
            last_error: Some("503 upstream".to_owned()),
            discovered_models: None,
            auth_type: Some("api_key".to_owned()),
        });
    });
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Resources;
        s.resources_tab = ResourcesTab::Providers;
    });

    let prov_truth = ui.store_read(cx, |s| {
        s.live_providers
            .iter()
            .find(|p| p.id == "anthropic")
            .map(|p| (p.health.clone(), p.last_error.clone()))
    });
    assert_eq!(
        prov_truth,
        Some(("error".to_owned(), Some("503 upstream".to_owned()))),
        "error-health provider with last_error must be registered in live_providers"
    );
    if ui.exists(cx, "res-prov-row-anthropic") {
        ui.assert_visible(cx, "res-prov-row-anthropic");
    } else {
        qa_harness::record(
            "qa_boundary_provider_http_error_fields",
            "NOTE",
            "row id `res-prov-row-{{id}}` is a plain div id without test-support observation \
             at HEAD; provider truth asserted via store, shell integrity via shell content",
            0,
        );
    }
    ui.assert_visible(cx, "shell-content");
    qa.pass();
}

/// Case 7 — legal config extremes (font min/max, sidebar width range ends, right dock width)
/// each render cleanly with the composer send controls intact inside the viewport.
#[gpui_kit::test]
fn qa_boundary_config_extremes_render(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_config_extremes_render");
    let ui = launch_en(cx);
    assert_eq!(UI_FONT_SIZE_MIN, 14.0);
    assert_eq!(UI_FONT_SIZE_MAX, 20.0);

    for font in [UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX] {
        ui.store_update(cx, |s| s.config.font_size_ui = font);
        assert_step_intact(&ui, cx, &format!("font {font}"));
    }
    for width in [210.0_f32, 380.0] {
        ui.store_update(cx, |s| s.config.sidebar_width = width);
        assert_step_intact(&ui, cx, &format!("sidebar {width}"));
    }
    ui.store_update(cx, |s| {
        s.config.right_dock_width = 300.0;
        s.right_dock_open = true;
    });
    assert_step_intact(&ui, cx, "right dock 300");

    if ui.exists(cx, "cmp-ctx-ring-btn") {
        assert_no_overlap(
            &ui,
            cx,
            "cmp-send-circle",
            "cmp-ctx-ring-btn",
            "composer send vs context-ring controls",
        );
    } else {
        qa_harness::record(
            "qa_boundary_config_extremes_render",
            "NOTE",
            "`cmp-ctx-ring-btn` is a kit Button without test-support observation at HEAD; overlap \
             check skipped, per-step viewport containment asserted instead. config.sidebar_width / \
             right_dock_width are persisted but live layout sizes come from shell resizable \
             panels (sidebar 210..380, dock 300..680, chat default 410) at HEAD",
            0,
        );
    }
    qa.pass();
}

/// An unconfigured or configured gateway is not a connectivity result for the active conversation.
#[gpui_kit::test]
fn qa_boundary_gateway_config_has_no_global_connection_indicators(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_gateway_config_has_no_global_connection_indicators");
    let ui = launch_en(cx);
    ui.store_update(cx, |s| s.http_client.configure_gateway(None));
    ui.assert_absent(cx, "global-status-bar");
    ui.assert_absent(cx, "sb-status-gw");
    ui.assert_absent(cx, "workspace-storage-error");
    ui.store_update(cx, |s| {
        s.http_client.configure_gateway(Some(GatewayEndpointConfig {
            base_url: "http://127.0.0.1:0".to_owned(),
            bearer_token: None,
        }));
    });
    ui.assert_absent(cx, "global-status-bar");
    ui.assert_absent(cx, "sb-status-gw");
    ui.assert_absent(cx, "workspace-storage-error");
    qa.pass();
}

/// Storage failure is shown on the affected composer, and Enter leaves the draft intact.
#[gpui_kit::test]
fn qa_boundary_storage_notice_is_contextual_and_preserves_draft(cx: &mut gpui_kit::TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    let original = ui.store_read(cx, |s| s.active_timeline().len());
    ui.store_update(cx, |s| {
        s.workspace_storage_error = Some("synthetic unavailable storage".into());
    });
    ui.assert_visible(cx, "workspace-storage-error");
    ui.assert_absent(cx, "global-status-bar");
    let draft = "Keep this unsent message";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    ui.press(cx, "enter");
    assert_eq!(ui.composer_text(cx), draft);
    assert_eq!(ui.store_read(cx, |s| s.active_timeline().len()), original);
    ui.set_composer_cursor(cx, 0, draft.len() as u32);
    ui.press(cx, "shift-enter");
    assert_eq!(ui.composer_text(cx), format!("{draft}\n"));
    ui.set_composer_text(cx, draft);
    ui.navigate_rail(cx, qioqio_desktop::state::PrimaryMode::Settings);
    ui.assert_absent(cx, "workspace-storage-error");
    ui.navigate_rail(cx, qioqio_desktop::state::PrimaryMode::Workspace);
    ui.assert_visible(cx, "workspace-storage-error");
    ui.store_update(cx, |s| s.workspace_storage_error = None);
    ui.assert_absent(cx, "workspace-storage-error");
    assert_eq!(ui.composer_text(cx), draft);
}

/// Case 9 — a CJK/unicode file-path thread title renders, selects, and round-trips through
/// the composer text buffer byte-for-byte.
#[gpui_kit::test]
fn qa_boundary_unicode_path_thread(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_unicode_path_thread");
    let ui = launch_en(cx);
    let path_title = "Cargo.toml → /home/用户/项目/测试用例/README.md";

    let tid = ui.store_update(cx, |s| s.create_thread(None, Some(path_title.to_owned())));
    ui.store_update(cx, |s| s.select_thread(&tid));
    ui.render(cx);
    ui.assert_visible(cx, "shell-content");

    ui.set_composer_text(cx, path_title);
    assert_eq!(
        ui.composer_text(cx),
        path_title,
        "unicode path must survive the composer text buffer round-trip"
    );
    qa.pass();
}

/// Case 10 — with zero providers the model picker catalog is empty, the dedicated CTA is
/// probed (`mdl-empty-open-providers`), and Escape closes the popover cleanly.
#[gpui_kit::test]
fn qa_boundary_zero_providers_model_picker_cta(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_zero_providers_model_picker_cta");
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    assert_eq!(ui.store_read(cx, |s| s.live_providers.len()), 0);
    assert!(
        !ui.store_read(cx, qioqio_desktop::state::DesktopStore::is_dev_mode),
        "dev mock catalog must be off so the picker truly has zero models"
    );

    ui.open_model_picker(cx);
    let picker_rows = ui
        .store_read(cx, |s| qioqio_desktop::ui::composer::filtered_model_picker_rows(s).len());
    assert_eq!(
        picker_rows, 0,
        "zero providers with dev catalog off must yield an empty picker catalog"
    );
    if ui.exists(cx, "mdl-empty-open-providers") {
        ui.assert_visible(cx, "mdl-empty-open-providers");
    } else {
        qa_harness::record(
            "qa_boundary_zero_providers_model_picker_cta",
            "NOTE",
            "CTA `mdl-empty-open-providers` (Configure Providers) is an action_button without \
             test-support observation at HEAD; empty catalog asserted via \
             filtered_model_picker_rows()==0",
            0,
        );
    }

    let mut escapes = 0;
    while ui.exists(cx, "cmp-model-panel") && escapes < 3 {
        ui.press(cx, "escape");
        escapes += 1;
    }
    ui.assert_absent(cx, "cmp-model-panel");
    assert!(!ui.store_read(cx, |s| s.model_picker_open));
    qa.pass();
}

/// Case 11 — 20 rounds of sidebar / right-dock / terminal-drawer churn in store batches
/// must leave the shell coherent (shell content + composer alive, no panic).
#[gpui_kit::test]
fn qa_boundary_rapid_toggle_churn(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_boundary_rapid_toggle_churn");
    let ui = launch_en(cx);

    for _ in 0..20 {
        ui.store_update(cx, |s| {
            s.sidebar_open = !s.sidebar_open;
            s.right_dock_open = !s.right_dock_open;
            s.terminal_open = !s.terminal_open;
        });
    }
    ui.store_update(cx, |s| {
        s.sidebar_open = true;
        s.right_dock_open = false;
        s.terminal_open = false;
    });
    ui.render(cx);
    ui.assert_visible(cx, "shell-content");
    ui.assert_visible(cx, "cmp-card");
    assert!(
        ui.store_read(cx, |s| !s.threads.is_empty() || s.active_thread_id.is_some()),
        "churn must not corrupt thread bookkeeping"
    );
    qa.pass();
}
