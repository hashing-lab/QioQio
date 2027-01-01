//! Translates Native model stream deltas and persisted runtime events into
//! member-scoped `LocalSessionOutput::RoomMemberStream` and `RoomMemberStatus` frames.

use std::collections::HashMap;
use std::sync::Arc;

use qioqio_core::{EventId, EventPayload, LlmStreamChunk, ModelStreamUpdate};
use qioqio_daemon::local_session::{LocalSessionOutput, RoomMemberState};
use serde_json::{Value, json};

use crate::policy::SecretRedactor;

use super::RoomShared;

const MAX_STREAM_TOOL_OUTPUT_BYTES: usize = 512 * 1024;

pub(super) fn encode_model_update(
    attempts: &mut HashMap<EventId, u64>,
    request_id: EventId,
    update: ModelStreamUpdate,
) -> Option<(Value, bool)> {
    let ModelStreamUpdate::Delta(chunk) = update else {
        *attempts.entry(request_id).or_insert(0) += 1;
        return None;
    };
    let req = request_id.as_str();
    let attempt = attempts.get(&request_id).copied().unwrap_or(0);
    match chunk {
        LlmStreamChunk::TextDelta(delta) => Some((
            json!({ "type": "text_delta", "request_id": req, "attempt": attempt, "delta": delta }),
            true,
        )),
        LlmStreamChunk::ReasoningDelta(delta) => Some((
            json!({ "type": "reasoning_delta", "request_id": req, "attempt": attempt, "delta": delta }),
            false,
        )),
        LlmStreamChunk::ToolCallDelta {
            index,
            call_id,
            name,
            ..
        } => Some((
            json!({
                "type": "tool_call_delta", "request_id": req, "attempt": attempt,
                "index": index, "call_id": call_id, "name": name
            }),
            false,
        )),
        LlmStreamChunk::Reset { .. } | LlmStreamChunk::Done(_) => None,
    }
}

pub(super) fn emit_observed_event_stream(
    shared: &Arc<RoomShared>,
    member_id: &str,
    handle: &str,
    turn_id: &str,
    payload: EventPayload,
    redactor: &SecretRedactor,
    last_state: &mut RoomMemberState,
) {
    match payload {
        EventPayload::ExternalAgentOutput {
            executor_id,
            stream,
            content,
            ..
        } => match stream.as_str() {
            "stdout" if !content.is_empty() => {
                if *last_state != RoomMemberState::Streaming {
                    *last_state = RoomMemberState::Streaming;
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                        member_id: member_id.to_owned(),
                        handle: handle.to_owned(),
                        state: RoomMemberState::Streaming,
                        active_tool: None,
                        turn_id: Some(turn_id.to_owned()),
                    });
                }
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "text_delta",
                        "request_id": executor_id,
                        "attempt": 0,
                        "delta": redactor.redact_str(&content),
                    }),
                });
            }
            "thought" if !content.is_empty() => {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "reasoning_delta",
                        "request_id": executor_id,
                        "attempt": 0,
                        "delta": redactor.redact_str(&content),
                    }),
                });
            }
            "plan" | "plan_update" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                        member_id: member_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        payload: json!({
                            "type": "plan_update",
                            "source": "acp",
                            "executor_id": executor_id,
                            "plan": redactor.redact_value(raw_val),
                        }),
                    });
                }
            }
            "subagent_progress" => {
                if let Ok(step) = content.parse::<usize>() {
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                        member_id: member_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        payload: json!({
                            "type": "subagent_progress",
                            "call_id": executor_id,
                            "step": step,
                        }),
                    });
                }
            }
            "subagent_settled" => {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "subagent_settled",
                        "call_id": executor_id,
                        "failed": content == "failed",
                    }),
                });
            }
            "capability" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                        member_id: member_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        payload: json!({
                            "type": "acp_capabilities",
                            "executor_id": executor_id,
                            "capabilities": redactor.redact_value(raw_val),
                        }),
                    });
                }
            }
            "usage" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                        member_id: member_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        payload: json!({
                            "type": "acp_usage",
                            "executor_id": executor_id,
                            "usage": redactor.redact_value(raw_val),
                        }),
                    });
                }
            }
            "available_commands" => {
                if let Ok(raw_val) = serde_json::from_str::<Value>(&content) {
                    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                        member_id: member_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        payload: json!({
                            "type": "acp_commands",
                            "executor_id": executor_id,
                            "commands": redactor.redact_value(raw_val),
                        }),
                    });
                }
            }
            _ => {}
        },
        EventPayload::ModelResponse { tool_calls, .. } => {
            for tc in tool_calls {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "tool_call_planned",
                        "call_id": tc.call_id.as_str(),
                        "name": tc.name,
                        "arguments": redactor.redact_value(tc.arguments),
                    }),
                });
            }
        }
        EventPayload::BlackboardMutation { key, op, .. } => {
            let _ = shared.output.emit(&LocalSessionOutput::LocalBlackboardMutation {
                key: redactor.redact_str(&key),
                kind: None,
                op,
            });
        }
        EventPayload::ToolCall {
            call_id,
            tool_name,
            arguments,
        } => {
            *last_state = RoomMemberState::RunningTools;
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id: member_id.to_owned(),
                handle: handle.to_owned(),
                state: RoomMemberState::RunningTools,
                active_tool: Some(tool_name.clone()),
                turn_id: Some(turn_id.to_owned()),
            });
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                member_id: member_id.to_owned(),
                turn_id: turn_id.to_owned(),
                payload: json!({
                    "type": "tool_call",
                    "call_id": call_id.as_str(),
                    "name": tool_name,
                    "arguments": redactor.redact_value(arguments),
                }),
            });
        }
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            duration_ms,
        } => {
            let redacted_out = redactor.redact_str(&output.content);
            let bounded = truncate_bytes(&redacted_out, MAX_STREAM_TOOL_OUTPUT_BYTES);
            let spill_path = output
                .offloaded_path
                .as_deref()
                .map(|p| redactor.redact_str(&p.to_string_lossy()));
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                member_id: member_id.to_owned(),
                turn_id: turn_id.to_owned(),
                payload: json!({
                    "type": "tool_result",
                    "call_id": call_id.as_str(),
                    "name": tool_name,
                    "is_error": output.is_error,
                    "duration_ms": duration_ms,
                    "output": bounded,
                    "spill_path": spill_path,
                }),
            });
            if !output.is_error
                && matches!(tool_name.as_str(), "update_plan" | "todo")
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
                && (tool_name == "update_plan"
                    || raw_val.get("replace_all").and_then(Value::as_bool) == Some(true))
            {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "plan_update",
                        "source": "native",
                        "plan": raw_val,
                    }),
                });
            }
            if !output.is_error
                && tool_name == "live_view"
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
            {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "live_view_update",
                        "payload": raw_val,
                    }),
                });
            }
            if !output.is_error
                && tool_name == "schedule"
                && let Ok(raw_val) = serde_json::from_str::<Value>(&redacted_out)
            {
                let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStream {
                    member_id: member_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    payload: json!({
                        "type": "schedule_update",
                        "payload": raw_val,
                    }),
                });
            }
            *last_state = RoomMemberState::Thinking;
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id: member_id.to_owned(),
                handle: handle.to_owned(),
                state: RoomMemberState::Thinking,
                active_tool: None,
                turn_id: Some(turn_id.to_owned()),
            });
        }
        EventPayload::SteeringInject { .. } => {
            *last_state = RoomMemberState::Thinking;
            let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
                member_id: member_id.to_owned(),
                handle: handle.to_owned(),
                state: RoomMemberState::Thinking,
                active_tool: None,
                turn_id: Some(turn_id.to_owned()),
            });
        }
        _ => {}
    }
}

fn truncate_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = raw.len().saturating_sub(end);
    format!("{}\n… ({omitted} bytes omitted)", &raw[..end])
}
