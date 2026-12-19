use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::error::{CoreError, CoreResult};
use crate::event::{EventEnvelope, EventLog};
use crate::model::ModelStreamUpdate;
use crate::types::{BudgetLimits, BudgetUsage, EventId, SessionId, TaskId, TokenUsage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpTask {
    pub id: TaskId,
    pub prompt: String,
    pub assigned_role: Option<String>,
    pub priority: i32,
    pub metadata: BTreeMap<String, Value>,
}

impl FollowUpTask {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            id: TaskId::new(),
            prompt: prompt.into(),
            assigned_role: None,
            priority: 0,
            metadata: BTreeMap::new(),
        }
    }
}

fn default_steering_preempt() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringMessage {
    pub id: TaskId,
    pub content: String,
    pub source: String,
    pub timestamp: DateTime<Utc>,
    /// When `true` (default), arriving mid-turn preempts remaining tool waves so
    /// the model immediately re-plans. When `false`, remaining tool waves in the
    /// current turn execute to completion and this message is delivered right
    /// afterward before the next model turn.
    #[serde(default = "default_steering_preempt")]
    pub preempt: bool,
}

impl SteeringMessage {
    pub fn new(content: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            id: TaskId::new(),
            content: content.into(),
            source: source.into(),
            timestamp: Utc::now(),
            preempt: true,
        }
    }

    pub fn non_preemptive(content: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            id: TaskId::new(),
            content: content.into(),
            source: source.into(),
            timestamp: Utc::now(),
            preempt: false,
        }
    }
}

#[async_trait]
pub trait SessionState: Send + Sync {
    fn session_id(&self) -> &SessionId;
    fn event_log(&self) -> Arc<dyn EventLog>;
    /// Optional transient observer for native model streaming.
    fn observe_model_stream(&self, _request_id: &EventId, _update: ModelStreamUpdate) {}
    async fn status(&self) -> SessionStatus;
    async fn set_status(&self, status: SessionStatus) -> CoreResult<()>;
    async fn head_event(&self) -> CoreResult<Option<EventId>>;
    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId>;
    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()>;
    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()>;
    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>>;
    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()>;
    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>>;
    async fn budget_limits(&self) -> BudgetLimits;
    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()>;
    async fn budget_usage(&self) -> BudgetUsage;
    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()>;
    async fn increment_step(&self) -> CoreResult<usize>;
    async fn pinned_constraints(&self) -> Vec<String>;
    async fn pin_constraint(&self, rule: String) -> CoreResult<()>;
}

pub struct DefaultSessionState {
    session_id: SessionId,
    event_log: Arc<dyn EventLog>,
    started_at: Instant,
    event_mutex: Mutex<()>,
    inner: Mutex<SessionInner>,
}

struct SessionInner {
    status: SessionStatus,
    followups: VecDeque<FollowUpTask>,
    steering: VecDeque<SteeringMessage>,
    budget_limits: BudgetLimits,
    steps: usize,
    total_tokens: u64,
    pinned_constraints: Vec<String>,
}

impl DefaultSessionState {
    pub fn new(
        session_id: SessionId,
        event_log: Arc<dyn EventLog>,
        budget_limits: BudgetLimits,
        pinned_constraints: Vec<String>,
    ) -> Self {
        let mut deduped = Vec::new();
        for rule in pinned_constraints {
            if !rule.is_empty() && !deduped.contains(&rule) {
                deduped.push(rule);
            }
        }
        Self {
            session_id,
            event_log,
            started_at: Instant::now(),
            event_mutex: Mutex::new(()),
            inner: Mutex::new(SessionInner {
                status: SessionStatus::Active,
                followups: VecDeque::new(),
                steering: VecDeque::new(),
                budget_limits,
                steps: 0,
                total_tokens: 0,
                pinned_constraints: deduped,
            }),
        }
    }
}

#[async_trait]
impl SessionState for DefaultSessionState {
    fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        Arc::clone(&self.event_log)
    }

    async fn status(&self) -> SessionStatus {
        self.inner.lock().await.status
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.lock().await.status = status;
        Ok(())
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.event_log.head().await
    }

    async fn append_event(&self, mut event: EventEnvelope) -> CoreResult<EventId> {
        let _guard = self.event_mutex.lock().await;
        if event.parent_id.is_none() {
            event.parent_id = self.event_log.head().await?;
        }
        self.event_log.append(event).await
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        let _guard = self.event_mutex.lock().await;
        let exists = self.event_log.get(event_id).await?;
        if exists.is_none() {
            return Err(CoreError::NotFound(format!(
                "cannot rollback to missing event '{}'",
                event_id
            )));
        }
        self.event_log.set_head(Some(event_id.clone())).await?;
        let mut inner = self.inner.lock().await;
        inner.steering.clear();
        if matches!(
            inner.status,
            SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
        ) {
            inner.status = SessionStatus::Active;
        }
        Ok(())
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.lock().await.followups.push_back(task);
        Ok(())
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        let mut inner = self.inner.lock().await;
        if inner.followups.is_empty() {
            return Ok(None);
        }
        let max_prio = inner
            .followups
            .iter()
            .map(|t| t.priority)
            .max()
            .unwrap_or(0);
        let idx = inner
            .followups
            .iter()
            .position(|t| t.priority == max_prio)
            .unwrap_or(0);
        Ok(inner.followups.remove(idx))
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.lock().await.steering.push_back(msg);
        Ok(())
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        let mut inner = self.inner.lock().await;
        Ok(inner.steering.drain(..).collect())
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.lock().await.budget_limits
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.lock().await.budget_limits = limits;
        Ok(())
    }

    async fn budget_usage(&self) -> BudgetUsage {
        let inner = self.inner.lock().await;
        BudgetUsage {
            steps: inner.steps,
            total_tokens: inner.total_tokens,
            elapsed_secs: self.started_at.elapsed().as_secs(),
        }
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        let mut inner = self.inner.lock().await;
        inner.total_tokens = inner
            .total_tokens
            .saturating_add(usage.effective_budget_tokens());
        Ok(())
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        let mut inner = self.inner.lock().await;
        inner.steps = inner.steps.saturating_add(1);
        Ok(inner.steps)
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.lock().await.pinned_constraints.clone()
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        if rule.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.lock().await;
        if !inner.pinned_constraints.contains(&rule) {
            inner.pinned_constraints.push(rule);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{EventPayload, InMemoryEventLog, JsonlTreeEventLog};
    use crate::types::{AgentId, ExecutorKind};
    use std::path::PathBuf;
    use uuid::Uuid;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn user_event(msg: &str) -> EventEnvelope {
        EventEnvelope::new(
            None,
            AgentId::from_string("agent-1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: msg.to_owned(),
                metadata: BTreeMap::new(),
            },
        )
    }

    #[tokio::test]
    async fn tree_rollback_preserves_immutable_history_and_forks_clean_branch() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec!["never read .env".to_owned(), "never read .env".to_owned()],
        );
        assert_eq!(session.pinned_constraints().await, vec!["never read .env"]);

        let e1 = session.append_event(user_event("e1")).await.unwrap();
        let e2 = session.append_event(user_event("e2")).await.unwrap();
        let e3 = session.append_event(user_event("e3")).await.unwrap();

        session.rollback_to(&e1).await.unwrap();
        assert_eq!(session.head_event().await.unwrap(), Some(e1.clone()));

        let e4 = session.append_event(user_event("e4")).await.unwrap();
        let ev4 = log.get(&e4).await.unwrap().unwrap();
        assert_eq!(ev4.parent_id, Some(e1.clone()));

        let lin4: Vec<EventId> = log
            .lineage(&e4)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin4, vec![e1.clone(), e4]);

        let lin3: Vec<EventId> = log
            .lineage(&e3)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin3, vec![e1, e2, e3]);
        assert_eq!(log.all_events().await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn tree_rollback_clears_stale_steering_and_rejects_unknown_id() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        );
        let e1 = session.append_event(user_event("e1")).await.unwrap();
        session.set_status(SessionStatus::Completed).await.unwrap();
        session
            .push_steering(SteeringMessage::new("stale steer", "user"))
            .await
            .unwrap();

        let err = session.rollback_to(&EventId::new()).await.unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)));
        assert_eq!(session.head_event().await.unwrap(), Some(e1.clone()));

        session.rollback_to(&e1).await.unwrap();
        assert!(session.drain_steering().await.unwrap().is_empty());
        assert_eq!(session.status().await, SessionStatus::Active);
    }

    #[tokio::test]
    async fn jsonl_tree_event_log_persists_head_across_reopen() {
        let dir = TempDirGuard::new("qioqio-session-jsonl");
        let path = dir.path.join("events.jsonl");

        let (e1, e2) = {
            let log = Arc::new(JsonlTreeEventLog::open(&path).unwrap());
            let session = DefaultSessionState::new(
                SessionId::new(),
                log,
                BudgetLimits::default(),
                Vec::new(),
            );
            let e1 = session.append_event(user_event("e1")).await.unwrap();
            let e2 = session.append_event(user_event("e2")).await.unwrap();
            session.rollback_to(&e1).await.unwrap();
            (e1, e2)
        };

        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.head().await.unwrap(), Some(e1.clone()));
        let lin2: Vec<EventId> = reopened
            .lineage(&e2)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin2, vec![e1, e2]);
    }

    #[tokio::test]
    async fn followup_priority_fifo_and_pin_constraint_append_only() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            vec!["r1".to_owned()],
        );
        session.pin_constraint(String::new()).await.unwrap();
        session.pin_constraint("r1".to_owned()).await.unwrap();
        session.pin_constraint("r2".to_owned()).await.unwrap();
        assert_eq!(session.pinned_constraints().await, vec!["r1", "r2"]);

        let mut f_low = FollowUpTask::new("low");
        f_low.priority = 1;
        let mut f_high_1 = FollowUpTask::new("high-1");
        f_high_1.priority = 10;
        let mut f_high_2 = FollowUpTask::new("high-2");
        f_high_2.priority = 10;

        session.enqueue_followup(f_low).await.unwrap();
        session.enqueue_followup(f_high_1).await.unwrap();
        session.enqueue_followup(f_high_2).await.unwrap();

        assert_eq!(session.pop_followup().await.unwrap().unwrap().prompt, "high-1");
        assert_eq!(session.pop_followup().await.unwrap().unwrap().prompt, "high-2");
        assert_eq!(session.pop_followup().await.unwrap().unwrap().prompt, "low");
        assert!(session.pop_followup().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn tree_rollback_reactivates_cancelled_and_failed_sessions() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        );
        let e1 = session.append_event(user_event("e1")).await.unwrap();

        session.set_status(SessionStatus::Cancelled).await.unwrap();
        session.rollback_to(&e1).await.unwrap();
        assert_eq!(session.status().await, SessionStatus::Active);

        session.set_status(SessionStatus::Failed).await.unwrap();
        session.rollback_to(&e1).await.unwrap();
        assert_eq!(session.status().await, SessionStatus::Active);
    }

    #[tokio::test]
    async fn record_usage_discounts_cached_tokens_for_budget_accounting() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        );
        session
            .record_usage(&TokenUsage {
                input_tokens: 500_000,
                output_tokens: 4_000,
                cached_tokens: 480_000,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            })
            .await
            .unwrap();
        // uncached (20_000) + cached/10 (48_000) + output (4_000) = 72_000
        assert_eq!(session.budget_usage().await.total_tokens, 72_000);

        // Zero-cache usage remains 1:1 with raw total_tokens.
        session
            .record_usage(&TokenUsage {
                input_tokens: 10_000,
                output_tokens: 1_000,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            })
            .await
            .unwrap();
        assert_eq!(session.budget_usage().await.total_tokens, 83_000);
    }
}
