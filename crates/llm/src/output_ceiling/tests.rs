//! Unit tests of the output-ceiling manager: endpoint and rejection classification, the
//! probe and raise arithmetic, and the P1-P4 funnel over an in-memory cache.

use qioqio_core::{
    ChatMessage, FinishReason, LlmRequest, LlmResponse, ReasoningEffort, TokenUsage,
    ToolCallId, ToolCallSpec, ToolSpec,
};
use serde_json::{Value, json};

use super::{
    CeilingSource, DEFAULT_TTL, EndpointClass, EndpointInfo, LearnedLimitCache, LearnSource,
    OutputCeiling, OutputCeilingPolicy, REASONING_OUTPUT_RESERVE_TOKENS, Rejection,
    TIER_DEFAULT_TOKENS, TIER_REASONING_TOKENS, TRUNCATED_TOOL_ARG_KEY, TruncatedCall,
    clamp_to_headroom,
    classify_rejection, estimate_input_tokens, headroom_tokens, next_probe_value,
    next_raise_tier, probe_start_tier, truncated_tool_calls, usage_from_body,
};



fn rejection(status: u16, text: &str, rejected: Option<u32>) -> Option<Rejection> {
    classify_rejection(status, text, rejected)
}

#[test]
fn endpoint_class_follows_protocol_then_host() {
    assert_eq!(
        EndpointInfo::new("openai", None).classify(&[]),
        EndpointClass::Omittable,
        "built-in endpoint is the first-party one"
    );
    assert_eq!(
        EndpointInfo::new("Anthropic", None).classify(&[]),
        EndpointClass::MustSend,
        "Anthropic mandates max_tokens"
    );
    assert_eq!(
        EndpointInfo::new("openai", Some("https://API.OpenAI.com/v1/")).classify(&[]),
        EndpointClass::Omittable
    );
    assert_eq!(
        EndpointInfo::new("openai", Some("https://gw.example.com/v1")).classify(&[]),
        EndpointClass::MustSend,
        "third-party gateway starts high and probes"
    );
    assert_eq!(
        EndpointInfo::new("openai", Some("http://127.0.0.1:8080"))
            .classify(&["127.0.0.1:8080".to_owned()]),
        EndpointClass::Omittable,
        "explicitly trusted hosts may omit"
    );
    assert_eq!(
        EndpointInfo::new("openai", Some("https://api.openai.com.evil.io/v1")).classify(&[]),
        EndpointClass::MustSend,
        "suffix match is anchored on a dot"
    );
}


#[test]
fn cache_key_is_stable_and_credential_free() {
    let a = EndpointInfo::new("openai", Some("https://gw.example.com/v1/?key=sk-1#x"));
    let b = EndpointInfo::new("OpenAI", Some("https://GW.example.com/v1/?key=sk-2"));
    assert_eq!(a.cache_key("m-1"), b.cache_key("m-1"));
    assert_ne!(a.cache_key("m-1"), a.cache_key("m-2"));
    assert_ne!(a.cache_key("m-1"), EndpointInfo::new("openai", None).cache_key("m-1"));
    assert_eq!(a.endpoint_hash().len(), 32);
    assert!(!a.cache_key("m-1").contains("sk-"));
}

#[test]
fn output_limit_bodies_yield_the_declared_bound() {
    let declared = [
        ("max_tokens must be <= 12288", 12288),
        (
            "max_tokens: 32768 > 8192, which is the maximum allowed number of output tokens",
            8192,
        ),
        (
            "This model supports at most 16384 completion tokens, whereas you provided 500000",
            16384,
        ),
        ("Invalid max_tokens: must be no greater than 20,000 for this model", 20000),
        ("max_tokens must be between 1 and 4096", 4096),
        ("Invalid max_tokens value. Allowed range: [16, 24576]", 24576),
        ("the maximum value for max_tokens is 16384", 16384),
    ];
    for (text, bound) in declared {
        assert_eq!(
            rejection(400, text, Some(32_768)),
            Some(Rejection::OutputLimit { declared: Some(bound) }),
            "text: {text}"
        );
    }

    // An output-cap rejection that names no number falls back to halving.
    for text in [
        "Invalid max_tokens value, please refer to the model documentation for valid ranges",
        "your max_tokens of 32768 is too large",
    ] {
        assert_eq!(
            rejection(400, text, Some(32_768)),
            Some(Rejection::OutputLimit { declared: None }),
            "text: {text}"
        );
    }

    // Unrelated client errors and other statuses are not ceiling business.
    assert_eq!(
        rejection(400, "Unsupported parameter: 'temperature' is not supported with this model.", Some(32_768)),
        None
    );
    assert_eq!(
        rejection(400, "max_tokens must be <= 12288", None),
        Some(Rejection::OutputLimit { declared: Some(12288) }),
        "a bound is readable even when the field was omitted"
    );
    assert_eq!(rejection(500, "max_tokens must be <= 12288", Some(32_768)), None);
    assert_eq!(rejection(429, "max_tokens too large", Some(32_768)), None);
}

#[test]
fn http_402_credit_output_limit_retries_transiently_without_poisoning_cache() {
    // 1. OpenRouter-style 402 with explicit affordable max_tokens classifies as CreditOutputLimit
    let body = r#"{"error":{"message":"This request requires more credits, or fewer max_tokens. You requested up to 64000 tokens, but can only afford 9518. To increase, visit https://openrouter.ai/settings/credits","code":402,"metadata":{"previous_errors":[{"code":402,"message":"You requested up to 64000 tokens, but can only afford 8075."}]}}}"#;
    assert_eq!(
        rejection(402, body, Some(64_000)),
        Some(Rejection::CreditOutputLimit { declared: 9_518 })
    );

    // 2. Empty/near-empty account or generic 402 balance exhaustion must NOT be treated as clampable
    assert_eq!(
        rejection(
            402,
            "This request requires more credits, or fewer max_tokens. You requested up to 64000 tokens, but can only afford 0.",
            Some(64_000)
        ),
        None
    );
    assert_eq!(
        rejection(
            402,
            "This request requires more credits, or fewer max_tokens. You requested up to 64000 tokens, but can only afford 256.",
            Some(64_000)
        ),
        None
    );
    assert_eq!(
        rejection(402, "Insufficient balance; please top up your account.", Some(64_000)),
        None
    );

    // 3. Ceiling manager retries once with declared affordable cap WITHOUT persisting hard_cap
    let ceiling = isolated(OutputCeilingPolicy::default());
    let endpoint = EndpointInfo::new("openai", Some("http://127.0.0.1:18082/v1"));
    let mut req = plain_request("z-ai/glm-5.3", "hi");
    req.reasoning_effort = Some(ReasoningEffort::High);
    let plan = ceiling.plan(&req, &endpoint);
    assert_eq!(plan.max_tokens, Some(TIER_REASONING_TOKENS));

    let mut budget = super::ProbeBudget::new(2);
    let facts = super::RejectionFacts {
        http_status: Some(402),
        text: body.to_owned(),
        truncated_tool_calls: None,
        usage: (0, 0),
        estimated_input_tokens: None,
    };
    let action = ceiling.on_rejection(&plan, &facts, &mut budget);
    let retry_plan = match action {
        super::RejectionAction::Retry(p) => p,
        other => panic!("expected Retry(9518), got {other:?}"),
    };
    assert_eq!(retry_plan.max_tokens, Some(9_518));
    assert_eq!(retry_plan.hard_cap, None);

    // Next fresh request must NOT be permanently pinned to 9518 in learned cache
    let fresh = ceiling.plan(&req, &endpoint);
    assert_eq!(fresh.max_tokens, Some(TIER_REASONING_TOKENS));
    assert_eq!(fresh.source, CeilingSource::Tier);

    // Once probe budget is exhausted on 402, PassThrough surfaces normal [tier:402] failover
    let body2 = "This request requires more credits, or fewer max_tokens. You requested up to 9518 tokens, but can only afford 6056.";
    let facts2 = super::RejectionFacts {
        http_status: Some(402),
        text: body2.to_owned(),
        truncated_tool_calls: None,
        usage: (0, 0),
        estimated_input_tokens: None,
    };
    let action2 = ceiling.on_rejection(&retry_plan, &facts2, &mut budget);
    let retry_plan2 = match action2 {
        super::RejectionAction::Retry(p) => p,
        other => panic!("expected 2nd Retry(6056), got {other:?}"),
    };
    assert_eq!(retry_plan2.max_tokens, Some(6_056));

    let body3 = "This request requires more credits, or fewer max_tokens. You requested up to 6056 tokens, but can only afford 4096.";
    let facts3 = super::RejectionFacts {
        http_status: Some(402),
        text: body3.to_owned(),
        truncated_tool_calls: None,
        usage: (0, 0),
        estimated_input_tokens: None,
    };
    assert_eq!(
        ceiling.on_rejection(&retry_plan2, &facts3, &mut budget),
        super::RejectionAction::PassThrough,
        "exhausted 402 probe budget must pass through to [tier:402] failover"
    );
}


#[test]
fn context_window_errors_are_told_apart_from_output_caps() {
    assert_eq!(
        rejection(
            400,
            "This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens.",
            Some(32_768)
        ),
        Some(Rejection::ContextLength { window: Some(128000), input_tokens: Some(130000) })
    );
    // Anthropic mentions max_tokens in its context error; it is still a window problem.
    assert_eq!(
        rejection(
            400,
            "input length and `max_tokens` exceed context limit: 195000 + 64000 > 200000",
            Some(64_000)
        ),
        Some(Rejection::ContextLength { window: Some(200000), input_tokens: Some(195000) })
    );
    assert_eq!(
        rejection(
            400,
            "This model's maximum context length is 32768 tokens. However, you requested 33792 tokens (1024 in the messages, 32768 in the completion).",
            Some(32_768)
        ),
        Some(Rejection::ContextLength { window: Some(32768), input_tokens: Some(1024) })
    );
    assert_eq!(
        rejection(400, r#"{"error":{"code":"context_length_exceeded"}}"#, Some(8)),
        Some(Rejection::ContextLength { window: None, input_tokens: None })
    );
    // Strata / local gateway messages put prompt tokens right after "context window:" before
    // stating the actual window; RE_WINDOW must capture the true window (32768), never prompt (32935).
    assert_eq!(
        rejection(
            400,
            "request exceeds the context window: prompt (32935 tokens) leaves no room to answer in the context (32768); requests are never truncated",
            Some(32_768)
        ),
        Some(Rejection::ContextLength { window: Some(32768), input_tokens: Some(32935) })
    );
    assert_eq!(
        rejection(
            400,
            "request exceeds the context window: the prompt (31923 tokens) leaves 837 of the 32768-token context, fewer than the 1024 an answer needs",
            Some(32_768)
        ),
        Some(Rejection::ContextLength { window: Some(32768), input_tokens: Some(31923) })
    );
    assert_eq!(
        rejection(
            400,
            "request exceeds the context window: prompt (32935 tokens)",
            Some(32_768)
        ),
        Some(Rejection::ContextLength { window: None, input_tokens: Some(32935) })
    );
}


#[test]
fn truncated_tool_call_detection_covers_protocol_shapes() {
    let openai = json!({"choices": [{"finish_reason": "length", "message": {"tool_calls": [
        {"id": "call_1", "type": "function", "function": {"name": "write", "arguments": "{\"path\":"}}
    ]}}]});
    assert_eq!(
        truncated_tool_calls(&openai),
        Some(vec![TruncatedCall { call_id: "call_1".to_owned(), name: "write".to_owned() }])
    );
    let anthropic = json!({"stop_reason": "max_tokens", "content": [
        {"type": "text", "text": "partial"},
        {"type": "tool_use", "id": "toolu_9", "name": "edit", "input": {}}
    ]});
    assert_eq!(
        truncated_tool_calls(&anthropic),
        Some(vec![TruncatedCall { call_id: "toolu_9".to_owned(), name: "edit".to_owned() }])
    );
    let responses = json!({"incomplete_details": {"reason": "max_output_tokens"}, "output": [
        {"type": "function_call", "call_id": "fc_1", "name": "edit"}
    ]});
    assert_eq!(truncated_tool_calls(&responses).map(|c| c[0].call_id.clone()), Some("fc_1".to_owned()));
    let gemini = json!({"candidates": [{"finishReason": "MAX_TOKENS", "content": {"parts": [
        {"functionCall": {"name": "read"}}
    ]}}]});
    assert_eq!(truncated_tool_calls(&gemini).map(|c| c[0].name.clone()), Some("read".to_owned()));

    // A complete tool call, or plain text cut short, is not a truncated call.
    assert!(truncated_tool_calls(&json!({"choices": [{"finish_reason": "tool_calls", "message": {"tool_calls": [{"id": "c", "function": {"name": "read"}}]}}]})).is_none());
    assert!(truncated_tool_calls(&json!({"choices": [{"finish_reason": "length", "message": {"content": "cut"}}]})).is_none());
}


#[test]
fn usage_is_read_from_openai_and_anthropic_bodies() {
    assert_eq!(usage_from_body(&json!({"usage": {"prompt_tokens": 120, "completion_tokens": 30}})), (120, 30));
    assert_eq!(usage_from_body(&json!({"usage": {"input_tokens": 100, "output_tokens": 64000}})), (100, 64000));
    assert_eq!(usage_from_body(&json!({})), (0, 0));
}

fn plain_request(model: &str, content: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: String::new(),
        messages: vec![ChatMessage::user(content.to_owned())],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

fn isolated(policy: OutputCeilingPolicy) -> OutputCeiling {
    OutputCeiling::isolated(policy, LearnedLimitCache::in_memory(DEFAULT_TTL))
}

#[test]
fn funnel_prefers_explicit_then_learned_then_protocol_defaults() {
    let gateway = EndpointInfo::new("openai", Some("https://gw.example.com/v1"));
    let ceiling = isolated(OutputCeilingPolicy::default());
    let req = plain_request("mystery-coder-v9", "hi");
    let plan = ceiling.plan(&req, &gateway);
    assert_eq!(plan.source, CeilingSource::Tier);
    assert_eq!(plan.max_tokens, Some(TIER_DEFAULT_TOKENS));

    // High reasoning effort starts one tier up; a thinking budget lifts the floor.
    let mut high = req.clone();
    high.reasoning_effort = Some(ReasoningEffort::Max);
    assert_eq!(ceiling.plan(&high, &gateway).max_tokens, Some(TIER_REASONING_TOKENS));
    let budgeted = probe_start_tier(Some(ReasoningEffort::High), Some(200_000));
    assert_eq!(budgeted, 200_000 + REASONING_OUTPUT_RESERVE_TOKENS);

    // P1 wins over everything, and `0` means auto.
    let mut explicit = req.clone();
    explicit.max_tokens = Some(7_000);
    let p1 = ceiling.plan(&explicit, &gateway);
    assert_eq!((p1.source, p1.max_tokens), (CeilingSource::Explicit, Some(7_000)));
    explicit.max_tokens = Some(0);
    assert_eq!(ceiling.plan(&explicit, &gateway).source, CeilingSource::Tier);

    // P2: a learned record beats the tier.
    ceiling.record(&plan, 12_288, Some(12_288), LearnSource::Http400Declared);
    let p2 = ceiling.plan(&req, &gateway);
    assert_eq!((p2.source, p2.max_tokens, p2.hard_cap), (CeilingSource::Learned, Some(12_288), Some(12_288)));

    // P3: first-party endpoints omit the field.
    let official = EndpointInfo::new("openai", None);
    let p3 = ceiling.plan(&req, &official);
    assert_eq!((p3.source, p3.max_tokens), (CeilingSource::Omitted, None));
}

#[test]
fn unknown_model_rejection_is_retried_and_reloaded_from_disk() {
    let directory = tempfile::tempdir().unwrap();
    let cache = || LearnedLimitCache::open(directory.path(), DEFAULT_TTL);
    let endpoint = EndpointInfo::new("openai", Some("https://gw.example.com/v1"));
    let request = plain_request("unlisted-text-model", "Local fixture");
    let ceiling = OutputCeiling::isolated(OutputCeilingPolicy::default(), cache());
    let first = ceiling.plan(&request, &endpoint);
    assert_eq!(first.max_tokens, Some(TIER_DEFAULT_TOKENS));
    let action = ceiling.on_rejection(
        &first,
        &super::RejectionFacts {
            http_status: Some(400),
            text: "max_tokens must be <= 12288".to_owned(),
            truncated_tool_calls: None,
            usage: (0, 0),
            estimated_input_tokens: None,
        },
        &mut super::ProbeBudget::new(3),
    );
    assert!(matches!(action, super::RejectionAction::Retry(plan) if plan.max_tokens == Some(12_288)));
    assert!(directory.path().join(super::LEARNED_LIMITS_FILE).is_file());
    let reopened = OutputCeiling::isolated(OutputCeilingPolicy::default(), cache());
    let reused = reopened.plan(&request, &endpoint);
    assert_eq!((reused.source, reused.max_tokens), (CeilingSource::Learned, Some(12_288)));
}

#[test]
fn probe_and_raise_math_is_monotonic_and_bounded() {
    assert_eq!(next_probe_value(32_768, Some(12_288)), Some(12_288));
    assert_eq!(next_probe_value(32_768, None), Some(16_384));
    assert_eq!(next_probe_value(8_192, None), Some(4_096));
    assert_eq!(next_probe_value(4_096, None), None, "floor reached");
    assert_eq!(next_probe_value(8_192, Some(8_192)), Some(4_096), "a declared bound must be below the rejected value");

    assert_eq!(next_raise_tier(32_768, None), Some(64_000));
    assert_eq!(next_raise_tier(64_000, None), Some(128_000));
    assert_eq!(next_raise_tier(128_000, None), None, "top tier");
    assert_eq!(next_raise_tier(16_384, Some(24_575)), Some(24_575), "capped by the known wall");
    assert_eq!(next_raise_tier(24_575, Some(24_575)), None, "already at the wall");
}

#[test]
fn headroom_clamp_follows_the_reserved_window_formula() {
    assert_eq!(headroom_tokens(200_000, 192_000), 6_976);
    assert_eq!(clamp_to_headroom(32_768, Some(200_000), 192_000), (6_976, true));
    assert_eq!(clamp_to_headroom(4_096, Some(200_000), 192_000), (4_096, false));
    assert_eq!(clamp_to_headroom(32_768, None, 192_000), (32_768, false), "unknown window: no clamp");
    assert_eq!(clamp_to_headroom(32_768, Some(2_000), 5_000), (1_024, true), "never below the minimum");
}

#[test]
fn token_estimate_is_conservative_and_deterministic() {
    let base = estimate_input_tokens(&plain_request("m", ""));
    assert_eq!(base, 2, "framing only");
    // One ASCII char is a quarter token; CJK characters weigh four times as much.
    let ascii = estimate_input_tokens(&plain_request("m", &"a".repeat(768_000 - 8)));
    assert_eq!(ascii, 192_000);
    let cjk = estimate_input_tokens(&plain_request("m", &"中".repeat(100)));
    assert_eq!(cjk, 102);
}

#[test]
fn token_estimate_counts_unicode_width_and_dense_ascii() {
    let estimate = |text: &str| estimate_input_tokens(&plain_request("m", &text.repeat(40)));
    assert_eq!(estimate("a"), 12);
    assert_eq!(estimate("1"), 22);
    assert_eq!(estimate("é"), 32);
    assert_eq!(estimate("文"), 42);
    assert_eq!(estimate("💻"), 82);
    assert!(estimate("{\"x\":123}") > estimate("some words"));
}

#[test]
fn token_estimate_counts_tool_arguments_results_and_effective_schemas() {
    let mut request = plain_request("m", "");
    let baseline = estimate_input_tokens(&request);
    request.static_system_prefix = "系统".repeat(100);
    assert_eq!(estimate_input_tokens(&request), baseline + 200);

    let call = ToolCallId::from_string("call-123");
    let repeated = "漢字💻\"\n".repeat(100);
    request.messages.push(ChatMessage::assistant_tool_calls(
        "",
        vec![ToolCallSpec::new(call.clone(), "check", json!({"input": &repeated}))],
    ));
    let with_arguments = estimate_input_tokens(&request);
    assert!(with_arguments > baseline + 600);
    request.messages.push(ChatMessage::tool_result(call, "check", json!(&repeated).to_string()));
    let with_result = estimate_input_tokens(&request);
    assert!(with_result > with_arguments + 400);

    request.tools.push(
        ToolSpec::new(
            "check",
            "Check the input",
            [("description".to_owned(), json!(&repeated))].into(),
        )
        .with_deferred(true),
    );
    assert_eq!(estimate_input_tokens(&request), with_result);
    request.visible_tool_mask = Some(["check".to_owned()].into());
    assert!(estimate_input_tokens(&request) > with_result + 400);
}

#[test]
fn truncated_calls_are_replaced_by_the_structured_hint() {
    let plan = isolated(OutputCeilingPolicy::default()).plan(
        &plain_request("m", "hi"),
        &EndpointInfo::new("openai", Some("https://gw.example.com/v1")),
    );
    let mut resp = LlmResponse {
        model: "m".to_owned(),
        content: "{\"path\":\"a.txt\",\"content\":\"abc".to_owned(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from("call_1"),
            name: "write".to_owned(),
            arguments: Value::String("{\"path\":\"a.txt".to_owned()),
            opaque_state: None,
        }],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Length,
        opaque_state: None,
    };
    isolated(OutputCeilingPolicy::default()).observe_response(&plan, &mut resp);
    assert_eq!(resp.tool_calls[0].name, "write");
    assert_eq!(resp.tool_calls[0].arguments, json!({ TRUNCATED_TOOL_ARG_KEY: true }));
    assert!(resp.content.starts_with("[output_ceiling:truncated]\n"));
    assert!(resp.content.contains("output_limit_tokens=32768"));
    assert!(resp.content.contains("tools=write"));
    assert!(resp.content.contains("raised_to=64000"));
    assert_eq!(resp.finish_reason, FinishReason::Length);

    resp.tool_calls.clear();
    resp.content = "Partial answer.".to_owned();
    isolated(OutputCeilingPolicy::default()).observe_response(&plan, &mut resp);
    assert!(resp.content.starts_with("Partial answer."));
    assert!(resp.content.contains("Response truncated at the model's output limit"));
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn leading_number_in_rejection_body_does_not_underflow() {
    assert_eq!(
        super::declared_output_bound("4096 exceeds max_tokens; limit is 2048", 8192),
        Some(2048)
    );
    assert_eq!(
        super::declared_output_bound("4096 max_tokens rejected", 8192),
        None
    );
}

#[test]
fn stale_learned_context_window_is_cleared_when_live_response_exceeds_it() {
    let endpoint = EndpointInfo::new("openai", Some("http://127.0.0.1:18082/v1"));
    let ceiling = isolated(OutputCeilingPolicy::default());
    let req = plain_request("local-qwen", &"a".repeat(160_000));
    let initial = ceiling.plan(&req, &endpoint);
    assert_eq!(initial.max_tokens, Some(TIER_DEFAULT_TOKENS));

    // Teach a 32K context window via a 400 rejection.
    let mut budget = super::ProbeBudget::new(2);
    let _ = ceiling.on_rejection(
        &initial,
        &super::RejectionFacts {
            http_status: Some(400),
            text: "request exceeds the context window: prompt (32935 tokens) leaves no room to answer in the context (32768)".to_owned(),
            truncated_tool_calls: None,
            usage: (0, 0),
            estimated_input_tokens: Some(32_935),
        },
        &mut budget,
    );
    let clamped = ceiling.plan(&req, &endpoint);
    assert_eq!(clamped.context_window, Some(32_768));
    assert_eq!(clamped.max_tokens, Some(1_024));

    // Once the local server's window is raised and accepts 45K input tokens, observing the
    // response clears the stale 32K context_window so subsequent plans stop clamping to 1024.
    let mut live_ok = LlmResponse {
        model: "local-qwen".to_owned(),
        content: "ok".to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage {
            input_tokens: 45_000,
            output_tokens: 400,
            ..TokenUsage::default()
        },
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    ceiling.observe_response(&clamped, &mut live_ok);

    let healed = ceiling.plan(&req, &endpoint);
    assert_eq!(healed.context_window, None);
    assert_eq!(healed.max_tokens, Some(TIER_DEFAULT_TOKENS));
    assert!(!healed.clamped);
}
