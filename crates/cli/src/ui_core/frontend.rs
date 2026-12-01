//! The thin frontend contract plus the headless reference frontend.
//!
//! Any new UI (today's tests, tomorrow's `iocraft` inline renderer) implements
//! [`UiFrontend`] and gets 100% of the business capability from
//! [`crate::ui_core::UiController`] over pure channels.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::{mpsc, watch};

use crate::interactive::controller::InteractiveSessionController;
use crate::ui_core::controller::UiController;
use crate::ui_core::protocol::{TurnPhase, UiAction, UiEvent, UiViewSnapshot};

/// Unified frontend trait. A frontend draws semantic data and translates
/// terminal input into [`UiAction`]s; it owns no session, slash, HITL, or
/// streaming logic.
#[async_trait]
pub trait UiFrontend: Send {
    async fn run(
        self: Box<Self>,
        action_tx: mpsc::UnboundedSender<UiAction>,
        event_rx: mpsc::UnboundedReceiver<UiEvent>,
        snapshot_rx: watch::Receiver<UiViewSnapshot>,
    ) -> Result<()>;
}

/// Protocol channels for frontends that attach to the raw legacy controller
/// streams instead of the headless bridge (the existing `plain` / `tui`
/// adapters). The action channel is already closed, the event channel is
/// empty, and the snapshot stays at its default.
pub fn detached_protocol_channels() -> (
    mpsc::UnboundedSender<UiAction>,
    mpsc::UnboundedReceiver<UiEvent>,
    watch::Receiver<UiViewSnapshot>,
) {
    let (action_tx, action_rx) = mpsc::unbounded_channel();
    drop(action_rx);
    let (_event_tx, event_rx) = mpsc::unbounded_channel();
    let (_snapshot_tx, snapshot_rx) = watch::channel(UiViewSnapshot::default());
    (action_tx, event_rx, snapshot_rx)
}

/// Shared recording sink for [`MockFrontend`].
#[derive(Clone, Default)]
pub struct MockFrontendRecorder {
    /// Every `UiEvent` received, in arrival order.
    pub events: Arc<Mutex<Vec<UiEvent>>>,
    /// The snapshot captured just before each event arrived.
    pub snapshots: Arc<Mutex<Vec<UiViewSnapshot>>>,
}

impl MockFrontendRecorder {
    pub fn events_snapshot(&self) -> Vec<UiEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn snapshots_snapshot(&self) -> Vec<UiViewSnapshot> {
        self.snapshots.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// Render-free reference frontend: sends a scripted list of `UiAction`s, then
/// (optionally) waits for the first turn-idle transition before sending the
/// post-idle batch, and records every `UiEvent` (plus the snapshot
/// progression) until `Shutdown`. This is the harness the deterministic
/// headless tests drive.
pub struct MockFrontend {
    actions: Vec<UiAction>,
    post_idle_actions: Vec<UiAction>,
    recorder: MockFrontendRecorder,
}

impl MockFrontend {
    /// Returns the frontend plus its shared recorder. `post_idle_actions` are
    /// sent after the first `TurnPhase(Idle)` that follows a non-idle phase;
    /// leave that batch empty when the script runs no turn.
    pub fn with_script(
        actions: Vec<UiAction>,
        post_idle_actions: Vec<UiAction>,
    ) -> (Self, MockFrontendRecorder) {
        let recorder = MockFrontendRecorder::default();
        (Self { actions, post_idle_actions, recorder: recorder.clone() }, recorder)
    }
}

#[async_trait]
impl UiFrontend for MockFrontend {
    async fn run(
        self: Box<Self>,
        action_tx: mpsc::UnboundedSender<UiAction>,
        mut event_rx: mpsc::UnboundedReceiver<UiEvent>,
        snapshot_rx: watch::Receiver<UiViewSnapshot>,
    ) -> Result<()> {
        let mut post_idle = self.post_idle_actions;
        for action in &self.actions {
            let _ = action_tx.send(action.clone());
        }
        let mut seen_active_phase = false;
        loop {
            self.recorder
                .snapshots
                .lock()
                .map(|mut g| g.push(snapshot_rx.borrow().clone()))
                .unwrap_or_default();
            let Some(ev) = event_rx.recv().await else {
                return Ok(());
            };
            let is_shutdown = matches!(ev, UiEvent::Shutdown);
            if let UiEvent::TurnPhase(phase) = &ev {
                if matches!(phase, TurnPhase::Idle) && seen_active_phase && !post_idle.is_empty() {
                    for action in post_idle.drain(..) {
                        let _ = action_tx.send(action);
                    }
                }
                if !matches!(phase, TurnPhase::Idle) {
                    seen_active_phase = true;
                }
            }
            self.recorder
                .events
                .lock()
                .map(|mut g| g.push(ev))
                .unwrap_or_default();
            if is_shutdown {
                return Ok(());
            }
        }
    }
}

/// Full headless assembly: spawns the [`UiController`] bridge and runs the
/// frontend against its protocol channels. On exit the session controller is
/// shut down cleanly (sandbox teardown included).
pub async fn run_headless_session(
    controller: &InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<crate::interactive::controller::ControllerEvent>,
    hitl_rx: mpsc::Receiver<crate::interactive::hitl::HitlUiRequest>,
    frontend: Box<dyn UiFrontend>,
) -> Result<()> {
    let session = UiController::spawn(controller.clone(), event_rx, hitl_rx).await?;
    let res = frontend.run(session.action_tx, session.event_rx, session.snapshot_rx).await;
    let _ = controller.shutdown().await;
    res
}
