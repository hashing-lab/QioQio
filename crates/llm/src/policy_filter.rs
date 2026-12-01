//! Provider wrapper that converts HTTP-200 content-filter completions into policy errors.

use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse};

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
}
