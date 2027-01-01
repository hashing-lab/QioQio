//! Stream handshake and forwarding for [`GenaiLlmProvider`].
//!
//! The handshake is where HTTP rejections surface for `stream()`: by opening the provider
//! stream and advancing to its first real event inside the retry loop, the output-ceiling
//! manager can probe and re-open the stream on the same node before anything is handed to
//! the caller. The final `End` event is likewise routed through the observer first.

use std::sync::atomic::Ordering;

use futures::StreamExt;
use genai::chat::{ChatStream, ChatStreamEvent};

use qioqio_core::{
    CoreError, CoreResult, FinishReason, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk,
    ToolCallId,
};
use tokio::sync::mpsc;

use super::request_map::{resolved_anthropic_cache_control, to_genai_options, to_genai_request};
use super::response_map::from_stream_end;
use super::stream::{EventAction, ToolCallTrack, process_stream_event};
use super::{AttemptError, GenaiLlmProvider};
use crate::error::map_genai_error;
use crate::output_ceiling::CeilingPlan;

/// Provider stream plus the first real event that came out of it.
pub(super) struct StreamHandshake {
    stream: ChatStream,
    first_event: ChatStreamEvent,
    resolved_model: String,
}

const CLOSED_BEFORE_END: &str = "[transient:network] stream closed before StreamEnd event";

fn handshake_timeout_message(timeout_ms: Option<u64>) -> String {
    format!(
        "[transient:timeout] stream handshake timed out after {}ms",
        timeout_ms.unwrap_or(0)
    )
}

/// Stream that carries one already-built response (the truncated-tool-call hint).
pub(super) fn hint_stream(resp: LlmResponse) -> LlmStream {
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        if !resp.content.is_empty() {
            let _ = tx
                .send(Ok(LlmStreamChunk::TextDelta(resp.content.clone())))
                .await;
        }
        let _ = tx.send(finish_stream(resp)).await;
    });
    rx
}

/// Argument object marker left in place of a tool call whose streamed/returned
/// JSON arguments could not be parsed into a JSON object.
pub(super) const MALFORMED_TOOL_ARG_KEY: &str = "__qioqio_malformed_tool_arguments";

/// Sanitizes non-object tool call arguments into a recoverable turn instead of
/// aborting the session mid-run.
///
/// The SDK preserves an unparseable argument buffer as a JSON string. Function
/// calls require object arguments on the wire (Anthropic/OpenAI reject string
/// `tool_use.input` on the next turn). Replacing malformed arguments with a
/// valid placeholder object and marking `FinishReason::Length` causes the
/// engine to skip executing the broken wave, return paired error `ToolResult`s,
/// and let the model retry cleanly on the next step.
pub(super) fn sanitize_malformed_tool_calls(response: &mut LlmResponse) {
    if matches!(
        response.finish_reason,
        FinishReason::Length | FinishReason::ContentFilter
    ) {
        return;
    }
    let malformed_names: Vec<String> = response
        .tool_calls
        .iter()
        .filter(|call| !call.arguments.is_object())
        .map(|call| call.name.clone())
        .collect();
    if malformed_names.is_empty() {
        return;
    }
    tracing::warn!(
        model = %response.model,
        tools = %malformed_names.join(","),
        "model emitted malformed non-object tool arguments; converting to recoverable turn instead of aborting"
    );
    for (index, call) in response.tool_calls.iter_mut().enumerate() {
        if !call.arguments.is_object() {
            call.arguments = serde_json::json!({ MALFORMED_TOOL_ARG_KEY: true });
        }
        if call.call_id.as_str().is_empty() {
            static MALFORMED_SEQ: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1);
            let seq = MALFORMED_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            call.call_id = ToolCallId::from(format!("malformed-{seq}-{index}").as_str());
        }
    }
    response.finish_reason = FinishReason::Length;
    let note = format!(
        "[malformed_tool_arguments] Tool call(s) ({}) emitted invalid JSON arguments and were NOT executed. Re-emit the call with valid JSON object arguments (keep payloads concise and escape quotes carefully).",
        malformed_names.join(", ")
    );
    if response.content.trim().is_empty() {
        response.content = note;
    } else {
        response.content.push_str("\n\n");
        response.content.push_str(&note);
    }
}

fn finish_stream(mut response: LlmResponse) -> CoreResult<LlmStreamChunk> {
    sanitize_malformed_tool_calls(&mut response);
    Ok(LlmStreamChunk::Done(response))
}

impl GenaiLlmProvider {
    /// Executes the streaming call and advances past the synthetic `Start` / `Heartbeat`
    /// events until the first real response event, error, timeout, or EOF arrives.
    pub(super) async fn open_stream(
        &self,
        request: &LlmRequest,
        attempt: &CeilingPlan,
        deadline: Option<tokio::time::Instant>,
        timeout_ms: Option<u64>,
    ) -> Result<StreamHandshake, AttemptError> {
        let model = request.model.clone();
        let coalesce_anthropic = attempt.endpoint.adapter_kind == "anthropic"
            || self.config.uses_anthropic_adapter(&request.model);
        let allow_wrapup_tc = self.wrapup_tool_choice_none_supported.load(Ordering::Relaxed);
        let preserve_wrapup_tools =
            super::request_map::should_preserve_wrapup_tools(request, allow_wrapup_tc);
        let anthropic_cc =
            resolved_anthropic_cache_control(request, &self.config, coalesce_anthropic);
        let chat_req = to_genai_request(
            request,
            self.config.use_previous_response_id,
            coalesce_anthropic,
            preserve_wrapup_tools,
            anthropic_cc,
        );
        let allow_budget = self.budget_tokens_supported.load(Ordering::Relaxed);
        let allow_force_tc = self
            .salvage_tool_choice_required_supported
            .load(Ordering::Relaxed);
        let allow_medium = self.medium_effort_supported.load(Ordering::Relaxed);
        let built = to_genai_options(
            request,
            &self.config,
            true,
            attempt.max_tokens,
            allow_budget,
            preserve_wrapup_tools,
            allow_force_tc,
            allow_medium,
        );
        let sent_budget_tokens = built.sent_budget_tokens;
        let sent_tool_choice_none = built.sent_tool_choice_none;
        let sent_tool_choice_required = built.sent_tool_choice_required;
        let sent_medium_effort = built.sent_medium_effort;
        if let Some(label) = &built.wire_effort_label {
            crate::reasoning_guard::record_active_wire_effort(label);
        }

        let fut = self
            .client
            .exec_chat_stream(model.as_str(), chat_req, Some(&built.options));
        let stream_resp = match deadline {
            Some(dl) => tokio::time::timeout_at(dl, fut).await.map_err(|_| {
                AttemptError::Timeout(handshake_timeout_message(timeout_ms))
            })?,
            None => fut.await,
        }
        .map_err(|err| AttemptError::Genai {
            err,
            sent_budget_tokens,
            sent_tool_choice_none,
            sent_tool_choice_required,
            sent_medium_effort,
        })?;

        let resolved_model = {
            let name = stream_resp.model_iden.model_name.to_string();
            if name.is_empty() { model } else { name }
        };

        let mut genai_stream = stream_resp.stream;
        let first_event = loop {
            let next_fut = genai_stream.next();
            let item = match deadline {
                Some(dl) => tokio::time::timeout_at(dl, next_fut).await.map_err(|_| {
                    AttemptError::Timeout(handshake_timeout_message(timeout_ms))
                })?,
                None => next_fut.await,
            };

            match item {
                Some(Ok(ChatStreamEvent::Start | ChatStreamEvent::Heartbeat)) => continue,
                Some(Ok(event)) => break event,
                Some(Err(err)) => {
                    return Err(AttemptError::Genai {
                        err,
                        sent_budget_tokens,
                        sent_tool_choice_none,
                        sent_tool_choice_required,
                        sent_medium_effort,
                    });
                }
                None => {
                    return Err(AttemptError::Surface(CoreError::Model(
                        CLOSED_BEFORE_END.to_owned(),
                    )));
                }
            }
        };

        Ok(StreamHandshake {
            stream: genai_stream,
            first_event,
            resolved_model,
        })
    }

    /// Hands the stream to the caller, observing the final response on its way out.
    pub(super) async fn forward_stream(
        &self,
        handshake: StreamHandshake,
        attempt: CeilingPlan,
        deadline: Option<tokio::time::Instant>,
        timeout_ms: Option<u64>,
        idle_timeout_ms: Option<u64>,
    ) -> LlmStream {
        let StreamHandshake {
            mut stream,
            first_event,
            resolved_model,
        } = handshake;
        let (tx, rx) = mpsc::channel(64);
        let mut tracks: Vec<ToolCallTrack> = Vec::new();

        // A stream that ends immediately still yields an observed final response.
        if let ChatStreamEvent::End(end) = first_event {
            let mut resp = from_stream_end(end, &resolved_model);
            self.config
                .output_ceiling
                .observe_response(&attempt, &mut resp);
            let _ = tx.send(finish_stream(resp)).await;
            return rx;
        }
        if matches!(
            process_stream_event(first_event, &mut tracks, &tx).await,
            EventAction::Finish
        ) {
            return rx;
        }

        let ceiling = self.config.output_ceiling.clone();
        tokio::spawn(async move {
            let timeout = async {
                if let Some(deadline) = deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::pin!(timeout);
            loop {
                let idle_sleep = async {
                    if let Some(idle_ms) = idle_timeout_ms {
                        tokio::time::sleep(std::time::Duration::from_millis(idle_ms)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                let item = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    _ = &mut timeout => {
                        let _ = tx.send(Err(CoreError::Model(format!(
                            "[transient:timeout] request timed out after {}ms",
                            timeout_ms.unwrap_or(0),
                        )))).await;
                        return;
                    },
                    _ = idle_sleep => {
                        let _ = tx.send(Err(CoreError::Model(format!(
                            "[transient:timeout] stream idle timed out after {}ms",
                            idle_timeout_ms.unwrap_or(0),
                        )))).await;
                        return;
                    },
                    item = stream.next() => item,
                };
                let Some(item) = item else { break };
                match item {
                    Ok(ChatStreamEvent::End(end)) => {
                        let mut resp = from_stream_end(end, &resolved_model);
                        ceiling.observe_response(&attempt, &mut resp);
                        let _ = tx.send(finish_stream(resp)).await;
                        return;
                    }
                    Ok(event) => {
                        if matches!(
                            process_stream_event(event, &mut tracks, &tx).await,
                            EventAction::Finish
                        ) {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(map_genai_error(err))).await;
                        return;
                    }
                }
            }

            let _ = tx
                .send(Err(CoreError::Model(CLOSED_BEFORE_END.to_owned())))
                .await;
        });

        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{TokenUsage, ToolCallSpec};
    use serde_json::json;

    fn sample_response(tool_calls: Vec<ToolCallSpec>, finish_reason: FinishReason) -> LlmResponse {
        LlmResponse {
            model: "test-model".to_owned(),
            content: String::new(),
            reasoning_content: None,
            tool_calls,
            usage: TokenUsage::default(),
            finish_reason,
            opaque_state: None,
        }
    }

    #[test]
    fn finish_stream_keeps_valid_tool_calls_intact() {
        let resp = sample_response(
            vec![ToolCallSpec::new(
                ToolCallId::from("call_1"),
                "bash_pty",
                json!({"command": "echo ok"}),
            )],
            FinishReason::ToolCalls,
        );
        let chunk = finish_stream(resp).expect("valid call must succeed");
        let LlmStreamChunk::Done(done) = chunk else {
            panic!("expected Done chunk");
        };
        assert_eq!(done.finish_reason, FinishReason::ToolCalls);
        assert_eq!(done.tool_calls[0].arguments, json!({"command": "echo ok"}));
        assert!(done.content.is_empty());
    }

    #[test]
    fn finish_stream_recovers_malformed_tool_arguments_without_aborting() {
        let resp = sample_response(
            vec![ToolCallSpec {
                call_id: ToolCallId::from("call_bad"),
                name: "fact_record".to_owned(),
                arguments: json!("{\"claim\":\"unterminated"),
                opaque_state: None,
            }],
            FinishReason::ToolCalls,
        );
        let chunk = finish_stream(resp).expect("malformed args must recover instead of Err");
        let LlmStreamChunk::Done(done) = chunk else {
            panic!("expected Done chunk");
        };
        assert_eq!(done.finish_reason, FinishReason::Length);
        assert!(done.tool_calls[0].arguments.is_object());
        assert_eq!(
            done.tool_calls[0].arguments,
            json!({ MALFORMED_TOOL_ARG_KEY: true })
        );
        assert!(done.content.contains("[malformed_tool_arguments]"));
        assert!(done.content.contains("fact_record"));
    }

    #[test]
    fn finish_stream_leaves_length_responses_untouched() {
        let resp = sample_response(
            vec![ToolCallSpec {
                call_id: ToolCallId::from("call_len"),
                name: "write".to_owned(),
                arguments: json!("{\"content\":\"cut"),
                opaque_state: None,
            }],
            FinishReason::Length,
        );
        let chunk = finish_stream(resp).expect("length stop passes through");
        let LlmStreamChunk::Done(done) = chunk else {
            panic!("expected Done chunk");
        };
        assert_eq!(done.finish_reason, FinishReason::Length);
        assert!(done.content.is_empty());
    }
}
