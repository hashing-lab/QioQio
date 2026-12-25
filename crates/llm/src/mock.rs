use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;

use qioqio_core::{
    CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk, TokenUsage, ToolCallSpec,
};

enum MockAction {
    Response(LlmResponse),
    StreamChunks(Vec<CoreResult<LlmStreamChunk>>),
    Error(CoreError),
}

/// Deterministic scriptable `LlmProvider` for 100% offline unit and E2E tests.
pub struct MockLlmProvider {
    provider_id: String,
    queue: Mutex<VecDeque<MockAction>>,
    recorded: Mutex<Vec<LlmRequest>>,
}

impl MockLlmProvider {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            queue: Mutex::new(VecDeque::new()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    pub fn push_response(&self, response: LlmResponse) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(MockAction::Response(response));
        }
    }

    pub fn push_text(&self, text: impl Into<String>) {
        self.push_response(LlmResponse {
            model: "mock-model".to_owned(),
            content: text.into(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        });
    }

    pub fn push_tool_calls(&self, content: impl Into<String>, tool_calls: Vec<ToolCallSpec>) {
        self.push_response(LlmResponse {
            model: "mock-model".to_owned(),
            content: content.into(),
            reasoning_content: None,
            tool_calls,
            usage: TokenUsage {
                input_tokens: 12,
                output_tokens: 8,
                ..Default::default()
            },
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        });
    }

    pub fn push_stream_chunks(&self, chunks: Vec<CoreResult<LlmStreamChunk>>) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(MockAction::StreamChunks(chunks));
        }
    }

    pub fn push_error(&self, error: CoreError) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(MockAction::Error(error));
        }
    }

    pub fn push_rate_limit(&self, msg: impl Into<String>) {
        self.push_error(CoreError::Model(format!(
            "[transient:429] rate limit: {}",
            msg.into()
        )));
    }

    pub fn push_transient_error(&self, msg: impl Into<String>) {
        self.push_error(CoreError::Model(format!(
            "[transient:503] service unavailable: {}",
            msg.into()
        )));
    }

    pub fn recorded_requests(&self) -> Vec<LlmRequest> {
        self.recorded
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn request_count(&self) -> usize {
        self.recorded.lock().map(|guard| guard.len()).unwrap_or(0)
    }

    pub fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }

    pub fn remaining_responses(&self) -> usize {
        self.queue.lock().map(|guard| guard.len()).unwrap_or(0)
    }

    fn record_and_pop(&self, request: LlmRequest) -> CoreResult<MockAction> {
        {
            let mut recorded = self.recorded.lock().map_err(|_| {
                CoreError::InvalidState("MockLlmProvider recorded mutex poisoned".to_owned())
            })?;
            recorded.push(request);
        }
        let mut queue = self.queue.lock().map_err(|_| {
            CoreError::InvalidState("MockLlmProvider queue mutex poisoned".to_owned())
        })?;
        queue.pop_front().ok_or_else(|| {
            CoreError::Model(format!(
                "[permanent:mock_exhausted] MockLlmProvider '{}' queue exhausted",
                self.provider_id
            ))
        })
    }
}

fn synthesize_response_from_chunks(
    chunks: Vec<CoreResult<LlmStreamChunk>>,
) -> CoreResult<LlmResponse> {
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut done_resp: Option<LlmResponse> = None;

    for chunk in chunks {
        match chunk? {
            LlmStreamChunk::TextDelta(t) => text.push_str(&t),
            LlmStreamChunk::ReasoningDelta(r) => reasoning.push_str(&r),
            LlmStreamChunk::ToolCallDelta { .. } => {}
            LlmStreamChunk::Reset { .. } => {
                text.clear();
                reasoning.clear();
                done_resp = None;
            }
            LlmStreamChunk::Done(resp) => done_resp = Some(resp),
        }
    }

    if let Some(resp) = done_resp {
        return Ok(resp);
    }

    Ok(LlmResponse {
        model: "mock-model".to_owned(),
        content: text,
        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    })
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        match self.record_and_pop(request)? {
            MockAction::Response(resp) => Ok(resp),
            MockAction::StreamChunks(chunks) => synthesize_response_from_chunks(chunks),
            MockAction::Error(err) => Err(err),
        }
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let action = self.record_and_pop(request)?;
        match action {
            MockAction::Error(err) => Err(err),
            MockAction::StreamChunks(chunks) => {
                let (tx, rx) = tokio::sync::mpsc::channel(32);
                tokio::spawn(async move {
                    for chunk in chunks {
                        if tx.send(chunk).await.is_err() {
                            return;
                        }
                    }
                });
                Ok(rx)
            }
            MockAction::Response(resp) => {
                let (tx, rx) = tokio::sync::mpsc::channel(32);
                tokio::spawn(async move {
                    if let Some(reasoning) = &resp.reasoning_content
                        && !reasoning.is_empty()
                        && tx
                            .send(Ok(LlmStreamChunk::ReasoningDelta(reasoning.clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    if !resp.content.is_empty()
                        && tx
                            .send(Ok(LlmStreamChunk::TextDelta(resp.content.clone())))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    for (index, tc) in resp.tool_calls.iter().enumerate() {
                        let args_str = qioqio_core::canonical_json_string(&tc.arguments);
                        if tx
                            .send(Ok(LlmStreamChunk::ToolCallDelta {
                                index,
                                call_id: Some(tc.call_id.as_str().to_owned()),
                                name: Some(tc.name.clone()),
                                arguments_delta: args_str,
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                });
                Ok(rx)
            }
        }
    }
}
