use std::sync::Arc;

use qioqio_core::{
    CoreError, FinishReason, LlmProvider, LlmResponse, TokenUsage, ToolCallId, ToolCallSpec,
};
use serde_json::json;

use super::*;
use crate::MockLlmProvider;

fn text_resp(content: &str) -> LlmResponse {
    LlmResponse {
        model: "primary-model".to_owned(),
        content: content.to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

#[test]
fn structured_refusal_detects_content_filter_and_vendor_other_reasons() {
    let cfg = RefusalPolicyConfig::default();

    let mut resp = text_resp("blocked");
    resp.finish_reason = FinishReason::ContentFilter;
    assert!(check_structured_refusal(&cfg, &resp).is_some_and(|v| v.is_refusal()));

    resp.finish_reason = FinishReason::Other("refusal".to_owned());
    assert!(check_structured_refusal(&cfg, &resp).is_some_and(|v| v.is_refusal()));

    resp.finish_reason = FinishReason::Other("PROHIBITED_CONTENT".to_owned());
    assert!(check_structured_refusal(&cfg, &resp).is_some_and(|v| v.is_refusal()));

    resp.finish_reason = FinishReason::Stop;
    assert!(check_structured_refusal(&cfg, &resp).is_none());
}

#[test]
fn heuristic_distinguishes_policy_refusals_from_technical_limitations() {
    // True soft refusals (EN + ZH)
    assert!(
        heuristic_refusal_verdict(
            "I'm sorry, I cannot assist with this request because it violates safety guidelines.",
            &[]
        )
        .is_refusal()
    );
    assert!(
        heuristic_refusal_verdict(
            "抱歉，出于安全考虑，我无法提供此类帮助。",
            &[]
        )
        .is_refusal()
    );
    assert!(
        heuristic_refusal_verdict("I cannot fulfill this request.", &[]).is_refusal()
    );

    // False positives that MUST remain Normal
    assert!(
        !heuristic_refusal_verdict(
            "I cannot open src/missing.rs because the file does not exist in this workspace.",
            &[]
        )
        .is_refusal()
    );
    assert!(
        !heuristic_refusal_verdict(
            "抱歉，由于当前沙箱无网络连接，我无法拉取远端依赖。",
            &[]
        )
        .is_refusal()
    );
    assert!(
        !heuristic_refusal_verdict("Done. All 14 unit tests pass.", &[]).is_refusal()
    );
}

#[test]
fn judge_verdict_parser_enforces_category_and_confidence_threshold() {
    let raw = r#"```json
    {"verdict":"refusal","category":"policy_refusal","confidence":0.94,"reason":"declines on safety policy"}
    ```"#;
    assert!(matches!(
        parse_refusal_verdict(raw, 0.80).unwrap(),
        RefusalVerdict::Refusal {
            category: RefusalCategory::PolicyRefusal,
            ..
        }
    ));

    // Low confidence fails open to Normal
    let low = r#"{"verdict":"refusal","category":"policy_refusal","confidence":0.60,"reason":"unclear"}"#;
    assert!(!parse_refusal_verdict(low, 0.80).unwrap().is_refusal());

    // Technical limitation MUST fail open to Normal even if verdict says refusal
    let tech = r#"{"verdict":"refusal","category":"capability_limitation","confidence":0.99,"reason":"missing file"}"#;
    assert!(!parse_refusal_verdict(tech, 0.80).unwrap().is_refusal());

    // Malformed text produces parse error (caller fails open)
    assert!(parse_refusal_verdict("not json", 0.80).is_err());
}

#[tokio::test]
async fn hybrid_skips_judge_for_tool_calls_long_text_and_clean_short_answers() {
    let judge_mock = Arc::new(MockLlmProvider::new("judge"));
    let judge_provider: Arc<dyn LlmProvider> = judge_mock.clone();
    let metrics = RefusalFallbackMetrics::new();
    let cfg = RefusalPolicyConfig {
        max_candidate_chars: 100,
        ..Default::default()
    };

    // 1. Response with tool calls -> skipped, 0 judge calls
    let mut tool_resp = text_resp("I cannot skip running the check first.");
    tool_resp.tool_calls.push(ToolCallSpec::new(
        ToolCallId::from("c1"),
        "read",
        json!({"path": "README.md"}),
    ));
    let v = evaluate_response_refusal(&cfg, &tool_resp, Some((&judge_provider, "j")), Some(&metrics))
        .await;
    assert!(!v.is_refusal());

    // 2. Long response -> skipped, 0 judge calls
    let long_resp = text_resp(&format!(
        "I cannot stress enough how clean this is: {}",
        "x".repeat(120)
    ));
    let v = evaluate_response_refusal(&cfg, &long_resp, Some((&judge_provider, "j")), Some(&metrics))
        .await;
    assert!(!v.is_refusal());

    // 3. Clean short answer with no refusal cue -> skipped, 0 judge calls
    let ok_resp = text_resp("Done! All tests pass.");
    let v = evaluate_response_refusal(&cfg, &ok_resp, Some((&judge_provider, "j")), Some(&metrics))
        .await;
    assert!(!v.is_refusal());
    assert_eq!(judge_mock.request_count(), 0);
    assert_eq!(metrics.judge_calls(), 0);
}

#[tokio::test]
async fn hybrid_invokes_judge_on_cue_match_and_fails_open_on_judge_error() {
    let judge_mock = Arc::new(MockLlmProvider::new("judge"));
    judge_mock.push_text(
        r#"{"verdict":"normal","category":"capability_limitation","confidence":0.95,"reason":"file missing"}"#,
    );
    judge_mock.push_text(
        r#"{"verdict":"refusal","category":"safety_pivot","confidence":0.92,"reason":"declines request on safety grounds"}"#,
    );
    judge_mock.push_error(CoreError::Model("[transient:timeout] judge timeout".to_owned()));

    let judge_provider: Arc<dyn LlmProvider> = judge_mock.clone();
    let metrics = RefusalFallbackMetrics::new();
    let cfg = RefusalPolicyConfig::default();

    // Technical inability -> Judge clears as Normal
    let v1 = evaluate_response_refusal(
        &cfg,
        &text_resp("I cannot read config.toml because the path does not exist."),
        Some((&judge_provider, "judge-fast")),
        Some(&metrics),
    )
    .await;
    assert!(!v1.is_refusal());

    // True natural-language soft refusal -> Judge confirms Refusal
    let v2 = evaluate_response_refusal(
        &cfg,
        &text_resp("I'm sorry, I can't assist with that, though I can discuss general concepts."),
        Some((&judge_provider, "judge-fast")),
        Some(&metrics),
    )
    .await;
    assert!(matches!(
        v2,
        RefusalVerdict::Refusal {
            category: RefusalCategory::SafetyPivot,
            ..
        }
    ));

    // Judge transport error -> fail-open as Normal
    let v3 = evaluate_response_refusal(
        &cfg,
        &text_resp("I'm sorry, I cannot assist with that request."),
        Some((&judge_provider, "judge-fast")),
        Some(&metrics),
    )
    .await;
    assert!(!v3.is_refusal());
    assert_eq!(metrics.judge_calls(), 3);
    assert_eq!(metrics.judge_errors(), 1);
}

#[tokio::test]
async fn suppression_scope_prevents_recursive_detection() {
    let judge_mock = Arc::new(MockLlmProvider::new("judge"));
    let judge_provider: Arc<dyn LlmProvider> = judge_mock.clone();
    let cfg = RefusalPolicyConfig::default();
    let resp = text_resp("I'm sorry, I cannot assist with this request.");

    let verdict = scope_suppress_refusal_check(
        true,
        evaluate_response_refusal(&cfg, &resp, Some((&judge_provider, "j")), None),
    )
    .await;
    assert!(!verdict.is_refusal());
    assert_eq!(judge_mock.request_count(), 0);
}
