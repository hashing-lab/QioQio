use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::Utc;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, watch};

use qioqio_core::{EventEnvelope, SessionId, SessionStatus};

use crate::backend::{BackendNotification, DaemonSessionBackend, PendingHitlItem};
use crate::cold_replay::count_events_jsonl_sync;
pub use crate::framing::{FrameReader, FrameWriter, NdjsonFrameReader, NdjsonFrameWriter};
use crate::mission::{MissionControlHandler, MissionControlRequest};
use crate::protocol::{
    ClientFrame, DefaultSecretRedactor, MAX_FRAME_BYTES, MissionSummarySnapshot,
    OutboundRedactor, ServerFrame, SessionStatusSnapshot, constant_time_eq,
};
pub use crate::server_loop::{serve_connection, serve_frame_session};
use crate::webhook::{WebhookConfig, WebhookDispatcher, WebhookPayload};

/// Configuration for [`DaemonSessionHost`].
#[derive(Clone)]
pub struct DaemonHostConfig {
    pub auth_token: Option<String>,
    pub redactor: Arc<dyn OutboundRedactor>,
    pub webhook: Option<WebhookConfig>,
    pub broadcast_capacity: usize,
    pub max_frame_bytes: usize,
    pub max_memory_events: usize,
    pub mission_control: Option<Arc<dyn MissionControlHandler>>,
    pub workdir: Option<PathBuf>,
    pub profile_name: Option<String>,
}

impl Default for DaemonHostConfig {
    fn default() -> Self {
        Self {
            auth_token: None,
            redactor: Arc::new(DefaultSecretRedactor::new()),
            webhook: None,
            broadcast_capacity: 1024,
            max_frame_bytes: MAX_FRAME_BYTES,
            max_memory_events: 4096,
            mission_control: None,
            workdir: None,
            profile_name: None,
        }
    }
}

/// Live broadcast item emitted by the host's ingestion loop.
#[derive(Clone, Debug)]
pub enum LivePush {
    Event {
        seq: u64,
        event: EventEnvelope,
    },
    PendingHitl(PendingHitlItem),
    ActionableAlert {
        kind: String,
        message: String,
        options: Vec<String>,
    },
    StatusUpdate(SessionStatusSnapshot),
    MissionSummarySnapshot(MissionSummarySnapshot),
}

struct EventHistory {
    next_seq: u64,
    max_memory_events: usize,
    events: VecDeque<(u64, EventEnvelope)>,
}

/// Outcome of handling a single client control frame.
pub enum CommandOutcome {
    None,
    Reply(Box<ServerFrame>),
    Detach,
    Shutdown,
}

/// Stateful host bridging a [`DaemonSessionBackend`] to multiple concurrently attached clients.
pub struct DaemonSessionHost {
    backend: Arc<dyn DaemonSessionBackend>,
    config: DaemonHostConfig,
    webhook: Option<WebhookDispatcher>,
    history: RwLock<EventHistory>,
    live_tx: broadcast::Sender<LivePush>,
    write_lock: Mutex<()>,
    pub(crate) attached_clients: AtomicUsize,
    shutdown_tx: watch::Sender<bool>,
}

impl std::fmt::Debug for DaemonSessionHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonSessionHost")
            .field("session_id", &self.backend.session_id())
            .field("attached_clients", &self.attached_clients.load(Ordering::SeqCst))
            .finish()
    }
}

impl DaemonSessionHost {
    /// Starts a new session host and spawns its background notification ingestion loop.
    pub fn start(
        backend: Arc<dyn DaemonSessionBackend>,
        mut notifications: mpsc::UnboundedReceiver<BackendNotification>,
        config: DaemonHostConfig,
    ) -> Arc<Self> {
        let capacity = config.broadcast_capacity.max(16);
        let max_memory_events = config.max_memory_events.max(1);
        let initial_persisted = backend
            .event_log_path()
            .as_deref()
            .map(count_events_jsonl_sync)
            .unwrap_or(0);
        let (live_tx, _) = broadcast::channel(capacity);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let webhook = config
            .webhook
            .clone()
            .map(|cfg| WebhookDispatcher::new(cfg, Arc::clone(&config.redactor)));

        let host = Arc::new(Self {
            backend,
            config,
            webhook,
            history: RwLock::new(EventHistory {
                next_seq: initial_persisted.saturating_add(1),
                max_memory_events,
                events: VecDeque::with_capacity(max_memory_events.min(4096)),
            }),
            live_tx,
            write_lock: Mutex::new(()),
            attached_clients: AtomicUsize::new(0),
            shutdown_tx,
        });

        let ingest_host = Arc::clone(&host);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    maybe_notif = notifications.recv() => {
                        let Some(notif) = maybe_notif else {
                            break;
                        };
                        ingest_host.ingest_notification(notif).await;
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        host
    }

    async fn ingest_notification(&self, notif: BackendNotification) {
        match notif {
            BackendNotification::Event(event) => {
                // Hold history write lock while publishing to `live_tx` so attach catch-up + live
                // subscription has a strict linearizable cutpoint with zero gaps and zero duplicates.
                let mut guard = self.history.write().await;
                let seq = guard.next_seq;
                guard.next_seq = guard.next_seq.saturating_add(1);
                guard.events.push_back((seq, event.clone()));
                while guard.events.len() > guard.max_memory_events {
                    guard.events.pop_front();
                }
                let _ = self.live_tx.send(LivePush::Event { seq, event });
            }
            BackendNotification::PendingHitl(item) => {
                let _ = self.live_tx.send(LivePush::PendingHitl(item.clone()));
                if let Some(dispatcher) = &self.webhook {
                    let status = self.backend.status().await;
                    dispatcher.spawn_notify(WebhookPayload {
                        event_type: "pending_hitl".to_owned(),
                        session_id: self.backend.session_id(),
                        status,
                        summary: format!("Pending HITL {}: {}", item.request_id, item.prompt),
                        pending_hitl: Some(item),
                        timestamp: Utc::now(),
                    });
                }
            }
            BackendNotification::ActionableAlert {
                kind,
                message,
                options,
            } => {
                let _ = self.live_tx.send(LivePush::ActionableAlert {
                    kind,
                    message,
                    options,
                });
            }
            BackendNotification::StatusChanged(status) => {
                let snapshot = self.status_snapshot().await;
                let _ = self.live_tx.send(LivePush::StatusUpdate(snapshot));
                if matches!(
                    status,
                    SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
                ) && let Some(dispatcher) = &self.webhook
                {
                    let event_type = match status {
                        SessionStatus::Completed => "session_completed",
                        SessionStatus::Failed => "session_failed",
                        SessionStatus::Cancelled => "session_cancelled",
                        _ => "session_status",
                    };
                    dispatcher.spawn_notify(WebhookPayload {
                        event_type: event_type.to_owned(),
                        session_id: self.backend.session_id(),
                        status,
                        summary: format!("Session transitioned to {status:?}"),
                        pending_hitl: None,
                        timestamp: Utc::now(),
                    });
                }
            }
        }
    }

    /// Returns the host's configured outbound redactor.
    pub fn redactor(&self) -> &dyn OutboundRedactor {
        self.config.redactor.as_ref()
    }

    /// Returns the configured max frame size in bytes.
    pub fn max_frame_bytes(&self) -> usize {
        self.config.max_frame_bytes
    }

    /// Returns the managed session ID.
    pub fn session_id(&self) -> SessionId {
        self.backend.session_id()
    }

    /// Returns the count of currently attached client connections.
    pub fn attached_client_count(&self) -> usize {
        self.attached_clients.load(Ordering::SeqCst)
    }

    /// Returns the latest sequence number assigned to a buffered event (`0` if empty).
    pub async fn current_head_seq(&self) -> u64 {
        self.history.read().await.next_seq.saturating_sub(1)
    }

    /// Returns a point-in-time [`SessionStatusSnapshot`] for this hosted session.
    pub async fn status_snapshot(&self) -> SessionStatusSnapshot {
        let current_seq = self.current_head_seq().await;
        let pending = self.backend.pending_hitl().await;
        let status = self.backend.status().await;
        let head_event_id = self.backend.head_event_id().await;
        let compaction_capability = self.backend.compaction_capability().await;
        let ctx_snap = self.backend.context_snapshot().await;
        SessionStatusSnapshot {
            status,
            head_event_id,
            current_seq,
            pending_hitl_count: pending.len(),
            attached_clients: self.attached_clients.load(Ordering::SeqCst),
            active_agent: None,
            summary: None,
            compaction_capability,
            active_context_tokens_est: ctx_snap.active_context_tokens_est,
            last_input_tokens: ctx_snap.last_input_tokens,
            last_turn_input_tokens: ctx_snap.last_turn_input_tokens,
            context_limit_tokens: ctx_snap.context_limit_tokens,
        }
    }

    /// Returns all events with sequence strictly greater than `after_seq`, transparently falling
    /// back to persisted `events.jsonl` if memory sliding window has evicted earlier sequences.
    pub async fn events_after(&self, after_seq: u64) -> Vec<(u64, EventEnvelope)> {
        let (head, oldest_mem_seq, mem_events) = {
            let guard = self.history.read().await;
            let head = guard.next_seq.saturating_sub(1);
            let oldest = guard.events.front().map(|(seq, _)| *seq);
            let mem: Vec<(u64, EventEnvelope)> = guard
                .events
                .iter()
                .filter(|(seq, _)| *seq > after_seq)
                .cloned()
                .collect();
            (head, oldest, mem)
        };
        self.collect_catchup_from_snapshot(after_seq, head, oldest_mem_seq, mem_events)
            .await
    }

    async fn collect_catchup_from_snapshot(
        &self,
        after_seq: u64,
        head: u64,
        oldest_mem_seq: Option<u64>,
        mem_events: Vec<(u64, EventEnvelope)>,
    ) -> Vec<(u64, EventEnvelope)> {
        let cold_up_to = match oldest_mem_seq {
            Some(oldest) if after_seq.saturating_add(1) < oldest => Some(oldest.saturating_sub(1)),
            None if after_seq < head => Some(head),
            _ => None,
        };
        let Some(up_to) = cold_up_to else {
            return mem_events;
        };
        let cold = match self
            .backend
            .replay_persisted_events(after_seq, Some(up_to))
            .await
        {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(
                    after_seq,
                    up_to,
                    error = %err,
                    "cold events.jsonl replay failed; serving memory buffer only"
                );
                Vec::new()
            }
        };
        let mut combined = Vec::with_capacity(cold.len().saturating_add(mem_events.len()));
        let mut last_seq = after_seq;
        for (seq, ev) in cold.into_iter().chain(mem_events) {
            if seq > last_seq {
                last_seq = seq;
                combined.push((seq, ev));
            }
        }
        combined
    }

    /// Subscribes to daemon shutdown notifications.
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Signals all attached client loops and background listeners to stop cleanly.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Gracefully shuts down the underlying session backend and stops all attached loops.
    pub async fn shutdown(&self) {
        let _guard = self.write_lock.lock().await;
        let _ = self.backend.shutdown().await;
        self.trigger_shutdown();
    }

    pub(crate) fn verify_auth(&self, provided: Option<&str>) -> bool {
        match &self.config.auth_token {
            None => true,
            Some(expected) => match provided {
                Some(got) => constant_time_eq(expected.as_bytes(), got.as_bytes()),
                None => false,
            },
        }
    }

    pub(crate) async fn attach_handshake(
        &self,
        from_seq: u64,
    ) -> (
        ServerFrame,
        Vec<(u64, EventEnvelope)>,
        Vec<PendingHitlItem>,
        broadcast::Receiver<LivePush>,
    ) {
        let (mem_catchup, current_head_seq, oldest_mem_seq, live_rx) = {
            let guard = self.history.read().await;
            let live_rx = self.live_tx.subscribe();
            let head = guard.next_seq.saturating_sub(1);
            let oldest = guard.events.front().map(|(seq, _)| *seq);
            let catchup: Vec<(u64, EventEnvelope)> = guard
                .events
                .iter()
                .filter(|(seq, _)| *seq > from_seq)
                .cloned()
                .collect();
            (catchup, head, oldest, live_rx)
        };
        let catchup = self
            .collect_catchup_from_snapshot(from_seq, current_head_seq, oldest_mem_seq, mem_catchup)
            .await;

        let pending = self.backend.pending_hitl().await;
        let status = self.backend.status().await;
        let head_event_id = self.backend.head_event_id().await;
        let compaction_capability = self.backend.compaction_capability().await;
        let ctx_snap = self.backend.context_snapshot().await;

        let welcome = ServerFrame::Welcome {
            session_id: self.backend.session_id(),
            server_os: std::env::consts::OS.to_owned(),
            current_head_seq,
            status_snapshot: SessionStatusSnapshot {
                status,
                head_event_id,
                current_seq: current_head_seq,
                pending_hitl_count: pending.len(),
                attached_clients: self.attached_clients.load(Ordering::SeqCst),
                active_agent: None,
                summary: None,
                compaction_capability,
                active_context_tokens_est: ctx_snap.active_context_tokens_est,
                last_input_tokens: ctx_snap.last_input_tokens,
                last_turn_input_tokens: ctx_snap.last_turn_input_tokens,
                context_limit_tokens: ctx_snap.context_limit_tokens,
            },
        };

        (welcome, catchup, pending, live_rx)
    }

    /// Broadcasts an authoritative [`MissionSummarySnapshot`] to all attached clients.
    pub fn publish_mission_summary(&self, snapshot: MissionSummarySnapshot) {
        let _ = self.live_tx.send(LivePush::MissionSummarySnapshot(snapshot));
    }

    /// Broadcasts an [`ActionableAlert`] to all attached clients.
    pub fn publish_actionable_alert(&self, kind: String, message: String, options: Vec<String>) {
        let _ = self.live_tx.send(LivePush::ActionableAlert {
            kind,
            message,
            options,
        });
    }

    /// Pauses this hosted session directly via its backend.
    pub async fn pause(&self, release_lock: bool) -> crate::error::DaemonResult<()> {
        let _guard = self.write_lock.lock().await;
        self.backend.pause(release_lock).await?;
        let snapshot = self.status_snapshot().await;
        let _ = self.live_tx.send(LivePush::StatusUpdate(snapshot));
        Ok(())
    }

    /// Resumes this hosted session directly via its backend.
    pub async fn resume(&self) -> crate::error::DaemonResult<()> {
        let _guard = self.write_lock.lock().await;
        self.backend.resume().await?;
        let snapshot = self.status_snapshot().await;
        let _ = self.live_tx.send(LivePush::StatusUpdate(snapshot));
        Ok(())
    }

    pub(crate) async fn handle_client_command(&self, frame: ClientFrame) -> CommandOutcome {
        match frame {
            ClientFrame::Hello { .. } => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                code: "unexpected_hello".to_owned(),
                message: "hello handshake already completed".to_owned(),
            })),
            ClientFrame::Ping { ts_ms } => {
                CommandOutcome::Reply(Box::new(ServerFrame::Pong { ts_ms }))
            }
            ClientFrame::Detach => CommandOutcome::Detach,
            ClientFrame::FollowUp {
                prompt,
                attachments,
            } => {
                let _guard = self.write_lock.lock().await;
                match self.backend.submit_follow_up(prompt, attachments).await {
                    Ok(()) => CommandOutcome::None,
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "follow_up_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::Steer {
                target_agent,
                message,
            } => {
                let _guard = self.write_lock.lock().await;
                match self.backend.submit_steer(target_agent, message).await {
                    Ok(()) => CommandOutcome::None,
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "steer_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::HitlDecision {
                request_id,
                approved,
                user_input,
            } => {
                let _guard = self.write_lock.lock().await;
                match self
                    .backend
                    .submit_hitl_decision(request_id, approved, user_input)
                    .await
                {
                    Ok(()) => CommandOutcome::None,
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "hitl_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::CancelCurrentTurn { target_agent } => {
                let _guard = self.write_lock.lock().await;
                match self.backend.cancel_current_turn(target_agent).await {
                    Ok(()) => CommandOutcome::None,
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "cancel_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::Rewind {
                target_event_id,
                include_workspace,
            } => {
                let _guard = self.write_lock.lock().await;
                match self
                    .backend
                    .rewind(target_event_id.into(), include_workspace)
                    .await
                {
                    Ok(()) => CommandOutcome::None,
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "rewind_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::Compact {
                target_tokens,
                keep_recent,
                request_id,
            } => {
                let _guard = self.write_lock.lock().await;
                match self
                    .backend
                    .compact(target_tokens, keep_recent, request_id)
                    .await
                {
                    Ok(outcome) => {
                        let snapshot = self.status_snapshot().await;
                        let _ = self.live_tx.send(LivePush::StatusUpdate(snapshot));
                        CommandOutcome::Reply(Box::new(ServerFrame::CompactResult(outcome)))
                    }
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "compact_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::Pause { release_lock } => {
                let _guard = self.write_lock.lock().await;
                match self.backend.pause(release_lock).await {
                    Ok(()) => {
                        let snapshot = self.status_snapshot().await;
                        CommandOutcome::Reply(Box::new(ServerFrame::StatusUpdate {
                            status_snapshot: snapshot,
                        }))
                    }
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "pause_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::Resume => {
                let _guard = self.write_lock.lock().await;
                match self.backend.resume().await {
                    Ok(()) => {
                        let snapshot = self.status_snapshot().await;
                        CommandOutcome::Reply(Box::new(ServerFrame::StatusUpdate {
                            status_snapshot: snapshot,
                        }))
                    }
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "resume_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::MissionControl {
                mission_id,
                unit_id,
                action,
                release_lock,
                message,
                additional_tokens,
                additional_wall_secs,
            } => {
                let Some(handler) = self.config.mission_control.as_ref() else {
                    return CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "not_supported".to_owned(),
                        message: "mission control is not wired for this session host".to_owned(),
                    }));
                };
                let req = MissionControlRequest {
                    mission_id,
                    unit_id,
                    action,
                    release_lock,
                    message,
                    additional_tokens,
                    additional_wall_secs,
                };
                match handler.handle_mission_control(req).await {
                    Ok(snapshot) => {
                        CommandOutcome::Reply(Box::new(ServerFrame::MissionSummarySnapshot(snapshot)))
                    }
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "mission_control_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::ReloadMcp => {
                let _guard = self.write_lock.lock().await;
                match self.backend.reload_mcp().await {
                    Ok(summary) => CommandOutcome::Reply(Box::new(ServerFrame::ActionableAlert {
                        kind: "mcp_reloaded".to_owned(),
                        message: summary,
                        options: Vec::new(),
                    })),
                    Err(err) => CommandOutcome::Reply(Box::new(ServerFrame::Error {
                        code: "reload_mcp_failed".to_owned(),
                        message: err.to_string(),
                    })),
                }
            }
            ClientFrame::ShutdownDaemon => {
                let _guard = self.write_lock.lock().await;
                let _ = self.backend.shutdown().await;
                self.trigger_shutdown();
                CommandOutcome::Shutdown
            }
        }
    }
}
