//! Headless UI protocol tests (`ui_core`): no TTY required.
//!
//! A `MockFrontend` (or raw protocol channels) drives a real
//! `InteractiveSessionController` through `UiController`, asserting the
//! `UiAction` / `UiEvent` / `UiViewSnapshot` contracts offline.

mod core_part_a;
mod core_part_b;
mod cyber_hud;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState,
};
use qioqio_cli::interactive::history::event_to_transcript_entry;
use qioqio_cli::interactive::hitl::HitlUiRequest;
use qioqio_cli::ui_core::{
    ApprovalDecision, ApprovalTier, AskUserPrompt, ApprovalPrompt, ComposerCore, FileCompleter,
    MockFrontend, NoticeLevel, PopupKind, SemanticBlock, StreamingDelta, TurnPhase, UiAction,
    UiController, UiControllerSession, UiEvent, default_slash_popup_items, run_headless_session,
};
use qioqio_core::{
    AgentId, EventEnvelope, EventId, EventPayload, ExecutorKind, FinishReason, LlmStreamChunk,
    ModelStreamUpdate, ToolCallId, ToolCallSpec, ToolOutput,
};
use qioqio_profiles::{CliOverrides, ProfileConfig, UserAuxConfig};
use serde_json::json;
use tokio::sync::mpsc;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);

// ----------------------------------------------------------------------
// Local harness
// ----------------------------------------------------------------------

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_headless_ui_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn load_test_profile() -> ProfileConfig {
    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let overlays = [PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml")];
    qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &overlays,
        Some(&CliOverrides::default()),
    )
    .expect("load software-dev test profile")
}

pub(crate) fn write_mock_script(dir: &Path, name: &str, body: serde_json::Value) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(&body).expect("serialize mock"))
        .expect("write mock script");
    path
}

pub(crate) async fn spawn_session(
    ws: &TempDir,
    mock: &Path,
) -> (
    InteractiveSessionController,
    mpsc::UnboundedReceiver<ControllerEvent>,
    mpsc::Receiver<HitlUiRequest>,
) {
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_test_profile(),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock.to_path_buf()),
            run_stop_without_writes: true,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(ws.path().join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn headless session");
    (ctrl, event_rx, hitl_rx)
}

/// Drains protocol events until the first `TurnPhase(Idle)` that follows a
/// non-idle phase.
pub(crate) async fn collect_until_idle(
    event_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
) -> Vec<UiEvent> {
    let mut events = Vec::new();
    let mut seen_active = false;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for idle turn")
            .expect("ui event channel closed unexpectedly");
        let is_idle = matches!(&ev, UiEvent::TurnPhase(TurnPhase::Idle));
        seen_active |= matches!(&ev, UiEvent::TurnPhase(p) if !matches!(p, TurnPhase::Idle));
        events.push(ev);
        if is_idle && seen_active {
            return events;
        }
    }
}

/// Waits for the first event matching `pred`, discarding non-matching ones.
pub(crate) async fn wait_for_event(
    event_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    pred: impl Fn(&UiEvent) -> bool,
) -> UiEvent {
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for protocol event")
            .expect("ui event channel closed unexpectedly");
        if pred(&ev) {
            return ev;
        }
    }
}

pub(crate) fn block_of(events: &[UiEvent], pred: impl Fn(&SemanticBlock) -> bool) -> SemanticBlock {
    events
        .iter()
        .find_map(|ev| match ev {
            UiEvent::CommitBlock(block) if pred(block) => Some(block.clone()),
            _ => None,
        })
        .expect("expected matching CommitBlock event")
}

