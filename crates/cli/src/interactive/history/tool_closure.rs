use std::collections::HashSet;

use qioqio_core::{CoreResult, EventEnvelope, EventId, EventPayload, SessionState, ToolOutput};

pub(super) const CANCELLED_TOOL: &str = "[Cancelled by user]";

/// Closes the model's last tool batch per agent after execution has stopped. A
/// response declares the entire batch, including calls the dispatcher never reached.
pub(crate) async fn close_interrupted_tools(
    session: &dyn SessionState,
    before_turn: Option<&EventId>,
    cancelled: bool,
) -> CoreResult<()> {
    let Some(head) = session.head_event().await? else {
        return Ok(());
    };
    let lineage = session.event_log().lineage(&head).await?;
    let mut closed = HashSet::new();
    let mut agents = HashSet::new();
    let mut pending = Vec::new();
    for event in lineage.iter().rev() {
        if Some(&event.id) == before_turn {
            break;
        }
        match &event.payload {
            EventPayload::ToolResult {
                call_id, output, ..
            } if output.metadata.get("after_model_rejected") != Some(&true.into()) => {
                closed.insert((&event.agent_id, call_id));
            }
            EventPayload::ModelResponse { tool_calls, .. } if agents.insert(&event.agent_id) => {
                for call in tool_calls {
                    if !closed.contains(&(&event.agent_id, &call.call_id)) {
                        pending.push((event, call));
                    }
                }
            }
            _ => {}
        }
    }
    let message = if cancelled {
        CANCELLED_TOOL
    } else {
        "[Turn interrupted before tool completion]"
    };
    for (event, call) in pending {
        let output = ToolOutput::err(message).with_metadata("cancelled", cancelled.into());
        session
            .append_event(EventEnvelope::new(
                None,
                event.agent_id.clone(),
                event.executor_kind.clone(),
                EventPayload::ToolResult {
                    call_id: call.call_id.clone(),
                    tool_name: call.name.clone(),
                    output,
                    duration_ms: 0,
                },
            ))
            .await?;
    }
    Ok(())
}
