//! Deterministic guidance for the agent loop when the output ceiling cut a response short.
//!
//! A tool call that was cut off mid-JSON is never executed. Its arguments are replaced by a
//! rejection placeholder so the tool layer fails closed, and the assistant text carries a
//! structured hint telling the model to split the work into smaller calls.

use qioqio_core::{FinishReason, LlmResponse, TokenUsage, ToolCallId, ToolCallSpec};
use serde_json::json;

use super::{CeilingPlan, TruncatedCall};

/// Argument object left in place of a tool call that was cut off by the output ceiling.
pub const TRUNCATED_TOOL_ARG_KEY: &str = "__qioqio_output_truncated";

/// Deterministic guidance for the agent loop when tool calls were cut off.
pub fn truncated_hint(sent: Option<u32>, tools: &[String], raised_to: Option<u32>) -> String {
    let mut out = String::from("[output_ceiling:truncated]\n");
    out.push_str(&format!(
        "output_limit_tokens={}\n",
        sent.map_or_else(|| "server_default".to_owned(), |n| n.to_string())
    ));
    out.push_str(&format!("tools={}\n", tools.join(",")));
    if let Some(raised) = raised_to {
        out.push_str(&format!("raised_to={raised}\n"));
    }
    out.push_str(
        "The tool call(s) in this response were cut off by the model's per-response output \
         limit and were NOT executed (their arguments were replaced by a rejection \
         placeholder). Do not resend the same payload. Split the work into several smaller \
         calls - one file or one hunk per patch/edit/write - then continue.",
    );
    out
}

fn placeholder_call(index: usize, call: &TruncatedCall) -> ToolCallSpec {
    let call_id = if call.call_id.is_empty() {
        static TRUNCATED_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let seq = TRUNCATED_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("truncated-{seq}-{index}")
    } else {
        call.call_id.clone()
    };
    ToolCallSpec {
        call_id: ToolCallId::from(call_id.as_str()),
        name: call.name.clone(),
        arguments: json!({ TRUNCATED_TOOL_ARG_KEY: true }),
        opaque_state: None,
    }
}

/// Response handed to the agent loop when the server's body could not even be parsed
/// because a tool call was cut off.
pub(super) fn hint_response(
    plan: &CeilingPlan,
    calls: &[TruncatedCall],
    usage: (u64, u64),
    raised_to: Option<u32>,
) -> LlmResponse {
    LlmResponse {
        model: plan.model.clone(),
        content: truncated_hint(plan.max_tokens, &tool_names(calls), raised_to),
        reasoning_content: None,
        tool_calls: calls
            .iter()
            .enumerate()
            .map(|(index, call)| placeholder_call(index, call))
            .collect(),
        usage: TokenUsage {
            input_tokens: usage.0,
            output_tokens: usage.1,
            ..TokenUsage::default()
        },
        finish_reason: FinishReason::Length,
        opaque_state: None,
    }
}

fn tool_names(calls: &[TruncatedCall]) -> Vec<String> {
    calls.iter().map(|c| c.name.clone()).collect()
}

/// Rewrites a parseable `Length` response so no truncated call reaches a tool.
pub(super) fn replace_truncated_calls(
    plan: &CeilingPlan,
    resp: &mut LlmResponse,
    raised_to: Option<u32>,
) {
    let names = tool_names(
        &resp
            .tool_calls
            .iter()
            .map(|c| TruncatedCall {
                call_id: c.call_id.as_str().to_owned(),
                name: c.name.clone(),
            })
            .collect::<Vec<_>>(),
    );
    for (index, call) in resp.tool_calls.iter_mut().enumerate() {
        call.arguments = json!({ TRUNCATED_TOOL_ARG_KEY: true });
        if call.call_id.as_str().is_empty() {
            call.call_id = ToolCallId::from(format!("truncated-{index}").as_str());
        }
    }
    resp.content = truncated_hint(plan.max_tokens, &names, raised_to);
}
