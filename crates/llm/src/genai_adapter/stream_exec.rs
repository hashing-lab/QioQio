//! Stream handshake and forwarding for [`GenaiLlmProvider`].
//!
//! The handshake is where HTTP rejections surface for `stream()`: by opening the provider
//! stream and advancing to its first real event inside the retry loop, the output-ceiling
//! manager can probe and re-open the stream on the same node before anything is handed to
//! the caller. The final `End` event is likewise routed through the observer first.

use futures::StreamExt;
use genai::chat::{ChatStream, ChatStreamEvent};

use qioqio_core::{CoreError, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk};
use tokio::sync::mpsc;

use super::request_map::{to_genai_options, to_genai_request};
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
        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
    });
    rx
}

impl GenaiLlmProvider {
    /// Executes the streaming call and advances past the synthetic `Start` / `Heartbeat`
    /// events until the first real response event, error, timeout, or EOF arrives.
    pub(super) async fn open_stream(
        &self,
        request: &LlmRequest,
        attempt: &CeilingPlan,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<StreamHandshake, AttemptError> {
        let model = request.model.clone();
        let chat_req = to_genai_request(request, self.config.use_previous_response_id);
        let options = to_genai_options(request, &self.config, true, attempt.max_tokens);

        let fut = self
            .client
            .exec_chat_stream(model.as_str(), chat_req, Some(&options));
        let stream_resp = match deadline {
            Some(dl) => tokio::time::timeout_at(dl, fut)
                .await
                .map_err(|_| AttemptError::Timeout(handshake_timeout_message(request.timeout_ms)))?,
            None => fut.await,
        }
        .map_err(AttemptError::Genai)?;

        let resolved_model = {
            let name = stream_resp.model_iden.model_name.to_string();
            if name.is_empty() { model } else { name }
        };

        let mut genai_stream = stream_resp.stream;
        let first_event = loop {
            let next_fut = genai_stream.next();
            let item = match deadline {
                Some(dl) => tokio::time::timeout_at(dl, next_fut)
                    .await
                    .map_err(|_| {
                        AttemptError::Timeout(handshake_timeout_message(request.timeout_ms))
                    })?,
                None => next_fut.await,
            };

            match item {
                Some(Ok(ChatStreamEvent::Start | ChatStreamEvent::Heartbeat)) => continue,
                Some(Ok(event)) => break event,
                Some(Err(err)) => return Err(AttemptError::Genai(err)),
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
            let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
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
            while let Some(item) = stream.next().await {
                match item {
                    Ok(ChatStreamEvent::End(end)) => {
                        let mut resp = from_stream_end(end, &resolved_model);
                        ceiling.observe_response(&attempt, &mut resp);
                        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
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
