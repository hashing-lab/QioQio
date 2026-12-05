//! Provider wrapper that converts HTTP-200 content-filter completions into policy errors.

use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk,
};
use tokio::sync::mpsc;

use crate::error::POLICY_ERROR_TAG;

/// Wraps an [`LlmProvider`] and turns responses that the provider's content filter stopped
/// (`finish_reason = ContentFilter`, i.e. an HTTP 200 refusal) into a `[policy:content_filter]`
/// error, matching the classification of HTTP 400/403 policy rejections in `error.rs`. This
/// lets the session-repair path react instead of silently looping on empty turns, and keeps
/// the failover pool from cooling down a healthy node over a payload problem.
pub struct ContentPolicyFilterProvider {
    inner: Arc<dyn LlmProvider>,
}

impl ContentPolicyFilterProvider {
    pub fn new(inner: Arc<dyn LlmProvider>) -> Self {
        Self { inner }
    }

    fn check(resp: LlmResponse) -> CoreResult<LlmResponse> {
        if matches!(resp.finish_reason, FinishReason::ContentFilter) {
            return Err(CoreError::Model(format!(
                "{POLICY_ERROR_TAG} finish reason: content filter stopped the response"
            )));
        }
        Ok(resp)
    }
}

#[async_trait]
impl LlmProvider for ContentPolicyFilterProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        Self::check(self.inner.complete(request).await?)
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let mut inner = self.inner.stream(request).await?;
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                let item = tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    item = inner.recv() => item,
                };
                match item {
                    Some(Ok(LlmStreamChunk::Done(response))) => {
                        let _ = tx
                            .send(Self::check(response).map(LlmStreamChunk::Done))
                            .await;
                        break;
                    }
                    Some(Err(err)) => {
                        let _ = tx.send(Err(err)).await;
                        break;
                    }
                    Some(Ok(delta)) => {
                        if tx.send(Ok(delta)).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        });
        Ok(rx)
    }
}
