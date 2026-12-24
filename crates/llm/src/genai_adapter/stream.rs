use genai::chat::{ChatStreamEvent, ToolCall};
use serde_json::Value;

use qioqio_core::{CoreResult, LlmStreamChunk};

use super::request_map::decode_wire_tool_name;

#[derive(Default)]
pub(super) struct ToolCallTrack {
    call_id: String,
    emitted_len: usize,
    object_emitted: bool,
}

fn extract_incremental_delta(
    tracks: &mut Vec<ToolCallTrack>,
    tc: &ToolCall,
) -> (usize, Option<String>, Option<String>, String) {
    let slot_idx = if !tc.call_id.is_empty() {
        if let Some(pos) = tracks.iter().position(|t| t.call_id == tc.call_id) {
            pos
        } else {
            tracks.push(ToolCallTrack {
                call_id: tc.call_id.clone(),
                emitted_len: 0,
                object_emitted: false,
            });
            tracks.len() - 1
        }
    } else if tracks.is_empty() {
        tracks.push(ToolCallTrack::default());
        0
    } else {
        tracks.len() - 1
    };

    let track = &mut tracks[slot_idx];
    let arguments_delta = match &tc.fn_arguments {
        Value::String(acc) => {
            if acc.len() >= track.emitted_len && acc.is_char_boundary(track.emitted_len) {
                let delta = acc[track.emitted_len..].to_owned();
                track.emitted_len = acc.len();
                delta
            } else {
                track.emitted_len = acc.len();
                acc.clone()
            }
        }
        Value::Null => String::new(),
        other => {
            if track.object_emitted {
                String::new()
            } else {
                track.object_emitted = true;
                qioqio_core::canonical_json_string(other)
            }
        }
    };

    let call_id = (!tc.call_id.is_empty()).then(|| tc.call_id.clone());
    let name = (!tc.fn_name.is_empty()).then(|| decode_wire_tool_name(&tc.fn_name));
    (slot_idx, call_id, name, arguments_delta)
}

/// Whether the forwarding loop should keep reading the provider stream.
///
/// `ChatStreamEvent::End` is deliberately not handled here: the final response has to pass
/// through the output-ceiling observer before it is handed out, so the caller owns it.
#[derive(PartialEq, Eq)]
pub(super) enum EventAction {
    Continue,
    Finish,
}

pub(super) async fn process_stream_event(
    event: ChatStreamEvent,
    tracks: &mut Vec<ToolCallTrack>,
    tx: &tokio::sync::mpsc::Sender<CoreResult<LlmStreamChunk>>,
) -> EventAction {
    match event {
        ChatStreamEvent::Start
        | ChatStreamEvent::Heartbeat
        | ChatStreamEvent::ThoughtSignatureChunk(_) => EventAction::Continue,
        ChatStreamEvent::Chunk(chunk) => {
            if !chunk.content.is_empty()
                && tx
                    .send(Ok(LlmStreamChunk::TextDelta(chunk.content)))
                    .await
                    .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        ChatStreamEvent::ReasoningChunk(chunk) => {
            if !chunk.content.is_empty()
                && tx
                    .send(Ok(LlmStreamChunk::ReasoningDelta(chunk.content)))
                    .await
                    .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        ChatStreamEvent::ToolCallChunk(chunk) => {
            let (index, call_id, name, arguments_delta) =
                extract_incremental_delta(tracks, &chunk.tool_call);
            if tx
                .send(Ok(LlmStreamChunk::ToolCallDelta {
                    index,
                    call_id,
                    name,
                    arguments_delta,
                }))
                .await
                .is_err()
            {
                return EventAction::Finish;
            }
            EventAction::Continue
        }
        // The caller resolves `End` itself so the final response can be observed first.
        ChatStreamEvent::End(_) => EventAction::Finish,
    }
}
