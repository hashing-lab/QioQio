//! Real End-to-End Headless GPUI UI + Live OpenRouter (`openrouter/free`) LLM tests.
//!
//! Drives the REAL `DesktopShell` UI (clicking Model Picker -> OpenRouter -> `openrouter/free`,
//! typing into the composer, clicking Send) -> spawns the REAL `qioqio-harness` binary ->
//! streams a REAL response from OpenRouter's free router (`openrouter/free`) -> verifies rendered
//! timeline output, assistant `Copy`/`Fork` action bars, and session-bound Agent Handoff modal.
//!
//! Credentials are loaded from `QIOQIO_TEST_OPENROUTER_API_KEY`, `OPENROUTER_API_KEY`, or
//! `$HOME/.qioqio/test-openrouter.env` (never committed into git).
//!
//! Run with:
//! ```bash
//! ./crates/desktop/scripts/run-ui-tests.sh --live
//! # or directly:
//! cargo test -p qioqio-desktop --test ui_live_openrouter -- --nocapture
//! ```

mod ui_harness;

use std::process::Command;
use std::time::Duration;

use gpui_kit::{ElementId, TestAppContext};
use tempfile::TempDir;

use qioqio_desktop::domain::TimelineItem;
use qioqio_desktop::infra::http_client::GatewayProviderSummary;
use qioqio_desktop::infra::service::AgentBackend;
use qioqio_desktop::state::live_turn::find_qioqio_harness_bin;

use ui_harness::UiDriver;

#[gpui_kit::test]
fn ui_live_openrouter_free_full_chat_fork_and_handoff_e2e(cx: &mut TestAppContext) {
    let Some(api_key) = UiDriver::load_test_openrouter_api_key() else {
        eprintln!(
            "SKIPPED ui_live_openrouter_free_full_chat_fork_and_handoff_e2e: \
             set QIOQIO_TEST_OPENROUTER_API_KEY or create ~/.qioqio/test-openrouter.env"
        );
        return;
    };
    assert!(
        find_qioqio_harness_bin().is_some(),
        "qioqio-harness binary not found; build it first with: \
         cargo build -p qioqio-cli --bin qioqio-harness (or pass QIOQIO_HARNESS_BIN)"
    );

    let ws_tmp = TempDir::new().expect("temp workspace dir");
    let repo_dir = ws_tmp.path().join("live-openrouter-ui-e2e");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");
    let git_init = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&repo_dir)
        .output()
        .expect("git init");
    assert!(git_init.status.success(), "git init failed");

    let ui = UiDriver::launch_live_workdir(cx, &repo_dir);
    ui.store_update(cx, |s| {
        s.live_turn_env_overrides
            .push(("OPENROUTER_API_KEY".to_owned(), api_key.clone()));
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

    // 1. Open Model Switch -> click OpenRouter LobeHub rail icon -> select `openrouter/free` (auto-commits & closes)
    ui.open_model_picker(cx);
    ui.click(cx, "mdl-rail-openrouter");
    ui.click(cx, "pop-cat-mdl-0");
    ui.assert_absent(cx, "cmp-model-panel");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().unwrap().model_id.clone()),
        "openrouter/free"
    );

    // 2. Type a real prompt into the live Composer and click the real circular Send button
    ui.set_composer_text(
        cx,
        "Reply with the single token QIOQIO_LIVE_OK and nothing else.",
    );
    ui.click(cx, "cmp-send-circle");
    assert_eq!(
        ui.composer_text(cx),
        "",
        "composer must clear immediately on Send"
    );

    // 3. Wait for real qioqio-harness + OpenRouter `openrouter/free` turn to complete
    let completed = ui.wait_until(cx, Duration::from_secs(60), |s| {
        let items = s.active_timeline();
        let has_error = items
            .iter()
            .any(|i| matches!(i, TimelineItem::ErrorBanner { .. }));
        let has_finished_turn = items.iter().any(|i| {
            matches!(
                i,
                TimelineItem::AssistantTurn {
                    is_streaming: false,
                    ..
                }
            )
        });
        has_error || has_finished_turn
    });
    assert!(
        completed,
        "timed out waiting for live OpenRouter openrouter/free turn to finish"
    );

    // 4. Verify zero ErrorBanner and non-empty real LLM response rendered in timeline
    let error_detail = ui.store_read(cx, |s| {
        s.active_timeline().iter().find_map(|i| match i {
            TimelineItem::ErrorBanner { title, detail, .. } => Some(format!("{title}: {detail}")),
            _ => None,
        })
    });
    assert!(
        error_detail.is_none(),
        "live OpenRouter turn failed with UI ErrorBanner: {:?}",
        error_detail
    );

    let (turn_id, reply_text) = ui.store_read(cx, |s| {
        s.active_timeline()
            .iter()
            .rev()
            .find_map(|i| match i {
                TimelineItem::AssistantTurn { id, markdown, .. } => {
                    Some((id.clone(), markdown.clone()))
                }
                _ => None,
            })
            .expect("completed AssistantTurn")
    });
    assert!(
        !reply_text.trim().is_empty(),
        "expected non-empty live reply from openrouter/free"
    );
    eprintln!("Live OpenRouter (`openrouter/free`) UI reply: {reply_text:?}");

    // 5. Verify real Assistant Copy & Fork buttons rendered and Fork works on the live reply
    let copy_btn = ElementId::Name(format!("copy-turn-{turn_id}").into());
    let fork_btn = ElementId::Name(format!("fork-turn-{turn_id}").into());
    ui.hover(cx, ElementId::Name(format!("turn-meta-{turn_id}").into()));
    ui.assert_visible(cx, copy_btn);
    ui.assert_visible(cx, fork_btn.clone());

    let orig_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    ui.click(cx, fork_btn);
    let forked_tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(forked_tid, orig_tid, "Fork button must branch live conversation");

    // 6. Verify Agent switch on the live session opens the secondary handoff confirmation dialog
    //    with the real OpenRouter conversation compressed into its preview!
    ui.open_agent_picker(cx);
    ui.click(cx, "pop-backend-AcpClaudeCode");
    ui.assert_visible(cx, "agent-switch-dialog");
    let preview = ui.store_read(cx, |s| {
        s.pending_agent_switch
            .as_ref()
            .map(|p| p.preview_summary.clone())
            .unwrap_or_default()
    });
    assert!(
        preview.contains("QIOQIO_LIVE_OK"),
        "handoff preview should contain compressed live conversation, got: {preview}"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.active_agent_backend),
        AgentBackend::Native,
        "agent must remain locked until user confirms handoff modal"
    );
    ui.click(cx, "agent-switch-cancel");
    ui.assert_absent(cx, "agent-switch-dialog");
}
