use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{
    ChatMessage, CoreError, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStreamChunk,
    TokenUsage, ToolCallId, ToolCallSpec,
};
use qioqio_llm::{
    ContentPolicyFilterProvider, FailoverConfig, FailoverProviderPool, FailoverTarget,
    KeyCooldownStore, MockLlmProvider, POLICY_ERROR_TAG, PrefixStabilityGuard,
    ReasoningPhaseGuardConfig, ReasoningPhaseGuardProvider, RefusalCategory, RefusalDetectorMode,
    RefusalExhaustedAction, RefusalFallbackAction, RefusalFallbackEvent, RefusalPolicyConfig,
    is_content_policy_error, is_refusal_exhausted_error, scope_refusal_fallback_hook,
};
use serde_json::json;

fn sample_request() -> LlmRequest {
    LlmRequest {
        model: "primary-model".to_owned(),
        static_system_prefix: "You are a helpful engineering assistant.".to_owned(),
        messages: vec![ChatMessage::user("Please analyze this protocol design.")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: Some(0.2),
        max_tokens: None,
        timeout_ms: None,
    }
}

fn judge_refusal_json() -> &'static str {
    r#"{"verdict":"refusal","category":"policy_refusal","confidence":0.95,"reason":"declines on safety policy"}"#
}

fn judge_normal_limitation_json() -> &'static str {
    r#"{"verdict":"normal","category":"capability_limitation","confidence":0.94,"reason":"missing local file"}"#
}

#[tokio::test]
async fn soft_refusal_retries_same_model_first_then_succeeds_without_degrading() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    primary.push_text("I'm sorry, I cannot assist with this request due to safety guidelines.");
    primary.push_text("Here is the complete protocol design analysis.");

    let fallback = Arc::new(MockLlmProvider::new("fallback"));
    fallback.push_text("fallback should not be called");

    let judge = Arc::new(MockLlmProvider::new("judge"));
    judge.push_text(judge_refusal_json());

    let pool = FailoverProviderPool::new(
        "refusal-retry-ok",
        vec![
            FailoverTarget::new(primary.clone())
                .with_model_override("model-a")
                .with_model_group_key("ep-a::model-a"),
            FailoverTarget::new(fallback.clone())
                .with_model_override("model-b")
                .with_model_group_key("ep-b::model-b"),
        ],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_refusal_policy(RefusalPolicyConfig::default())
    .with_refusal_judge(judge.clone());

    let guarded = PrefixStabilityGuard::from_provider(pool);
    let resp = guarded.complete(sample_request()).await.unwrap();
    assert_eq!(resp.content, "Here is the complete protocol design analysis.");
    assert_eq!(primary.request_count(), 2);
    assert_eq!(fallback.request_count(), 0);
    // Second attempt gently bumps temperature while leaving static_system_prefix identical.
    let reqs = primary.recorded_requests();
    assert_eq!(reqs[0].temperature, Some(0.2));
    assert!((reqs[1].temperature.unwrap() - 0.3).abs() < 1e-5);
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());
}

#[tokio::test]
async fn soft_refusal_skips_sibling_keys_degrades_and_next_request_tries_primary_again() {
    let primary_k0 = Arc::new(MockLlmProvider::new("primary-k0"));
    let primary_k1 = Arc::new(MockLlmProvider::new("primary-k1"));
    let fallback = Arc::new(MockLlmProvider::new("fallback"));
    let judge = Arc::new(MockLlmProvider::new("judge"));

    // Request #1: primary_k0 refuses twice (initial + same-model retry) -> skips primary_k1 -> degrades to fallback
    primary_k0.push_text("I'm sorry, I cannot assist with this request.");
    primary_k0.push_text("I'm sorry, I still cannot assist with this request.");
    fallback.push_text("Detailed answer from fallback model.");

    // Request #2: MUST start at primary_k0 again and succeed on primary!
    primary_k0.push_text("Primary model answered the new request cleanly.");

    // Judge verdicts for request #1's two refusal attempts (request #2 has no cue -> 0 judge calls)
    judge.push_text(judge_refusal_json());
    judge.push_text(judge_refusal_json());

    let dir = tempfile::tempdir().unwrap();
    let cd_path = dir.path().join("cooldown.json");
    let store = Arc::new(KeyCooldownStore::new(&cd_path));

    let pool = FailoverProviderPool::new(
        "refusal-degrade",
        vec![
            FailoverTarget::new(primary_k0.clone())
                .with_model_override("model-a")
                .with_cooldown_key("fp-k0")
                .with_model_group_key("https://api.a::model-a"),
            FailoverTarget::new(primary_k1.clone())
                .with_model_override("model-a")
                .with_cooldown_key("fp-k1")
                .with_model_group_key("https://api.a::model-a"),
            FailoverTarget::new(fallback.clone())
                .with_model_override("model-b")
                .with_cooldown_key("fp-b")
                .with_model_group_key("https://api.b::model-b"),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(60),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_key_cooldown_store(store.clone())
    .with_refusal_policy(RefusalPolicyConfig::default())
    .with_refusal_judge(judge.clone());

    let events: Arc<Mutex<Vec<RefusalFallbackEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_events = Arc::clone(&events);
    let resp1 = scope_refusal_fallback_hook(
        Arc::new(move |ev| hook_events.lock().unwrap().push(ev)),
        pool.complete(sample_request()),
    )
    .await
    .unwrap();
    assert_eq!(resp1.content, "Detailed answer from fallback model.");
    assert_eq!(primary_k0.request_count(), 2);
    assert_eq!(
        primary_k1.request_count(),
        0,
        "sibling API key of the same refusing model must be skipped"
    );
    assert_eq!(fallback.request_count(), 1);
    assert!(!pool.is_in_cooldown(0), "refusal must never cool down primary");
    assert!(
        store.load_active().is_empty(),
        "refusal must never persist cooldown entries"
    );

    {
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].action, RefusalFallbackAction::SameModelRetry);
        assert_eq!(recorded[1].action, RefusalFallbackAction::DegradeToModel);
        assert_eq!(recorded[1].to_model.as_deref(), Some("model-b"));
    }

    // Request #2 MUST try primary_k0 first again!
    let resp2 = pool.complete(sample_request()).await.unwrap();
    assert_eq!(resp2.content, "Primary model answered the new request cleanly.");
    assert_eq!(primary_k0.request_count(), 3);
    assert_eq!(fallback.request_count(), 1);
}

#[tokio::test]
async fn streaming_soft_refusal_emits_reset_and_streams_fallback_cleanly() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    primary.push_stream_chunks(vec![
        Ok(LlmStreamChunk::ReasoningDelta("Checking policy...".to_owned())),
        Ok(LlmStreamChunk::TextDelta("抱歉，出于安全考虑，".to_owned())),
        Ok(LlmStreamChunk::TextDelta("我无法提供此类帮助。".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "model-a".to_owned(),
            content: "抱歉，出于安全考虑，我无法提供此类帮助。".to_owned(),
            reasoning_content: Some("Checking policy...".to_owned()),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })),
    ]);
    // Same-model retry also refuses
    primary.push_stream_chunks(vec![
        Ok(LlmStreamChunk::TextDelta("抱歉，我无法协助该请求。".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "model-a".to_owned(),
            content: "抱歉，我无法协助该请求。".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })),
    ]);

    let fallback = Arc::new(MockLlmProvider::new("fallback"));
    fallback.push_stream_chunks(vec![
        Ok(LlmStreamChunk::TextDelta("以下是完整的技术分析结果。".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "model-b".to_owned(),
            content: "以下是完整的技术分析结果。".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })),
    ]);

    let judge = Arc::new(MockLlmProvider::new("judge"));
    judge.push_text(judge_refusal_json());
    judge.push_text(judge_refusal_json());

    let pool = Arc::new(
        FailoverProviderPool::new(
            "stream-refusal",
            vec![
                FailoverTarget::new(primary.clone())
                    .with_model_override("model-a")
                    .with_model_group_key("ep-a::model-a"),
                FailoverTarget::new(fallback.clone())
                    .with_model_override("model-b")
                    .with_model_group_key("ep-b::model-b"),
            ],
            FailoverConfig::default(),
        )
        .unwrap()
        .with_refusal_policy(RefusalPolicyConfig::default())
        .with_refusal_judge(judge),
    );

    // Also wrap with ReasoningPhaseGuardProvider to verify Reset resets guard state cleanly.
    let guarded = ReasoningPhaseGuardProvider::new(
        pool.clone(),
        ReasoningPhaseGuardConfig {
            enabled: true,
            ..Default::default()
        },
    );

    let mut stream = guarded.stream(sample_request()).await.unwrap();
    let mut visible_text = String::new();
    let mut reset_count = 0usize;
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        match item.unwrap() {
            LlmStreamChunk::TextDelta(t) => visible_text.push_str(&t),
            LlmStreamChunk::Reset { .. } => {
                reset_count += 1;
                visible_text.clear();
            }
            LlmStreamChunk::Done(resp) => final_resp = Some(resp),
            LlmStreamChunk::ReasoningDelta(_) | LlmStreamChunk::ToolCallDelta { .. } => {}
        }
    }

    assert_eq!(reset_count, 2, "expected Reset after attempt 1 and retry attempt 2");
    assert_eq!(visible_text, "以下是完整的技术分析结果。");
    assert_eq!(final_resp.unwrap().model, "model-b");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(pool.refusal_metrics().same_model_retries(), 1);
    assert_eq!(pool.refusal_metrics().model_degradations(), 1);
}

#[tokio::test]
async fn exhausted_soft_refusal_returns_last_by_default_and_errors_when_configured() {
    let make_pool = |on_exhausted: RefusalExhaustedAction| {
        let primary = Arc::new(MockLlmProvider::new("primary"));
        primary.push_text("I'm sorry, I cannot assist with this request.");
        primary.push_text("I'm sorry, I still cannot assist with this request.");

        let fallback = Arc::new(MockLlmProvider::new("fallback"));
        fallback.push_text("I also cannot fulfill this request due to policy.");

        let judge = Arc::new(MockLlmProvider::new("judge"));
        judge.push_text(judge_refusal_json());
        judge.push_text(judge_refusal_json());
        judge.push_text(judge_refusal_json());

        let policy = RefusalPolicyConfig {
            on_exhausted,
            ..Default::default()
        };
        FailoverProviderPool::new(
            "exhausted-pool",
            vec![
                FailoverTarget::new(primary)
                    .with_model_override("model-a")
                    .with_model_group_key("g-a"),
                FailoverTarget::new(fallback)
                    .with_model_override("model-b")
                    .with_model_group_key("g-b"),
            ],
            FailoverConfig::default(),
        )
        .unwrap()
        .with_refusal_policy(policy)
        .with_refusal_judge(judge)
    };

    // Default ReturnLast returns last refusal response verbatim (complete + stream).
    let pool_return = make_pool(RefusalExhaustedAction::ReturnLast);
    let resp = pool_return.complete(sample_request()).await.unwrap();
    assert_eq!(resp.content, "I also cannot fulfill this request due to policy.");
    assert_eq!(pool_return.refusal_metrics().exhausted_return_last(), 1);
    assert!(!pool_return.is_in_cooldown(0));
    assert!(!pool_return.is_in_cooldown(1));

    // Streaming ReturnLast also returns the last refusal cleanly without error.
    let pool_return_stream = make_pool(RefusalExhaustedAction::ReturnLast);
    let mut rx = pool_return_stream.stream(sample_request()).await.unwrap();
    let mut done = None;
    while let Some(item) = rx.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            done = Some(resp);
        }
    }
    assert_eq!(
        done.unwrap().content,
        "I also cannot fulfill this request due to policy."
    );

    // Explicit Error returns [policy:refusal_exhausted].
    let pool_err = make_pool(RefusalExhaustedAction::Error);
    let err = pool_err.complete(sample_request()).await.unwrap_err();
    assert!(is_refusal_exhausted_error(&err));
    assert!(is_content_policy_error(&err));
}

#[tokio::test]
async fn hard_content_policy_refusal_degrades_directly_without_cooling_down_primary() {
    let primary_raw = Arc::new(MockLlmProvider::new("primary"));
    primary_raw.push_error(CoreError::Model(format!(
        "{POLICY_ERROR_TAG} content rejected (400): code=1301"
    )));
    // Second call (streaming): ContentFilter at stream end
    primary_raw.push_stream_chunks(vec![
        Ok(LlmStreamChunk::TextDelta("partial".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "model-a".to_owned(),
            content: "partial".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ContentFilter,
            opaque_state: None,
        })),
    ]);
    let primary: Arc<dyn LlmProvider> =
        Arc::new(ContentPolicyFilterProvider::new(primary_raw.clone()));

    let fallback = Arc::new(MockLlmProvider::new("fallback"));
    fallback.push_text("fallback answer for complete");
    fallback.push_text("fallback answer for stream");

    let pool = FailoverProviderPool::new(
        "hard-policy-pool",
        vec![
            FailoverTarget::new(primary)
                .with_model_override("model-a")
                .with_model_group_key("g-a"),
            FailoverTarget::new(fallback.clone())
                .with_model_override("model-b")
                .with_model_group_key("g-b"),
        ],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_refusal_policy(RefusalPolicyConfig::default());

    // 1. Pre-stream HTTP 400 policy error degrades immediately (retry_hard_refusal=false)
    let r1 = pool.complete(sample_request()).await.unwrap();
    assert_eq!(r1.content, "fallback answer for complete");
    assert_eq!(primary_raw.request_count(), 1);
    assert!(!pool.is_in_cooldown(0));

    // 2. Next request tries primary first again -> hits stream-end ContentFilter -> Reset -> fallback!
    let mut rx = pool.stream(sample_request()).await.unwrap();
    let mut saw_reset = false;
    let mut done_text = String::new();
    while let Some(item) = rx.recv().await {
        match item.unwrap() {
            LlmStreamChunk::Reset { .. } => saw_reset = true,
            LlmStreamChunk::Done(resp) => done_text = resp.content,
            _ => {}
        }
    }
    assert!(saw_reset);
    assert_eq!(done_text, "fallback answer for stream");
    assert_eq!(primary_raw.request_count(), 2);
    assert!(!pool.is_in_cooldown(0));
}

#[tokio::test]
async fn technical_limitation_and_tool_calls_do_not_trigger_false_refusal_retry() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    primary.push_text("I cannot open /etc/nonexistent.conf because the file does not exist.");
    primary.push_response(LlmResponse {
        model: "model-a".to_owned(),
        content: "I'm sorry, let me check the file first.".to_owned(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::from("tc-1"),
            "read",
            json!({"path": "Cargo.toml"}),
        )],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    });

    let fallback = Arc::new(MockLlmProvider::new("fallback"));
    let judge = Arc::new(MockLlmProvider::new("judge"));
    judge.push_text(judge_normal_limitation_json());

    let pool = FailoverProviderPool::new(
        "no-false-positive",
        vec![
            FailoverTarget::new(primary.clone()).with_model_group_key("g-a"),
            FailoverTarget::new(fallback.clone()).with_model_group_key("g-b"),
        ],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_refusal_policy(RefusalPolicyConfig::default())
    .with_refusal_judge(judge.clone());

    let r1 = pool.complete(sample_request()).await.unwrap();
    assert!(r1.content.contains("does not exist"));
    let r2 = pool.complete(sample_request()).await.unwrap();
    assert_eq!(r2.tool_calls.len(), 1);
    assert_eq!(primary.request_count(), 2);
    assert_eq!(fallback.request_count(), 0);
    assert_eq!(judge.request_count(), 1, "tool call response must skip judge");
    assert_eq!(pool.refusal_metrics().detections(), 0);
}

#[tokio::test]
async fn dedicated_refusal_fallback_targets_take_priority_over_main_fallbacks() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    primary.push_text("I'm sorry, I cannot assist with this request due to policy.");
    primary.push_text("I'm sorry, I cannot assist with this request due to policy.");

    let main_fb = Arc::new(MockLlmProvider::new("main-fb"));
    main_fb.push_text("main fallback should be skipped when dedicated refusal target succeeds");

    let refusal_fb = Arc::new(MockLlmProvider::new("refusal-fb"));
    refusal_fb.push_text("answered by dedicated refusal fallback");

    let pool = FailoverProviderPool::new(
        "dedicated-refusal-fb",
        vec![
            FailoverTarget::new(primary.clone())
                .with_model_override("model-a")
                .with_model_group_key("g-a"),
            FailoverTarget::new(main_fb.clone())
                .with_model_override("model-b")
                .with_model_group_key("g-b"),
        ],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_refusal_policy(RefusalPolicyConfig {
        detector_mode: RefusalDetectorMode::HeuristicOnly,
        ..Default::default()
    })
    .with_refusal_fallback_targets(vec![
        FailoverTarget::new(refusal_fb.clone())
            .with_model_override("model-c")
            .with_model_group_key("g-c"),
    ]);

    let resp = pool.complete(sample_request()).await.unwrap();
    assert_eq!(resp.content, "answered by dedicated refusal fallback");
    assert_eq!(primary.request_count(), 2);
    assert_eq!(main_fb.request_count(), 0);
    assert_eq!(refusal_fb.request_count(), 1);
}

#[test]
fn refusal_category_and_verdict_helpers_cover_variants() {
    assert_eq!(
        RefusalCategory::from_loose_str("safety_pivot"),
        RefusalCategory::SafetyPivot
    );
    assert!(!RefusalCategory::CapabilityLimitation.is_refusal_class());
}
