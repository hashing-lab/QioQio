use std::sync::Arc;

use qioqio_core::{ChatMessage, FinishReason, LlmProvider, LlmRequest, LlmResponse};
use qioqio_llm::{
    ContentPolicyFilterProvider, POLICY_ERROR_TAG, MockLlmProvider, is_content_policy_error,
    is_transient_error,
};

fn request() -> LlmRequest {
    LlmRequest {
        model: "test-model".to_owned(),
        static_system_prefix: String::new(),
        messages: vec![ChatMessage::user("hello")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

#[tokio::test]
async fn content_filter_completion_becomes_policy_error() {
    let mock = MockLlmProvider::new("mock");
    mock.push_response(LlmResponse {
        model: "test-model".to_owned(),
        content: String::new(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: qioqio_core::TokenUsage::default(),
        finish_reason: FinishReason::ContentFilter,
        opaque_state: None,
    });

    let wrapped: Arc<dyn LlmProvider> = Arc::new(ContentPolicyFilterProvider::new(Arc::new(mock)));
    let err = wrapped
        .complete(request())
        .await
        .expect_err("content filter must become an error");
    assert!(
        is_content_policy_error(&err),
        "expected policy-tagged error, got: {err}"
    );
    // Payload problem: not transient, so the failover pool will not cool the node down.
    assert!(!is_transient_error(&err));
    assert!(err.to_string().contains(POLICY_ERROR_TAG));
}

#[tokio::test]
async fn normal_completion_passes_through_untouched() {
    let mock = MockLlmProvider::new("mock");
    mock.push_text("normal answer");
    let wrapped: Arc<dyn LlmProvider> = Arc::new(ContentPolicyFilterProvider::new(Arc::new(mock)));
    let resp = wrapped.complete(request()).await.expect("pass-through");
    assert_eq!(resp.content, "normal answer");
    assert!(matches!(resp.finish_reason, FinishReason::Stop));
}

#[tokio::test]
async fn provider_errors_pass_through_with_classification_intact() {
    let mock = MockLlmProvider::new("mock");
    mock.push_error(qioqio_core::CoreError::Model(
        "[transient:429] rate limited (test)".to_owned(),
    ));
    let wrapped: Arc<dyn LlmProvider> = Arc::new(ContentPolicyFilterProvider::new(Arc::new(mock)));
    let err = wrapped
        .complete(request())
        .await
        .expect_err("rate limit error surfaces");
    assert!(is_transient_error(&err), "rate limit stays transient: {err}");
    assert!(!is_content_policy_error(&err));
}
