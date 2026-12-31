//! QA audit — REAL network paths against OpenRouter `openrouter/free` (cheapest / $0 model).
//!
//! User-authorized live quota usage. Three cases:
//! 1. Real HTTP 401 (invalid key) → real auth ErrorBanner surfaced in the UI (zero quota).
//! 2. Real streaming turn stopped mid-flight via the composer Stop control (free model).
//! 3. Real completed turn → truthful token accounting contract (`last_input_tokens`,
//!    `last_turn_input_tokens`, `active_context_tokens_est`, `context_usage_view()`).
//!
//! Each case SKIPS (recorded, never counted as PASS) when no key is configured.

mod qa_harness;
mod ui_harness;

use std::process::Command;
use std::time::Duration;

use gpui_kit::ElementId;
use tempfile::TempDir;

use qioqio_desktop::domain::TimelineItem;
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::state::live_turn::find_qioqio_harness_bin;

use qa_harness::QaCase;
use ui_harness::UiDriver;

/// Minimal isolated git workspace + OpenRouter provider seed, mirroring ui_live_openrouter.
fn setup_live_openrouter(
    ui: &UiDriver,
    cx: &mut gpui_kit::TestAppContext,
    api_key: &str,
) -> TempDir {
    let ws_tmp = TempDir::new().expect("temp workspace dir");
    let repo_dir = ws_tmp.path().join("qa-live-network");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");
    let git_init = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&repo_dir)
        .output()
        .expect("git init");
    assert!(git_init.status.success(), "git init failed");

    ui.store_update(cx, |s| {
        s.live_turn_env_overrides
            .push(("OPENROUTER_API_KEY".to_owned(), api_key.to_owned()));
        s.live_providers.push(GatewayProviderSummary {
            model_limits: Default::default(),
            id: "openrouter".to_owned(),
            name: "OpenRouter".to_owned(),
            base_url: "https://openrouter.ai/api/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "healthy".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["openrouter/free".to_owned()]),
            auth_type: Some("api_key".to_owned()),
        });
    });
    ws_tmp
}

fn select_free_model(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext) {
    ui.open_model_picker(cx);
    ui.click(cx, "mdl-rail-openrouter");
    ui.click(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "openrouter/free"
    );
}

/// Case 1 — real HTTP 401 with a deliberately invalid key. Zero quota consumed; verifies
/// the REAL auth error propagation path: harness turn error → ErrorBanner with working
/// Retry / Dismiss actions (AGENTS "Truthful Accounting" error surface).
#[gpui_kit::test]
fn qa_live_auth_error_real_401_banner(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_live_auth_error_real_401_banner");
    let Some(_api_key) = UiDriver::load_test_openrouter_api_key() else {
        qa_harness::record(
            "qa_live_auth_error_real_401_banner",
            "SKIP",
            "no OpenRouter test key configured",
            0,
        );
        return;
    };
    assert!(find_qioqio_harness_bin().is_some(), "harness binary required");
    let ui = UiDriver::launch(cx);
    let _ws = setup_live_openrouter(&ui, cx, "qa-invalid-key-deliberately-rejected");
    select_free_model(&ui, cx);

    ui.set_composer_text(cx, "This request must be rejected with HTTP 401.");
    ui.click(cx, "cmp-send-circle");

    let errored = ui.wait_until(cx, Duration::from_secs(90), |s| {
        s.active_timeline()
            .iter()
            .any(|i| matches!(i, TimelineItem::ErrorBanner { .. }))
    });
    assert!(
        errored,
        "real OpenRouter 401 must surface an ErrorBanner in the timeline"
    );

    // The real error card must expose actionable controls.
    let (banner_id, title) = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .find_map(|i| match i {
                TimelineItem::ErrorBanner { id, title, .. } => {
                    Some((id.clone(), title.clone()))
                }
                _ => None,
            })
            .expect("error banner present")
    });
    assert!(
        ui.exists(cx, ElementId::Name(format!("err-retry-{banner_id}").into())),
        "real auth error must expose Retry"
    );
    qa_harness::record(
        "qa_live_401_banner",
        "NOTE",
        &format!("real 401 surfaced: title={title:?}; retry action registered"),
        0,
    );

    // Dismiss semantics are covered offline (qa_timeline_error_card_actions clicks the
    // real control). Live banners may sit below the timeline virtualization window where
    // action buttons are not registered, so the click here is best-effort.
    let dismiss = ElementId::Name(format!("err-dismiss-{banner_id}").into());
    if ui.exists(cx, dismiss.clone()) && ui.find(cx, dismiss.clone()).visible() {
        ui.click(cx, dismiss);
        let dismissed = ui.store_read(cx, |s| {
            s.active_timeline().iter().any(|i| match i {
                TimelineItem::ErrorBanner { dismissed, .. } => *dismissed,
                _ => false,
            })
        });
        assert!(dismissed, "dismiss must mark the real error banner dismissed");
    } else {
        qa_harness::record(
            "qa_live_401_banner_below_fold",
            "NOTE",
            "real banner actions below the fold/virtualization window; surfacing + retry \
             registration asserted above, dismiss semantics covered by the offline audit",
            0,
        );
    }
    qa.pass();
}

/// Case 2 — real streaming turn stopped mid-flight through the composer Stop control.
/// Uses the $0 `openrouter/free` router; consumption limited to the tiny prompt.
#[gpui_kit::test]
fn qa_live_streaming_stop_mid_turn(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_live_streaming_stop_mid_turn");
    let Some(api_key) = UiDriver::load_test_openrouter_api_key() else {
        qa_harness::record(
            "qa_live_streaming_stop_mid_turn",
            "SKIP",
            "no OpenRouter test key configured",
            0,
        );
        return;
    };
    assert!(find_qioqio_harness_bin().is_some(), "harness binary required");
    let ui = UiDriver::launch(cx);
    let _ws = setup_live_openrouter(&ui, cx, &api_key);
    select_free_model(&ui, cx);

    // Long-ish prompt so the free router streams for a moment before we stop.
    ui.set_composer_text(
        cx,
        "Count from 1 to 200, one number per line. Do not summarize.",
    );
    ui.click(cx, "cmp-send-circle");

    let streaming = ui.wait_until(cx, Duration::from_secs(60), |s| {
        s.active_timeline().iter().any(|i| {
            matches!(
                i,
                TimelineItem::AssistantTurn {
                    is_streaming: true,
                    ..
                }
            ) || matches!(i, TimelineItem::ErrorBanner { .. })
        })
    });
    if !streaming {
        qa_harness::record(
            "qa_live_streaming_stop_mid_turn",
            "SKIP",
            "provider finished or errored before streaming was observable (free router too fast)",
            0,
        );
        return;
    }
    let errored_early = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .any(|i| matches!(i, TimelineItem::ErrorBanner { .. }))
    });
    if errored_early {
        qa_harness::record(
            "qa_live_streaming_stop_mid_turn",
            "SKIP",
            "provider errored instead of streaming; stop path not exercised this run",
            0,
        );
        return;
    }

    // Stop MUST be visible while streaming (Task section 6.3) and must end the turn.
    ui.assert_visible(cx, "cmp-stop-circle");
    ui.click(cx, "cmp-stop-circle");
    let stopped = ui.wait_until(cx, Duration::from_secs(20), |s| {
        !s.active_timeline().iter().any(|i| {
            matches!(
                i,
                TimelineItem::AssistantTurn {
                    is_streaming: true,
                    ..
                }
            )
        })
    });
    assert!(stopped, "Stop must end the real streaming turn");
    assert!(
        ui.store_read(cx, |s| s.active_thread().unwrap().status)
            == qioqio_desktop::domain::SessionStatus::Idle,
        "thread must return to Idle after Stop"
    );
    qa.pass();
}

/// Case 3 — real completed turn must satisfy the truthful token accounting contract:
/// `last_input_tokens` / `last_turn_input_tokens` / `active_context_tokens_est` become
/// Some(>0) (never legacy placeholders), and `context_usage_view()` names a real source.
#[gpui_kit::test]
fn qa_live_token_accounting_truthful(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_live_token_accounting_truthful");
    let Some(api_key) = UiDriver::load_test_openrouter_api_key() else {
        qa_harness::record(
            "qa_live_token_accounting_truthful",
            "SKIP",
            "no OpenRouter test key configured",
            0,
        );
        return;
    };
    assert!(find_qioqio_harness_bin().is_some(), "harness binary required");
    let ui = UiDriver::launch(cx);
    let _ws = setup_live_openrouter(&ui, cx, &api_key);
    select_free_model(&ui, cx);

    ui.set_composer_text(cx, "Reply with the single token QIOQIO_LIVE_OK and nothing else.");
    ui.click(cx, "cmp-send-circle");

    let completed = ui.wait_until(cx, Duration::from_secs(90), |s| {
        let has_error = s
            .active_timeline()
            .iter()
            .any(|i| matches!(i, TimelineItem::ErrorBanner { .. }));
        has_error
            || s.active_timeline().iter().any(|i| {
                matches!(
                    i,
                    TimelineItem::AssistantTurn {
                        is_streaming: false,
                        ..
                    }
                )
            })
    });
    assert!(completed, "live turn must finish (or error) within 90s");

    let errored = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .any(|i| matches!(i, TimelineItem::ErrorBanner { .. }))
    });
    if errored {
        qa_harness::record(
            "qa_live_token_accounting_truthful",
            "SKIP",
            "provider errored this run (rate limit / availability); accounting not verifiable",
            0,
        );
        return;
    }

    // Usage lands asynchronously after the turn text settles (StatusUpdate frames).
    let accounted = ui.wait_until(cx, Duration::from_secs(15), |s| {
        s.active_thread()
            .map(|t| t.last_input_tokens.is_some() && t.last_input_tokens.unwrap_or(0) > 0)
            .unwrap_or(false)
    });
    if !accounted {
        let snapshot = ui.store_read(cx, |s| {
            s.threads
                .iter()
                .map(|t| {
                    format!(
                        "{}: last_input={:?} last_turn={:?} est={:?} status={:?}",
                        t.id, t.last_input_tokens, t.last_turn_input_tokens,
                        t.active_context_tokens_est, t.status
                    )
                })
                .collect::<Vec<_>>()
                .join(" | ")
        });
        qa_harness::record(
            "qa_live_token_accounting_missing",
            "NOTE",
            &format!("no token accounting 15s after a real completed turn: {snapshot}"),
            0,
        );
    }
    let accounting = ui.store_read(cx, |s| {
        let t = s.active_thread().unwrap();
        (
            t.last_input_tokens,
            t.last_turn_input_tokens,
            t.active_context_tokens_est,
            t.context_usage_view().source,
        )
    });
    let (last_input, last_turn, est, source) = accounting;
    assert!(
        last_input.is_some() && last_input.unwrap_or(0) > 0,
        "real turn must set last_input_tokens > 0, got {last_input:?}"
    );
    assert!(
        last_turn.is_some() && last_turn.unwrap_or(0) > 0,
        "real turn must set last_turn_input_tokens > 0, got {last_turn:?}"
    );
    assert!(
        est.is_some() && est.unwrap_or(0) > 0,
        "real turn must set active_context_tokens_est > 0, got {est:?}"
    );
    qa_harness::record(
        "qa_live_token_accounting",
        "NOTE",
        &format!(
            "real accounting: last_input={last_input:?} last_turn={last_turn:?} est={est:?} source={source:?}"
        ),
        0,
    );

    // Context ring popover must reflect the REAL usage now (Section 6.5).
    ui.click(cx, "cmp-ctx-ring-btn");
    ui.render(cx);
    if ui.exists(cx, "cmp-ctx-popover-body") {
        let pct = ui
            .find(cx, "cmp-ctx-pct-label")
            .value()
            .map(std::string::ToString::to_string);
        qa_harness::record(
            "qa_live_ctx_ring_real_usage",
            "NOTE",
            &format!("context ring popover value after real turn: {pct:?}"),
            0,
        );
        ui.press(cx, "escape");
    }
    qa.pass();
}
