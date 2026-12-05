use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    BudgetLimits, BudgetUsage, CoreResult, EventEnvelope, EventId, EventLog, FollowUpTask,
    ModelStreamUpdate, SessionId, SessionState, SessionStatus, SteeringMessage, TokenUsage,
};
use tokio::sync::mpsc;

pub(super) enum SessionObservation {
    Persisted(EventEnvelope),
    ModelStream {
        request_id: EventId,
        update: ModelStreamUpdate,
    },
}

/// Forwards the authoritative envelopes and transient deltas over the same channel
/// so a fast stream's final response cannot overtake its preview in the controller.
pub(super) struct ObservedSession {
    inner: Arc<dyn SessionState>,
    observer: mpsc::UnboundedSender<SessionObservation>,
}

impl ObservedSession {
    pub(super) fn new(
        inner: Arc<dyn SessionState>,
        observer: mpsc::UnboundedSender<SessionObservation>,
    ) -> Self {
        Self { inner, observer }
    }
}

#[async_trait]
impl SessionState for ObservedSession {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        let _ = self.observer.send(SessionObservation::ModelStream {
            request_id: request_id.clone(),
            update,
        });
    }

    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
        let id = self.inner.append_event(event).await?;
        if let Ok(Some(event)) = self.inner.event_log().get(&id).await {
            let _ = self.observer.send(SessionObservation::Persisted(event));
        }
        Ok(id)
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        self.inner.rollback_to(event_id).await
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.push_steering(msg).await
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        self.inner.drain_steering().await
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.budget_limits().await
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.set_budget_limits(limits).await
    }

    async fn budget_usage(&self) -> BudgetUsage {
        self.inner.budget_usage().await
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        self.inner.record_usage(usage).await
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        self.inner.increment_step().await
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.pinned_constraints().await
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        self.inner.pin_constraint(rule).await
    }
}
