use std::sync::Arc;

use qioqio_core::{
    ChatMessage, CoreError, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStreamChunk,
};
use qioqio_llm::{
    ContentPolicyFilterProvider, FailoverConfig, FailoverProviderPool, FailoverTarget,
    MockLlmProvider, POLICY_ERROR_TAG, PrefixStabilityGuard, is_content_policy_error,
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
    assert!(
        is_transient_error(&err),
        "rate limit stays transient: {err}"
    );
    assert!(!is_content_policy_error(&err));
}

#[tokio::test]
async fn streaming_policy_filter_preserves_deltas_and_rejects_filtered_done() {
    let mock = Arc::new(MockLlmProvider::new("wire"));
    mock.push_stream_chunks(vec![
        Ok(LlmStreamChunk::ReasoningDelta("reasoning ".to_owned())),
        Ok(LlmStreamChunk::TextDelta("partial ".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "test-model".to_owned(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: Default::default(),
            finish_reason: FinishReason::ContentFilter,
            opaque_state: None,
        })),
    ]);
    let backup = Arc::new(MockLlmProvider::new("unused"));
    let pool = FailoverProviderPool::from_providers(
        "pool",
        vec![
            Arc::new(PrefixStabilityGuard::from_provider(
                ContentPolicyFilterProvider::new(mock),
            )),
            backup.clone(),
        ],
        FailoverConfig::default(),
    )
    .unwrap();

    let mut stream = pool.stream(request()).await.unwrap();
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmStreamChunk::ReasoningDelta("reasoning ".to_owned())
    );
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("partial ".to_owned())
    );
    assert!(is_content_policy_error(
        &stream.recv().await.unwrap().unwrap_err()
    ));
    assert!(stream.recv().await.is_none());
    assert_eq!(backup.request_count(), 0);
    assert!(!pool.is_in_cooldown(0));
}

#[tokio::test]
async fn shared_prefix_guard_allows_pre_delta_failover_but_pool_never_stitches_partial_streams() {
    let upstream = Arc::new(MockLlmProvider::new("wire"));
    let guard = Arc::new(PrefixStabilityGuard::from_provider(
        ContentPolicyFilterProvider::new(upstream.clone()),
    ));
    let pool = FailoverProviderPool::new(
        "same-endpoint",
        vec![
            FailoverTarget::new(guard.clone()),
            FailoverTarget::new(guard.clone()).with_model_override("backup"),
        ],
        FailoverConfig {
            cooldown: std::time::Duration::ZERO,
            ..Default::default()
        },
    )
    .unwrap();

    upstream.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:503] before first chunk".to_owned(),
    ))]);
    upstream.push_text("fallback");
    let req = request();
    let mut stream = pool.stream(req.clone()).await.unwrap();
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("fallback".to_owned())
    );
    assert!(matches!(
        stream.recv().await,
        Some(Ok(LlmStreamChunk::Done(_)))
    ));
    assert!(stream.recv().await.is_none());
    assert_eq!(
        guard.baseline_hash().as_deref(),
        Some(req.prefix_hash().as_str())
    );
    assert_eq!(upstream.recorded_requests()[1].model, "backup");

    upstream.push_stream_chunks(vec![
        Ok(LlmStreamChunk::TextDelta("partial".to_owned())),
        Err(CoreError::Model("[transient:503] interrupted".to_owned())),
    ]);
    upstream.push_text("clean next attempt");
    let mut stream = pool.stream(req.clone()).await.unwrap();
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("partial".to_owned())
    );
    assert!(is_transient_error(
        &stream.recv().await.unwrap().unwrap_err()
    ));
    assert!(stream.recv().await.is_none());
    assert_eq!(upstream.request_count(), 3);

    let mut changed = req.clone();
    changed.static_system_prefix.push('!');
    let err = pool.stream(changed).await.unwrap_err();
    assert!(err.to_string().contains("[permanent:prefix_mutation]"));
    assert_eq!(upstream.request_count(), 3);

    let mut recovered = pool.stream(req).await.unwrap();
    assert_eq!(
        recovered.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("clean next attempt".to_owned())
    );
    assert!(matches!(
        recovered.recv().await,
        Some(Ok(LlmStreamChunk::Done(_)))
    ));
}
