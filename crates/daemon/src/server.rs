use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::Utc;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, watch};

use qioqio_core::{EventEnvelope, SessionId, SessionStatus};

use crate::backend::{BackendNotification, DaemonSessionBackend, PendingHitlItem};
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    ClientFrame, DefaultSecretRedactor, MAX_FRAME_BYTES, OutboundRedactor, PROTOCOL_VERSION,
    ServerFrame, SessionStatusSnapshot, constant_time_eq, decode_client_frame,
    encode_server_frame,
};
use crate::webhook::{WebhookConfig, WebhookDispatcher, WebhookPayload};

/// Configuration for [`DaemonSessionHost`].
#[derive(Clone)]
pub struct DaemonHostConfig {
    pub auth_token: Option<String>,
    pub redactor: Arc<dyn OutboundRedactor>,
    pub webhook: Option<WebhookConfig>,
    pub broadcast_capacity: usize,
    pub max_frame_bytes: usize,
}

impl Default for DaemonHostConfig {
    fn default() -> Self {
        Self {
            auth_token: None,
            redactor: Arc::new(DefaultSecretRedactor::new()),
            webhook: None,
            broadcast_capacity: 1024,
            max_frame_bytes: MAX_FRAME_BYTES,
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
}

struct EventHistory {
    next_seq: u64,
    events: Vec<(u64, EventEnvelope)>,
}

/// Outcome of handling a single client control frame.
pub enum CommandOutcome {
    None,
    Reply(Box<ServerFrame>),
    Detach,
    Shutdown,
}

/// Transport-agnostic frame reader used by [`serve_frame_session`].
#[async_trait]
pub trait FrameReader: Send {
    /// Reads the next client frame, or `Ok(None)` on clean EOF.
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>>;
}

/// Transport-agnostic frame writer used by [`serve_frame_session`].
#[async_trait]
pub trait FrameWriter: Send {
    /// Redacts and transmits a server frame.
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()>;
}

/// Cancel-safe UTF-8 NDJSON frame reader that tolerates `\r\n` and `\n`.
pub struct NdjsonFrameReader<R> {
    reader: BufReader<R>,
    buf: Vec<u8>,
    max_bytes: usize,
}

impl<R: AsyncRead + Unpin + Send> NdjsonFrameReader<R> {
    /// Wraps an async byte stream for bounded NDJSON frame reading.
    pub fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            buf: Vec::new(),
            max_bytes,
        }
    }
}

#[async_trait]
impl<R: AsyncRead + Unpin + Send> FrameReader for NdjsonFrameReader<R> {
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>> {
        loop {
            let line = loop {
                let available = self.reader.fill_buf().await?;
                if available.is_empty() {
                    if self.buf.is_empty() {
                        return Ok(None);
                    }
                    let taken = std::mem::take(&mut self.buf);
                    break taken;
                }
                if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                    let take = pos + 1;
                    if self.buf.len().saturating_add(take) > self.max_bytes {
                        self.buf.clear();
                        return Err(DaemonError::Protocol(format!(
                            "NDJSON frame exceeds max size of {} bytes",
                            self.max_bytes
                        )));
                    }
                    self.buf.extend_from_slice(&available[..take]);
                    self.reader.consume(take);
                    let taken = std::mem::take(&mut self.buf);
                    break taken;
                }
                if self.buf.len().saturating_add(available.len()) > self.max_bytes {
                    self.buf.clear();
                    return Err(DaemonError::Protocol(format!(
                        "NDJSON frame exceeds max size of {} bytes",
                        self.max_bytes
                    )));
                }
                let len = available.len();
                self.buf.extend_from_slice(available);
                self.reader.consume(len);
            };

            let mut bytes = line;
            while matches!(bytes.last(), Some(b'\n' | b'\r')) {
                bytes.pop();
            }
            if bytes.is_empty() {
                continue;
            }
            let text = String::from_utf8(bytes)
                .map_err(|e| DaemonError::Protocol(format!("invalid UTF-8 frame: {e}")))?;
            return Ok(Some(decode_client_frame(&text)?));
        }
    }
}

/// UTF-8 NDJSON frame writer emitting compact `\n`-terminated frames through [`OutboundRedactor`].
pub struct NdjsonFrameWriter<W> {
    writer: W,
}

impl<W: AsyncWrite + Unpin + Send> NdjsonFrameWriter<W> {
    /// Wraps an async byte sink for NDJSON frame writing.
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

#[async_trait]
impl<W: AsyncWrite + Unpin + Send> FrameWriter for NdjsonFrameWriter<W> {
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()> {
        let encoded = encode_server_frame(frame, redactor)?;
        self.writer.write_all(encoded.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }
}

/// Stateful host bridging a [`DaemonSessionBackend`] to multiple concurrently attached clients.
pub struct DaemonSessionHost {
    backend: Arc<dyn DaemonSessionBackend>,
    config: DaemonHostConfig,
    webhook: Option<WebhookDispatcher>,
    history: RwLock<EventHistory>,
    live_tx: broadcast::Sender<LivePush>,
    write_lock: Mutex<()>,
    attached_clients: AtomicUsize,
    shutdown_tx: watch::Sender<bool>,
}

impl DaemonSessionHost {
    /// Starts a new session host and spawns its background notification ingestion loop.
    pub fn start(
        backend: Arc<dyn DaemonSessionBackend>,
        mut notifications: mpsc::UnboundedReceiver<BackendNotification>,
        config: DaemonHostConfig,
    ) -> Arc<Self> {
        let capacity = config.broadcast_capacity.max(16);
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
                next_seq: 1,
                events: Vec::new(),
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
                guard.events.push((seq, event.clone()));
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

    /// Returns all events with sequence strictly greater than `after_seq`.
    pub async fn events_after(&self, after_seq: u64) -> Vec<(u64, EventEnvelope)> {
        let guard = self.history.read().await;
        guard
            .events
            .iter()
            .filter(|(seq, _)| *seq > after_seq)
            .cloned()
            .collect()
    }

    /// Subscribes to daemon shutdown notifications.
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Signals all attached client loops and background listeners to stop cleanly.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    fn verify_auth(&self, provided: Option<&str>) -> bool {
        match &self.config.auth_token {
            None => true,
            Some(expected) => match provided {
                Some(got) => constant_time_eq(expected.as_bytes(), got.as_bytes()),
                None => false,
            },
        }
    }

    async fn attach_handshake(
        &self,
        from_seq: u64,
    ) -> (
        ServerFrame,
        Vec<(u64, EventEnvelope)>,
        Vec<PendingHitlItem>,
        broadcast::Receiver<LivePush>,
    ) {
        let (catchup, current_head_seq, live_rx) = {
            let guard = self.history.read().await;
            let live_rx = self.live_tx.subscribe();
            let head = guard.next_seq.saturating_sub(1);
            let catchup: Vec<(u64, EventEnvelope)> = guard
                .events
                .iter()
                .filter(|(seq, _)| *seq > from_seq)
                .cloned()
                .collect();
            (catchup, head, live_rx)
        };

        let pending = self.backend.pending_hitl().await;
        let status = self.backend.status().await;
        let head_event_id = self.backend.head_event_id().await;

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
            },
        };

        (welcome, catchup, pending, live_rx)
    }

    async fn handle_client_command(&self, frame: ClientFrame) -> CommandOutcome {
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
            ClientFrame::ShutdownDaemon => {
                let _guard = self.write_lock.lock().await;
                let _ = self.backend.shutdown().await;
                self.trigger_shutdown();
                CommandOutcome::Shutdown
            }
        }
    }
}

struct AttachedGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> AttachedGuard<'a> {
    fn acquire(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for AttachedGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serves a single NDJSON stream client connection (IPC socket, named pipe, or stdio tunnel).
pub async fn serve_connection<R, W>(
    host: Arc<DaemonSessionHost>,
    reader: R,
    writer: W,
) -> DaemonResult<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let frame_reader = NdjsonFrameReader::new(reader, host.max_frame_bytes());
    let frame_writer = NdjsonFrameWriter::new(writer);
    serve_frame_session(host, frame_reader, frame_writer).await
}

/// Shared protocol loop for both NDJSON streams and WebSocket connections.
pub async fn serve_frame_session<R, W>(
    host: Arc<DaemonSessionHost>,
    mut reader: R,
    mut writer: W,
) -> DaemonResult<()>
where
    R: FrameReader,
    W: FrameWriter,
{
    let redactor = host.redactor();

    let first = match reader.recv_frame().await {
        Ok(Some(frame)) => frame,
        Ok(None) => return Ok(()),
        Err(err) => {
            let _ = writer
                .send_frame(
                    &ServerFrame::Error {
                        code: "invalid_hello".to_owned(),
                        message: err.to_string(),
                    },
                    redactor,
                )
                .await;
            return Err(err);
        }
    };

    let (protocol_version, auth_token, subscribe_from_seq) = match first {
        ClientFrame::Hello {
            protocol_version,
            auth_token,
            subscribe_from_seq,
            ..
        } => (protocol_version, auth_token, subscribe_from_seq),
        _ => {
            let err_frame = ServerFrame::Error {
                code: "expected_hello".to_owned(),
                message: "first client frame must be hello".to_owned(),
            };
            let _ = writer.send_frame(&err_frame, redactor).await;
            return Err(DaemonError::Protocol(
                "first client frame must be hello".to_owned(),
            ));
        }
    };

    if protocol_version != PROTOCOL_VERSION {
        let err_frame = ServerFrame::Error {
            code: "unsupported_protocol_version".to_owned(),
            message: format!(
                "unsupported protocol version {protocol_version}; daemon speaks {PROTOCOL_VERSION}"
            ),
        };
        let _ = writer.send_frame(&err_frame, redactor).await;
        return Err(DaemonError::Protocol(format!(
            "unsupported protocol version {protocol_version}"
        )));
    }

    if !host.verify_auth(auth_token.as_deref()) {
        let err_frame = ServerFrame::Error {
            code: "unauthorized".to_owned(),
            message: "invalid or missing auth token".to_owned(),
        };
        let _ = writer.send_frame(&err_frame, redactor).await;
        return Err(DaemonError::Unauthorized(
            "invalid or missing auth token".to_owned(),
        ));
    }

    let _guard = AttachedGuard::acquire(&host.attached_clients);
    let (welcome, catchup, pending_hitl, mut live_rx) =
        host.attach_handshake(subscribe_from_seq).await;
    writer.send_frame(&welcome, redactor).await?;

    let mut last_sent_seq = subscribe_from_seq;
    for (seq, event) in catchup {
        if seq > last_sent_seq {
            last_sent_seq = seq;
            writer
                .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                .await?;
        }
    }

    let mut sent_hitl_ids = HashSet::new();
    for item in pending_hitl {
        if sent_hitl_ids.insert(item.request_id.clone()) {
            writer
                .send_frame(
                    &ServerFrame::PendingHitl {
                        request_id: item.request_id,
                        prompt: item.prompt,
                        high_risk_reason: item.high_risk_reason,
                    },
                    redactor,
                )
                .await?;
        }
    }

    let mut shutdown_rx = host.subscribe_shutdown();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        tokio::select! {
            incoming = reader.recv_frame() => {
                match incoming {
                    Ok(Some(frame)) => {
                        match host.handle_client_command(frame).await {
                            CommandOutcome::None => {}
                            CommandOutcome::Reply(reply) => {
                                writer.send_frame(&reply, redactor).await?;
                            }
                            CommandOutcome::Detach | CommandOutcome::Shutdown => {
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = writer.send_frame(
                            &ServerFrame::Error {
                                code: "protocol_error".to_owned(),
                                message: err.to_string(),
                            },
                            redactor,
                        ).await;
                        return Err(err);
                    }
                }
            }
            pushed = live_rx.recv() => {
                match pushed {
                    Ok(LivePush::Event { seq, event }) => {
                        if seq > last_sent_seq {
                            last_sent_seq = seq;
                            writer
                                .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                                .await?;
                        }
                    }
                    Ok(LivePush::PendingHitl(item)) => {
                        if sent_hitl_ids.insert(item.request_id.clone()) {
                            writer
                                .send_frame(
                                    &ServerFrame::PendingHitl {
                                        request_id: item.request_id,
                                        prompt: item.prompt,
                                        high_risk_reason: item.high_risk_reason,
                                    },
                                    redactor,
                                )
                                .await?;
                        }
                    }
                    Ok(LivePush::ActionableAlert { kind, message, options }) => {
                        writer
                            .send_frame(
                                &ServerFrame::ActionableAlert { kind, message, options },
                                redactor,
                            )
                            .await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for (seq, event) in host.events_after(last_sent_seq).await {
                            if seq > last_sent_seq {
                                last_sent_seq = seq;
                                writer
                                    .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                                    .await?;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    Ok(())
}
