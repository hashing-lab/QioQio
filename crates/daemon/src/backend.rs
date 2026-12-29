use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardLayer, BlackboardOp, EventEnvelope, EventId, EventLog, EventPayload,
    ExecutorKind, InMemoryEventLog, JsonlTreeEventLog, SessionId, SessionStatus,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    AttachmentRef, DaemonCompactOutcome, SessionCapability, SessionContextSnapshot,
};

/// Pending human-in-the-loop approval or question raised by the backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingHitlItem {
    pub request_id: String,
    pub prompt: String,
    pub high_risk_reason: String,
    /// Structured ask-user payload (`ask_user` tool / `M18` refusal cards): preset option
    /// labels, their safe default, and the high-risk flag. Empty for plain tool approvals.
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub default_option: Option<String>,
    #[serde(default)]
    pub high_risk: bool,
    #[serde(default)]
    pub is_ask_user: bool,
}

/// Resolution returned to a waiting backend HITL request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HitlResolution {
    pub approved: bool,
    pub user_input: Option<String>,
}

/// Asynchronous notifications pushed by a session backend into [`crate::server::DaemonSessionHost`].
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // `Event` is the dominant hot-path variant; avoid per-event heap boxing.
pub enum BackendNotification {
    Event(EventEnvelope),
    PendingHitl(PendingHitlItem),
    ActionableAlert {
        kind: String,
        message: String,
        options: Vec<String>,
    },
    StatusChanged(SessionStatus),
}

/// Bridge trait decoupling `qioqio-daemon` from concrete `InteractiveSessionController` / `HarnessEngine` types.
#[async_trait]
pub trait DaemonSessionBackend: Send + Sync {
    /// Returns the unique session ID owned by this backend.
    fn session_id(&self) -> SessionId;

    /// Returns the current lifecycle status of the session.
    async fn status(&self) -> SessionStatus;

    /// Returns the current head event ID in the event tree, if any.
    async fn head_event_id(&self) -> Option<EventId>;

    /// Returns all currently unresolved HITL prompts awaiting client decision.
    async fn pending_hitl(&self) -> Vec<PendingHitlItem>;

    /// Submits a new follow-up user turn with optional attachments.
    async fn submit_follow_up(
        &self,
        prompt: String,
        attachments: Vec<AttachmentRef>,
    ) -> DaemonResult<()>;

    /// Injects a steering directive for an active or named agent.
    async fn submit_steer(
        &self,
        target_agent: Option<String>,
        message: String,
    ) -> DaemonResult<()>;

    /// Submits the user's approval/denial for a pending HITL request.
    async fn submit_hitl_decision(
        &self,
        request_id: String,
        approved: bool,
        user_input: Option<String>,
    ) -> DaemonResult<()>;

    /// Requests cancellation of the currently running turn.
    async fn cancel_current_turn(&self, target_agent: Option<String>) -> DaemonResult<()>;

    /// Pauses the hosted session (`release_lock = false` for hot suspend; `true` for cold suspend).
    async fn pause(&self, _release_lock: bool) -> DaemonResult<()> {
        Err(DaemonError::Unsupported(
            "pause control is not supported by this session backend".to_owned(),
        ))
    }

    /// Resumes a paused session.
    async fn resume(&self) -> DaemonResult<()> {
        Err(DaemonError::Unsupported(
            "resume control is not supported by this session backend".to_owned(),
        ))
    }

    /// Rewinds the session's event head (and optionally workspace) to `target_event_id`.
    async fn rewind(&self, target_event_id: EventId, include_workspace: bool) -> DaemonResult<()>;

    /// Executes authoritative runtime L2 context compaction if supported by this session.
    async fn compact(
        &self,
        _target_tokens: Option<usize>,
        _keep_recent: Option<usize>,
        _request_id: Option<String>,
    ) -> DaemonResult<DaemonCompactOutcome> {
        Err(DaemonError::Backend(
            "context compaction is unsupported by this session backend".to_owned(),
        ))
    }

    /// Advertises whether this session owner supports local runtime compaction.
    async fn compaction_capability(&self) -> SessionCapability {
        SessionCapability::Unknown
    }

    /// Returns authoritative context usage metrics for this session.
    async fn context_snapshot(&self) -> SessionContextSnapshot {
        SessionContextSnapshot::default()
    }

    /// Gracefully shuts down the underlying session backend.
    async fn shutdown(&self) -> DaemonResult<()>;

    /// Manually reloads managed MCP server connections between turns.
    async fn reload_mcp(&self) -> DaemonResult<String> {
        Err(DaemonError::Unsupported(
            "MCP reload is not supported by this session backend".to_owned(),
        ))
    }

    /// Optional persisted `events.jsonl` path for cold catch-up when memory ring buffer overflows.
    fn event_log_path(&self) -> Option<PathBuf> {
        None
    }

    /// Streams historical events `(after_seq, up_to_seq]` from disk when memory cache has evicted old seqs.
    async fn replay_persisted_events(
        &self,
        after_seq: u64,
        up_to_seq: Option<u64>,
    ) -> DaemonResult<Vec<(u64, EventEnvelope)>> {
        let Some(path) = self.event_log_path() else {
            return Ok(Vec::new());
        };
        crate::cold_replay::read_events_jsonl_range(&path, after_seq, up_to_seq).await
    }
}

/// Recorded follow-up submission in [`MockSessionBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedFollowUp {
    pub prompt: String,
    pub attachments: Vec<AttachmentRef>,
}

/// Recorded steering submission in [`MockSessionBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedSteer {
    pub target_agent: Option<String>,
    pub message: String,
}

/// Recorded rewind submission in [`MockSessionBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRewind {
    pub target_event_id: EventId,
    pub include_workspace: bool,
}

/// Recorded pause/resume invocation in [`MockSessionBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedPause {
    pub release_lock: bool,
}

struct MockState {
    status: SessionStatus,
    pending_hitl: HashMap<String, (PendingHitlItem, oneshot::Sender<HitlResolution>)>,
    follow_ups: Vec<RecordedFollowUp>,
    steers: Vec<RecordedSteer>,
    cancels: Vec<Option<String>>,
    rewinds: Vec<RecordedRewind>,
    pauses: Vec<RecordedPause>,
    resumes: usize,
    shutdown_called: bool,
}

/// Deterministic in-memory [`DaemonSessionBackend`] backed by [`InMemoryEventLog`] for testing and
/// standalone daemon smoke runs.
pub struct MockSessionBackend {
    session_id: SessionId,
    event_log: Arc<dyn EventLog>,
    log_path: Option<PathBuf>,
    notify_tx: mpsc::UnboundedSender<BackendNotification>,
    state: Mutex<MockState>,
}

impl MockSessionBackend {
    /// Creates a new mock backend and its paired notification receiver.
    pub fn new(
        session_id: SessionId,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>) {
        Self::from_log(session_id, Arc::new(InMemoryEventLog::new()), None)
    }

    /// Creates a mock backend backed by a real disk `JsonlTreeEventLog` at `log_path`.
    pub fn with_jsonl_log(
        session_id: SessionId,
        log_path: PathBuf,
    ) -> DaemonResult<(Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>)> {
        let log = JsonlTreeEventLog::open(&log_path)
            .map_err(|e| DaemonError::Backend(e.to_string()))?;
        Ok(Self::from_log(session_id, Arc::new(log), Some(log_path)))
    }

    fn from_log(
        session_id: SessionId,
        event_log: Arc<dyn EventLog>,
        log_path: Option<PathBuf>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>) {
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let backend = Arc::new(Self {
            session_id,
            event_log,
            log_path,
            notify_tx,
            state: Mutex::new(MockState {
                status: SessionStatus::Active,
                pending_hitl: HashMap::new(),
                follow_ups: Vec::new(),
                steers: Vec::new(),
                cancels: Vec::new(),
                rewinds: Vec::new(),
                pauses: Vec::new(),
                resumes: 0,
                shutdown_called: false,
            }),
        });
        (backend, notify_rx)
    }

    /// Appends an event (auto-linking `parent_id` to current head if unset) and notifies the host.
    pub async fn emit_event(&self, mut event: EventEnvelope) -> DaemonResult<EventId> {
        if event.parent_id.is_none() {
            event.parent_id = self
                .event_log
                .head()
                .await
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
        }
        let id = self
            .event_log
            .append(event.clone())
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))?;
        let _ = self.notify_tx.send(BackendNotification::Event(event));
        Ok(id)
    }

    /// Convenience helper that emits a `UserInput` event for `agent`.
    pub async fn emit_text_event(
        &self,
        agent: &str,
        content: impl Into<String>,
    ) -> DaemonResult<EventId> {
        let event = EventEnvelope::new(
            None,
            AgentId::from_string(agent),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: content.into(),
                metadata: Default::default(),
            },
        );
        self.emit_event(event).await
    }

    /// Convenience helper that emits a `BlackboardMutation` event symmetrically with `desktop-stdio`.
    pub async fn emit_blackboard_mutation(
        &self,
        agent: &str,
        op: BlackboardOp,
        key: impl Into<String>,
        layer: BlackboardLayer,
    ) -> DaemonResult<EventId> {
        let author = AgentId::from_string(agent);
        let event = EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::BlackboardMutation {
                op,
                key: key.into(),
                layer,
                author,
            },
        );
        self.emit_event(event).await
    }

    /// Registers a pending HITL request, notifies the host, and returns a oneshot receiver for the decision.
    pub async fn raise_hitl(&self, item: PendingHitlItem) -> oneshot::Receiver<HitlResolution> {
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.state.lock().await;
            guard
                .pending_hitl
                .insert(item.request_id.clone(), (item.clone(), tx));
        }
        let _ = self.notify_tx.send(BackendNotification::PendingHitl(item));
        rx
    }

    /// Emits an actionable alert notification to attached clients.
    pub fn emit_alert(
        &self,
        kind: impl Into<String>,
        message: impl Into<String>,
        options: Vec<String>,
    ) {
        let _ = self.notify_tx.send(BackendNotification::ActionableAlert {
            kind: kind.into(),
            message: message.into(),
            options,
        });
    }

    /// Updates session status and emits a `StatusChanged` notification.
    pub async fn set_status(&self, status: SessionStatus) {
        self.state.lock().await.status = status;
        let _ = self
            .notify_tx
            .send(BackendNotification::StatusChanged(status));
    }

    /// Returns recorded follow-up prompts.
    pub async fn recorded_follow_ups(&self) -> Vec<RecordedFollowUp> {
        self.state.lock().await.follow_ups.clone()
    }

    /// Returns recorded steering messages.
    pub async fn recorded_steers(&self) -> Vec<RecordedSteer> {
        self.state.lock().await.steers.clone()
    }

    /// Returns recorded turn cancellations.
    pub async fn recorded_cancels(&self) -> Vec<Option<String>> {
        self.state.lock().await.cancels.clone()
    }

    /// Returns recorded rewind commands.
    pub async fn recorded_rewinds(&self) -> Vec<RecordedRewind> {
        self.state.lock().await.rewinds.clone()
    }

    /// Returns recorded pause commands.
    pub async fn recorded_pauses(&self) -> Vec<RecordedPause> {
        self.state.lock().await.pauses.clone()
    }

    /// Returns count of recorded resume commands.
    pub async fn recorded_resumes(&self) -> usize {
        self.state.lock().await.resumes
    }

    /// Returns whether `shutdown()` was invoked on the backend.
    pub async fn was_shutdown_called(&self) -> bool {
        self.state.lock().await.shutdown_called
    }
}

#[async_trait]
impl DaemonSessionBackend for MockSessionBackend {
    fn session_id(&self) -> SessionId {
        self.session_id.clone()
    }

    async fn status(&self) -> SessionStatus {
        self.state.lock().await.status
    }

    async fn head_event_id(&self) -> Option<EventId> {
        self.event_log.head().await.ok().flatten()
    }

    async fn pending_hitl(&self) -> Vec<PendingHitlItem> {
        let guard = self.state.lock().await;
        let mut items: Vec<PendingHitlItem> = guard
            .pending_hitl
            .values()
            .map(|(item, _)| item.clone())
            .collect();
        items.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        items
    }

    async fn submit_follow_up(
        &self,
        prompt: String,
        attachments: Vec<AttachmentRef>,
    ) -> DaemonResult<()> {
        self.state.lock().await.follow_ups.push(RecordedFollowUp {
            prompt,
            attachments,
        });
        Ok(())
    }

    async fn submit_steer(
        &self,
        target_agent: Option<String>,
        message: String,
    ) -> DaemonResult<()> {
        self.state.lock().await.steers.push(RecordedSteer {
            target_agent,
            message,
        });
        Ok(())
    }

    async fn submit_hitl_decision(
        &self,
        request_id: String,
        approved: bool,
        user_input: Option<String>,
    ) -> DaemonResult<()> {
        let removed = self.state.lock().await.pending_hitl.remove(&request_id);
        let Some((_, tx)) = removed else {
            return Err(DaemonError::Backend(format!(
                "unknown or already resolved HITL request '{request_id}'"
            )));
        };
        let _ = tx.send(HitlResolution {
            approved,
            user_input,
        });
        Ok(())
    }

    async fn cancel_current_turn(&self, target_agent: Option<String>) -> DaemonResult<()> {
        self.state.lock().await.cancels.push(target_agent);
        Ok(())
    }

    async fn pause(&self, release_lock: bool) -> DaemonResult<()> {
        let mut guard = self.state.lock().await;
        guard.pauses.push(RecordedPause { release_lock });
        guard.status = SessionStatus::Paused;
        Ok(())
    }

    async fn resume(&self) -> DaemonResult<()> {
        let mut guard = self.state.lock().await;
        guard.resumes = guard.resumes.saturating_add(1);
        guard.status = SessionStatus::Active;
        Ok(())
    }

    async fn rewind(&self, target_event_id: EventId, include_workspace: bool) -> DaemonResult<()> {
        self.event_log
            .set_head(Some(target_event_id.clone()))
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))?;
        self.state.lock().await.rewinds.push(RecordedRewind {
            target_event_id,
            include_workspace,
        });
        Ok(())
    }

    async fn shutdown(&self) -> DaemonResult<()> {
        let mut guard = self.state.lock().await;
        guard.shutdown_called = true;
        guard.status = SessionStatus::Cancelled;
        Ok(())
    }

    fn event_log_path(&self) -> Option<PathBuf> {
        self.log_path.clone()
    }
}
