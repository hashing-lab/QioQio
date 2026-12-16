//! Zero-MCP ACP subagent -> leader communication bridge.
//!
//! Parses streaming `[[TO_LEADER]]` / `[[TO_LEADER:<kind>]]` stdout lines emitted by ACP
//! subagents and forwards them into [`SubagentCommHub::send_to_leader`] without relying on MCP.

use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    BudgetLimits, BudgetUsage, CoreResult, EventEnvelope, EventId, EventLog, EventPayload,
    FollowUpTask, ModelStreamUpdate, SessionId, SessionState, SessionStatus, SteeringMessage,
    TokenUsage,
};

use super::comm::{SubagentCommHub, SubagentMessageKind};

pub const ACP_TO_LEADER_MARKER: &str = "[[TO_LEADER";

/// Parses an optional `[[TO_LEADER]] <msg>` or `[[TO_LEADER:<kind>]] <msg>` streaming directive
/// emitted by an ACP subagent without requiring MCP.
pub fn parse_acp_to_leader_line(line: &str) -> Option<(SubagentMessageKind, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(ACP_TO_LEADER_MARKER)?;
    let close_idx = rest.find("]]")?;
    let header = &rest[..close_idx];
    let body = rest[close_idx + 2..].trim();
    if body.is_empty() {
        return None;
    }
    let kind = if let Some(kind_raw) = header.strip_prefix(':') {
        SubagentMessageKind::parse(kind_raw)
    } else if header.is_empty() {
        SubagentMessageKind::Progress
    } else {
        return None;
    };
    Some((kind, body.to_owned()))
}

/// Session wrapper for ACP subagents that extracts streaming `[[TO_LEADER]]` lines into
/// [`SubagentCommHub::send_to_leader`] without relying on MCP.
pub struct AcpSubagentSessionBridge {
    inner: Arc<dyn SessionState>,
    comm_hub: Arc<SubagentCommHub>,
    subagent_id: String,
    role: String,
    line_buf: StdMutex<String>,
}

impl AcpSubagentSessionBridge {
    pub fn new(
        inner: Arc<dyn SessionState>,
        comm_hub: Arc<SubagentCommHub>,
        subagent_id: String,
        role: String,
    ) -> Self {
        Self {
            inner,
            comm_hub,
            subagent_id,
            role,
            line_buf: StdMutex::new(String::new()),
        }
    }

    fn drain_complete_lines(&self, chunk: &str, flush_remainder: bool) -> Vec<String> {
        let Ok(mut buf) = self.line_buf.lock() else {
            return Vec::new();
        };
        buf.push_str(chunk);
        let mut lines = Vec::new();
        while let Some(pos) = buf.find('\n') {
            let line = buf.drain(..=pos).collect::<String>();
            lines.push(line);
        }
        if flush_remainder && !buf.is_empty() {
            lines.push(std::mem::take(&mut *buf));
        }
        lines
    }
}

#[async_trait]
impl SessionState for AcpSubagentSessionBridge {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        self.inner.observe_model_stream(request_id, update);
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

    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
        if let EventPayload::ToolCall { ref tool_name, .. } = event.payload {
            self.comm_hub
                .record_tool_activity(&self.subagent_id, tool_name, None);
        }
        if self.comm_hub.is_subagent_to_leader_enabled()
            && let EventPayload::ExternalAgentOutput {
                ref stream,
                ref content,
                is_final,
                ..
            } = event.payload
            && stream == "stdout"
        {
            let lines = self.drain_complete_lines(content, is_final);
            for line in lines {
                if let Some((kind, body)) = parse_acp_to_leader_line(&line) {
                    let _ = self
                        .comm_hub
                        .send_to_leader(&self.subagent_id, &self.role, kind, &body)
                        .await;
                }
            }
        }
        self.inner.append_event(event).await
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
