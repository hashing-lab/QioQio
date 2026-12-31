use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, EventEnvelope, EventPayload, ExecutorKind, HookStage,
    SequentialToolDispatcher, SessionState, ToolCallSpec, ToolContext, ToolDispatcher, ToolOutput,
    ToolResult, ToolRunner,
};

/// Wraps a `ToolDispatcher` for subagent and frontier-worker engines so any tool-call
/// `SafetyViolation` or `HookBlocked` is persisted as a `HookDecision` event and converted into a
/// soft `ToolOutput::err` (`policy_blocked: true`) instead of killing the worker turn.
/// `CoreError::Cancelled` and `CoreError::BudgetExceeded` still propagate as fatal controls.
pub(crate) struct SoftPolicyToolDispatcher {
    inner: Arc<dyn ToolDispatcher>,
    session: Arc<dyn SessionState>,
}

impl SoftPolicyToolDispatcher {
    pub(crate) fn new(session: Arc<dyn SessionState>) -> Self {
        Self {
            inner: Arc::new(SequentialToolDispatcher),
            session,
        }
    }
}

struct SoftPolicyRunner<'a> {
    inner: &'a dyn ToolRunner,
    session: &'a dyn SessionState,
}

#[async_trait]
impl ToolRunner for SoftPolicyRunner<'_> {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        self.inner.is_concurrency_safe(tool_name)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        match self.inner.run_tool(call, ctx).await {
            Ok(out) => Ok(out),
            Err(CoreError::SafetyViolation(reason)) => {
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage: HookStage::WrapToolCall,
                            plugin_id: "m10_safety_guard".to_owned(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                Ok(ToolOutput::err(reason)
                    .with_metadata("policy_blocked", serde_json::json!(true)))
            }
            Err(CoreError::HookBlocked {
                stage,
                plugin_id,
                reason,
            }) => {
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage,
                            plugin_id: plugin_id.clone(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                Ok(ToolOutput::err(reason)
                    .with_metadata("policy_blocked", serde_json::json!(true))
                    .with_metadata("plugin_id", serde_json::json!(plugin_id)))
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl ToolDispatcher for SoftPolicyToolDispatcher {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let wrapped = SoftPolicyRunner {
            inner: runner,
            session: self.session.as_ref(),
        };
        self.inner.dispatch_batch(calls, ctx, &wrapped).await
    }
}
