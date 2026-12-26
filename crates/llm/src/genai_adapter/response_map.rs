use genai::chat::{ChatResponse, MessageContent, StopReason, StreamEnd, ToolCall, Usage};
use serde_json::{Value, json};
use tracing::warn;

use qioqio_core::{FinishReason, LlmResponse, TokenUsage, ToolCallSpec};

use super::OPAQUE_STATE_VERSION;
use super::request_map::decode_wire_tool_name;

fn map_usage(usage: &Usage) -> TokenUsage {
    let to_u64 = |v: Option<i32>| -> u64 { v.and_then(|n| u64::try_from(n).ok()).unwrap_or(0) };
    TokenUsage {
        input_tokens: to_u64(usage.prompt_tokens),
        output_tokens: to_u64(usage.completion_tokens),
        cached_tokens: to_u64(
            usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens),
        ),
        cache_creation_tokens: to_u64(
            usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cache_creation_tokens),
        ),
        reasoning_tokens: to_u64(
            usage
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens),
        ),
    }
}

fn is_structured_refusal_stop_reason(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "refusal"
            | "content_filter"
            | "content-filter"
            | "safety"
            | "prohibited_content"
            | "recitation"
            | "blocklist"
            | "spii"
            | "sensitive"
    )
}

fn map_stop_reason(stop_reason: Option<StopReason>, has_tool_calls: bool) -> FinishReason {
    match stop_reason {
        Some(StopReason::Completed(_)) => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        Some(StopReason::ToolCall(_)) => FinishReason::ToolCalls,
        Some(StopReason::MaxTokens(_)) => FinishReason::Length,
        Some(StopReason::ContentFilter(_)) => FinishReason::ContentFilter,
        Some(StopReason::StopSequence(s)) => FinishReason::Other(format!("stop_sequence:{s}")),
        Some(StopReason::Other(s)) if is_structured_refusal_stop_reason(&s) => {
            FinishReason::ContentFilter
        }
        Some(StopReason::Other(s)) => FinishReason::Other(s),
        None => {
            if has_tool_calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
    }
}

fn map_tool_call_out(tc: &ToolCall) -> ToolCallSpec {
    let opaque_state = tc
        .thought_signatures
        .as_ref()
        .filter(|sigs| !sigs.is_empty())
        .map(|sigs| json!({ "thought_signatures": sigs }));
    ToolCallSpec {
        call_id: tc.call_id.clone().into(),
        name: decode_wire_tool_name(&tc.fn_name),
        arguments: tc.fn_arguments.clone(),
        opaque_state,
    }
}

fn build_opaque_state(content: &MessageContent, response_id: Option<&str>) -> Option<Value> {
    let has_continuation_parts =
        content.contains_thought_signature() || content.contains_custom();
    if !has_continuation_parts && response_id.is_none() {
        return None;
    }
    match serde_json::to_value(content.parts()) {
        Ok(parts_val) => Some(json!({
            "genai_v": OPAQUE_STATE_VERSION,
            "parts": parts_val,
            "response_id": response_id,
        })),
        Err(err) => {
            warn!("failed to serialize genai content parts into opaque_state: {err}");
            response_id.map(|id| json!({ "response_id": id }))
        }
    }
}

pub(super) fn from_genai_response(resp: ChatResponse, requested_model: &str) -> LlmResponse {
    let content = resp.content.joined_texts().unwrap_or_default();
    let reasoning_content = resp
        .reasoning_content
        .clone()
        .or_else(|| resp.content.joined_reasoning_content());
    let tool_calls: Vec<ToolCallSpec> = resp
        .content
        .tool_calls()
        .into_iter()
        .map(map_tool_call_out)
        .collect();
    let finish_reason = map_stop_reason(resp.stop_reason, !tool_calls.is_empty());
    let opaque_state = build_opaque_state(&resp.content, resp.response_id.as_deref());
    let provider_model = resp.provider_model_iden.model_name.to_string();
    let model = if provider_model.is_empty() {
        requested_model.to_owned()
    } else {
        provider_model
    };

    LlmResponse {
        model,
        content,
        reasoning_content,
        tool_calls,
        usage: map_usage(&resp.usage),
        finish_reason,
        opaque_state,
    }
}

pub(super) fn from_stream_end(end: StreamEnd, resolved_model: &str) -> LlmResponse {
    let content = end
        .captured_content
        .as_ref()
        .and_then(MessageContent::joined_texts)
        .unwrap_or_default();
    let reasoning_content = end.captured_reasoning_content.clone().or_else(|| {
        end.captured_content
            .as_ref()
            .and_then(MessageContent::joined_reasoning_content)
    });
    let tool_calls: Vec<ToolCallSpec> = end
        .captured_content
        .as_ref()
        .map(|c| c.tool_calls().into_iter().map(map_tool_call_out).collect())
        .unwrap_or_default();
    let finish_reason = map_stop_reason(end.captured_stop_reason, !tool_calls.is_empty());
    let opaque_state = end
        .captured_content
        .as_ref()
        .and_then(|c| build_opaque_state(c, end.captured_response_id.as_deref()))
        .or_else(|| {
            end.captured_response_id
                .as_ref()
                .map(|id| json!({ "response_id": id }))
        });
    let usage = end
        .captured_usage
        .as_ref()
        .map(map_usage)
        .unwrap_or_default();

    LlmResponse {
        model: resolved_model.to_owned(),
        content,
        reasoning_content,
        tool_calls,
        usage,
        finish_reason,
        opaque_state,
    }
}
