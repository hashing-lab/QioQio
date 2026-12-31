//! Unit and mock-HTTP wire tests for `MinEffortFloorScope`, `thinking_budget_tokens`
//! capability fallback, and end-to-end `effort_wire` observation attribution.

use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    ChatMessage, LlmProvider, LlmRequest, LlmStreamChunk, ReasoningEffort, ToolSpec,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::config::{
    AnthropicEffortRelayMode, EndpointOverride, GenaiProviderConfig, MinEffortFloorScope,
    ModelWireOverride, RoleBudgetTokens, scope_thinking_budget_tokens,
};
use super::request_map::{clamp_min_effort, should_preserve_wrapup_tools, to_genai_options};
use super::GenaiLlmProvider;
use crate::reasoning_guard::{
    ReasoningCallHook, ReasoningEndedBy, ReasoningGuardTier, ReasoningPhaseGuardConfig,
    ReasoningPhaseGuardProvider, scope_reasoning_call_hook, scope_reasoning_guard_tier,
};
use crate::reasoning_repetition::RepetitionDetectorConfig;

async fn read_http_request_body(stream: &mut tokio::net::TcpStream) -> Value {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = stream.read(&mut tmp).await.expect("read http request");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let headers = String::from_utf8_lossy(&buf[..pos]);
            for line in headers.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        if let Some(end) = header_end
            && buf.len() >= end + content_len
        {
            break;
        }
    }
    let start = header_end.expect("http headers complete");
    serde_json::from_slice(&buf[start..start + content_len]).expect("request JSON body")
}

async fn spawn_recording_http_server(
    responses: Vec<(&'static str, &'static str, &'static str)>,
) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut captured = Vec::with_capacity(responses.len());
        for (status, content_type, body) in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req_json = read_http_request_body(&mut stream).await;
            captured.push(req_json);
            let raw = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(raw.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        }
        captured
    });
    (format!("http://{addr}/v1/"), handle)
}

fn anthropic_json_reply(text: &str) -> &'static str {
    match text {
        "ok-1" => {
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"custom-m","content":[{"type":"text","text":"ok-1"}],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":5}}"#
        }
        "ok-2" => {
            r#"{"id":"msg_2","type":"message","role":"assistant","model":"custom-m","content":[{"type":"text","text":"ok-2"}],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":5}}"#
        }
        _ => {
            r#"{"id":"msg_3","type":"message","role":"assistant","model":"custom-m","content":[{"type":"text","text":"ok-3"}],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":5}}"#
        }
    }
}

fn make_request(model: &str, effort: ReasoningEffort, with_tool: bool) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "FROZEN_PREFIX".to_owned(),
        messages: vec![ChatMessage::user("hello")],
        tools: if with_tool {
            vec![ToolSpec::new("run_tool", "Run tool", Default::default())]
        } else {
            Vec::new()
        },
        visible_tool_mask: None,
        reasoning_effort: Some(effort),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: Some(5_000),
    }
}

#[test]
fn clamp_min_effort_and_options_respect_tool_turns_scope_and_minimal_bypass() {
    // ToolTurns + empty tools leaves Low unclamped.
    assert_eq!(
        clamp_min_effort(
            ReasoningEffort::Low,
            Some(ReasoningEffort::Medium),
            MinEffortFloorScope::ToolTurns,
            false,
        ),
        ReasoningEffort::Low
    );
    // ToolTurns + tool-bearing clamps Low up to Medium.
    assert_eq!(
        clamp_min_effort(
            ReasoningEffort::Low,
            Some(ReasoningEffort::Medium),
            MinEffortFloorScope::ToolTurns,
            true,
        ),
        ReasoningEffort::Medium
    );
    // Minimal salvage ALWAYS bypasses floor, even with tools present.
    assert_eq!(
        clamp_min_effort(
            ReasoningEffort::Minimal,
            Some(ReasoningEffort::High),
            MinEffortFloorScope::ToolTurns,
            true,
        ),
        ReasoningEffort::Minimal
    );
    // All (default) clamps tool-less turns too (backward compat).
    assert_eq!(
        clamp_min_effort(
            ReasoningEffort::Low,
            Some(ReasoningEffort::Medium),
            MinEffortFloorScope::All,
            false,
        ),
        ReasoningEffort::Medium
    );

    // Masking all tools via `visible_tool_mask = Some(empty)` also counts as tool-less.
    let cfg = GenaiProviderConfig::new("anthropic")
        .with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort)
        .with_model_wire_overrides(vec![ModelWireOverride {
            model_pattern: "custom-*".to_owned(),
            min_reasoning_effort: Some(ReasoningEffort::Medium),
            max_reasoning_effort: None,
            min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
            anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
            thinking_budget_tokens: None,
        }]);
    let mut masked_wrapup = make_request("custom-v1", ReasoningEffort::Low, true);
    masked_wrapup.visible_tool_mask = Some(BTreeSet::new());
    let built = to_genai_options(&masked_wrapup, &cfg, false, None, true, false, true, true);
    assert_eq!(built.wire_effort_label.as_deref(), Some("low"));
    assert!(!built.sent_budget_tokens);
    assert!(!built.sent_tool_choice_none);

    // Even when `preserve_wrapup_tools = true` keeps `tools` on the wire for KV-cache preservation,
    // `has_tools` for `MinEffortFloorScope::ToolTurns` still sees empty effective tools -> stays low.
    let built_preserved = to_genai_options(&masked_wrapup, &cfg, false, None, true, true, true, true);
    assert_eq!(built_preserved.wire_effort_label.as_deref(), Some("low"));
    assert!(built_preserved.sent_tool_choice_none);
}

#[tokio::test]
async fn wire_medium_effort_400_latches_off_and_retries_with_high() {
    let reject_body = r#"{"type":"error","error":{"type":"invalid_request_error","code":"1210","message":"[1210][该模型始终思考，不支持关闭思考；请使用 low、high 或 max。][req-1]"},"request_id":"req-1"}"#;
    let (base_url, server) = spawn_recording_http_server(vec![
        ("400 Bad Request", "application/json", reject_body),
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
        ("200 OK", "application/json", anthropic_json_reply("ok-2")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic")
            .with_endpoint(
                EndpointOverride::new()
                    .with_adapter_kind("anthropic")
                    .with_base_url(base_url)
                    .with_api_key("test-key"),
            )
            .with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort),
    )
    .unwrap();

    // First call sends `medium` -> gets 400 -> transparently retries with `high` and succeeds!
    let r1 = provider
        .complete(make_request("custom-reasoning-v5", ReasoningEffort::Medium, true))
        .await
        .expect("medium-effort 400 must self-heal to high");
    assert_eq!(r1.content, "ok-1");

    // Second call remembers `medium_effort_supported = false` and sends `high` immediately!
    let r2 = provider
        .complete(make_request("custom-reasoning-v5", ReasoningEffort::Medium, true))
        .await
        .expect("subsequent call must use latched high effort immediately");
    assert_eq!(r2.content, "ok-2");

    let recorded = server.await.unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[0].pointer("/output_config/effort"),
        Some(&serde_json::json!("medium"))
    );
    assert_eq!(
        recorded[1].pointer("/output_config/effort"),
        Some(&serde_json::json!("high"))
    );
    assert_eq!(
        recorded[2].pointer("/output_config/effort"),
        Some(&serde_json::json!("high"))
    );
}

#[tokio::test]
async fn wire_min_effort_floor_scope_tool_turns_keeps_wrapup_low_and_clamps_tool_turns() {
    let (base_url, server) = spawn_recording_http_server(vec![
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
        ("200 OK", "application/json", anthropic_json_reply("ok-2")),
        ("200 OK", "application/json", anthropic_json_reply("ok-3")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_adapter_kind("anthropic")
                    .with_api_key("test-key"),
            )
            .with_model_wire_overrides(vec![ModelWireOverride {
                model_pattern: "custom-*".to_owned(),
                min_reasoning_effort: Some(ReasoningEffort::Medium),
                max_reasoning_effort: None,
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                thinking_budget_tokens: None,
            }]),
    )
    .unwrap();

    // 1. Empty tools (WrapUp) + Low -> stays "low" on wire.
    provider
        .complete(make_request("custom-m", ReasoningEffort::Low, false))
        .await
        .unwrap();
    // 2. Tool-bearing + Low -> clamps to "medium" on wire.
    provider
        .complete(make_request("custom-m", ReasoningEffort::Low, true))
        .await
        .unwrap();
    // 3. Tool-bearing + Minimal (salvage) -> bypasses floor -> "low" on wire.
    provider
        .complete(make_request("custom-m", ReasoningEffort::Minimal, true))
        .await
        .unwrap();

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["output_config"]["effort"], "low");
    assert_eq!(bodies[1]["output_config"]["effort"], "medium");
    assert_eq!(bodies[2]["output_config"]["effort"], "low");
}

#[tokio::test]
async fn budget_tokens_capability_fallback_latches_and_retries_once_on_complete() {
    let (base_url, server) = spawn_recording_http_server(vec![
        (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"type":"invalid_request_error","message":"thinking.budget_tokens is not supported for this model"}}"#,
        ),
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
        ("200 OK", "application/json", anthropic_json_reply("ok-2")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_adapter_kind("anthropic")
                    .with_api_key("test-key"),
            )
            .with_model_wire_overrides(vec![ModelWireOverride {
                model_pattern: "custom-*".to_owned(),
                min_reasoning_effort: Some(ReasoningEffort::Medium),
                max_reasoning_effort: None,
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                thinking_budget_tokens: Some(RoleBudgetTokens {
                    wrapup: Some(1024),
                    ..Default::default()
                }),
            }]),
    )
    .unwrap();

    assert!(provider.budget_tokens_supported());

    // First call sends thinking.budget_tokens=1024 -> 400 -> latches off & retries effort-only -> succeeds!
    let resp1 = scope_reasoning_guard_tier(
        ReasoningGuardTier::WrapUp,
        provider.complete(make_request("custom-m", ReasoningEffort::Low, false)),
    )
    .await
    .expect("automatic effort-only fallback retry must succeed");
    assert_eq!(resp1.content, "ok-1");
    assert!(
        !provider.budget_tokens_supported(),
        "provider must latch budget_tokens_supported=false for the remainder of the run"
    );

    // Second call skips budget_tokens immediately (zero extra 400 round-trips).
    let resp2 = scope_reasoning_guard_tier(
        ReasoningGuardTier::WrapUp,
        provider.complete(make_request("custom-m", ReasoningEffort::Low, false)),
    )
    .await
    .expect("subsequent call must succeed directly with effort-only");
    assert_eq!(resp2.content, "ok-2");

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["thinking"]["budget_tokens"], 1024);
    assert_eq!(bodies[0]["output_config"]["effort"], "low");
    assert!(
        bodies[1].pointer("/thinking/budget_tokens").is_none(),
        "retry body must omit thinking.budget_tokens, got: {}",
        bodies[1]
    );
    assert_eq!(bodies[1]["output_config"]["effort"], "low");
    assert!(
        bodies[2].pointer("/thinking/budget_tokens").is_none(),
        "subsequent body must omit thinking.budget_tokens once latched off, got: {}",
        bodies[2]
    );
    assert_eq!(bodies[2]["output_config"]["effort"], "low");
}

#[tokio::test]
async fn budget_tokens_fallback_on_stream_and_wire_effort_flows_to_observation() {
    let sse_ok = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"custom-m\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":500,\"cache_read_input_tokens\":320,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"abcd思考\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let (base_url, server) = spawn_recording_http_server(vec![
        (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"type":"invalid_request_error","message":"unsupported parameter: budget_tokens"}}"#,
        ),
        ("200 OK", "text/event-stream", sse_ok),
    ])
    .await;

    let genai = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("custom-anthropic")
                .with_endpoint(
                    EndpointOverride::new()
                        .with_base_url(base_url)
                        .with_adapter_kind("anthropic")
                        .with_api_key("test-key"),
                )
                .with_model_wire_overrides(vec![ModelWireOverride {
                    model_pattern: "custom-*".to_owned(),
                    min_reasoning_effort: Some(ReasoningEffort::Medium),
                    max_reasoning_effort: None,
                    min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                    anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                    thinking_budget_tokens: None,
                }]),
        )
        .unwrap(),
    );

    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&genai) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            scope_thinking_budget_tokens(
                2048,
                guard.stream(make_request("custom-m", ReasoningEffort::Low, true)),
            ),
        ),
    )
    .await
    .expect("stream must recover via effort-only fallback");

    let mut final_text = String::new();
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_text = resp.content;
        }
    }
    assert_eq!(final_text, "done");
    assert!(!genai.budget_tokens_supported());

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["thinking"]["budget_tokens"], 2048);
    assert_eq!(bodies[0]["output_config"]["effort"], "medium");
    assert!(bodies[1].pointer("/thinking/budget_tokens").is_none());
    assert_eq!(bodies[1]["output_config"]["effort"], "medium");

    let obs = hook
        .latest_observation()
        .expect("guarded stream must record ReasoningObservation");
    assert_eq!(obs.tier, ReasoningGuardTier::Probe);
    assert_eq!(obs.chars, 6); // "abcd思考"
    assert_eq!(obs.est_tokens, 3); // 4/4 + 2
    assert!((obs.cjk_ratio - (2.0_f32 / 6.0_f32)).abs() < 1e-4);
    assert_eq!(obs.ended_by, ReasoningEndedBy::Substantive);
    assert_eq!(
        obs.effort_wire.as_deref(),
        Some("medium"),
        "observation must capture post-clamp wire effort"
    );
    assert_eq!(obs.cache_read_tokens, Some(320));
}

#[tokio::test]
async fn should_preserve_wrapup_tools_only_activates_for_masked_wrapup_turns() {
    let mut wrapup_req = make_request("custom-m", ReasoningEffort::Low, true);
    wrapup_req.visible_tool_mask = Some(BTreeSet::new());

    // Scoped WrapUp tier activates tool preservation when allowed.
    let active = scope_reasoning_guard_tier(ReasoningGuardTier::WrapUp, async {
        (
            should_preserve_wrapup_tools(&wrapup_req, true),
            should_preserve_wrapup_tools(&wrapup_req, false),
        )
    })
    .await;
    assert!(active.0);
    assert!(!active.1);

    // Unscoped Minimal/Zero masked turn also classifies as WrapUp.
    let mut minimal_wrapup = make_request("custom-m", ReasoningEffort::Minimal, true);
    minimal_wrapup.visible_tool_mask = Some(BTreeSet::new());
    assert!(should_preserve_wrapup_tools(&minimal_wrapup, true));

    // Synthesizer / Council requests with masked tools MUST NOT keep worker tools on the wire.
    let mut synth_req = make_request("custom-m", ReasoningEffort::High, true);
    synth_req.visible_tool_mask = Some(BTreeSet::new());
    let synth_active = scope_reasoning_guard_tier(ReasoningGuardTier::Synthesizer, async {
        should_preserve_wrapup_tools(&synth_req, true)
    })
    .await;
    assert!(!synth_active);
    assert!(!should_preserve_wrapup_tools(&synth_req, true));

    // Unmasked normal worker turn MUST NOT send tool_choice=none even under WrapUp scope.
    let normal_req = make_request("custom-m", ReasoningEffort::Medium, true);
    assert!(!should_preserve_wrapup_tools(&normal_req, true));
}

#[tokio::test]
async fn wrapup_preserves_tools_with_tool_choice_none_and_falls_back_on_400_anthropic() {
    let (base_url, server) = spawn_recording_http_server(vec![
        (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"type":"invalid_request_error","message":"tool_choice type none is not supported with thinking"}}"#,
        ),
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
        ("200 OK", "application/json", anthropic_json_reply("ok-2")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_adapter_kind("anthropic")
                    .with_api_key("test-key"),
            )
            .with_model_wire_overrides(vec![ModelWireOverride {
                model_pattern: "custom-*".to_owned(),
                min_reasoning_effort: Some(ReasoningEffort::Medium),
                max_reasoning_effort: None,
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                thinking_budget_tokens: None,
            }]),
    )
    .unwrap();

    assert!(provider.wrapup_tool_choice_none_supported());

    let make_wrapup = || {
        let mut req = make_request("custom-m", ReasoningEffort::Low, true);
        req.visible_tool_mask = Some(BTreeSet::new());
        req
    };

    // 1. First WrapUp sends tools + tool_choice={"type":"none"} -> 400 -> latches off & retries without tools.
    let resp1 = scope_reasoning_guard_tier(
        ReasoningGuardTier::WrapUp,
        provider.complete(make_wrapup()),
    )
    .await
    .expect("WrapUp must recover automatically when gateway rejects tool_choice=none");
    assert_eq!(resp1.content, "ok-1");
    assert!(
        !provider.wrapup_tool_choice_none_supported(),
        "provider must latch wrapup_tool_choice_none_supported=false after HTTP 400 rejection"
    );

    // 2. Subsequent WrapUp directly omits tools and tool_choice (zero extra 400 round-trips).
    let resp2 = scope_reasoning_guard_tier(
        ReasoningGuardTier::WrapUp,
        provider.complete(make_wrapup()),
    )
    .await
    .expect("subsequent WrapUp must succeed directly");
    assert_eq!(resp2.content, "ok-2");

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 3);
    assert!(
        bodies[0]["tools"].as_array().is_some_and(|a| a.len() == 1),
        "initial WrapUp attempt must preserve worker tools for KV-cache, got: {}",
        bodies[0]
    );
    assert_eq!(bodies[0]["tool_choice"]["type"], "none");
    assert_eq!(bodies[0]["output_config"]["effort"], "low");

    assert!(
        bodies[1].get("tools").is_none()
            || bodies[1]["tools"].as_array().is_some_and(Vec::is_empty),
        "fallback retry must strip tools, got: {}",
        bodies[1]
    );
    assert!(bodies[1].get("tool_choice").is_none());
    assert_eq!(bodies[1]["output_config"]["effort"], "low");

    assert!(
        bodies[2].get("tools").is_none()
            || bodies[2]["tools"].as_array().is_some_and(Vec::is_empty),
        "latched WrapUp must omit tools directly, got: {}",
        bodies[2]
    );
    assert!(bodies[2].get("tool_choice").is_none());
}

#[tokio::test]
async fn wrapup_preserves_tools_with_string_tool_choice_none_on_openai_wire() {
    let openai_ok = r#"{"id":"chatcmpl-1","object":"chat.completion","created":1700000000,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":"summary-ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110}}"#;
    let (base_url, server) = spawn_recording_http_server(vec![
        ("200 OK", "application/json", openai_ok),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-openai").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_adapter_kind("openai")
                .with_api_key("test-key"),
        ),
    )
    .unwrap();

    let mut req = make_request("deepseek-chat", ReasoningEffort::Low, true);
    req.visible_tool_mask = Some(BTreeSet::new());

    let resp = scope_reasoning_guard_tier(ReasoningGuardTier::WrapUp, provider.complete(req))
        .await
        .unwrap();
    assert_eq!(resp.content, "summary-ok");
    assert!(provider.wrapup_tool_choice_none_supported());

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0]["tools"].as_array().is_some_and(|a| a.len() == 1),
        "OpenAI/DeepSeek WrapUp must preserve tools on wire, got: {}",
        bodies[0]
    );
    assert_eq!(bodies[0]["tool_choice"], "none");
}

#[tokio::test]
async fn anthropic_wire_preserves_paired_thinking_and_strips_orphaned_legacy_signatures() {
    use qioqio_core::{Role, ToolCallId, ToolCallSpec};
    use serde_json::json;

    let (base_url, server) = spawn_recording_http_server(vec![
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_adapter_kind("anthropic")
                .with_api_key("test-key"),
        ),
    )
    .unwrap();

    // Message 1: legacy resumed assistant turn where tool_call has orphaned thought_signatures
    // but reasoning_content and message opaque_state were not persisted.
    let legacy_call = ToolCallSpec {
        call_id: ToolCallId::from_string("toolu_legacy"),
        name: "run_tool".to_owned(),
        arguments: json!({"x": 1}),
        opaque_state: Some(json!({"thought_signatures": ["sig_orphaned_legacy"]})),
    };
    let legacy_asst = ChatMessage::assistant_tool_calls("", vec![legacy_call]);

    // Message 2: post-fix resumed assistant turn with full paired genai_v parts + reasoning_content.
    let paired_call = ToolCallSpec {
        call_id: ToolCallId::from_string("toolu_paired"),
        name: "run_tool".to_owned(),
        arguments: json!({"x": 2}),
        opaque_state: Some(json!({"thought_signatures": ["sig_paired_ok"]})),
    };
    let paired_asst = ChatMessage {
        role: Role::Assistant,
        content: String::new(),
        tool_call_id: None,
        tool_name: None,
        tool_calls: vec![paired_call],
        reasoning_content: Some("Paired reasoning step".to_owned()),
        opaque_state: Some(json!({
            "genai_v": 1,
            "parts": [
                {"ThoughtSignature": "sig_paired_ok"},
                {"ReasoningContent": "Paired reasoning step"},
                {
                    "ToolCall": {
                        "call_id": "toolu_paired",
                        "fn_name": "run_tool",
                        "fn_arguments": {"x": 2},
                        "thought_signatures": ["sig_paired_ok"]
                    }
                }
            ],
            "response_id": "msg_prev"
        })),
    };

    let mut req = make_request("claude-sonnet-4-5", ReasoningEffort::High, true);
    req.messages = vec![
        ChatMessage::user("start"),
        legacy_asst,
        ChatMessage::tool_result(ToolCallId::from_string("toolu_legacy"), "run_tool", "res1"),
        paired_asst,
        ChatMessage::tool_result(ToolCallId::from_string("toolu_paired"), "run_tool", "res2"),
    ];

    // Verify mapped GenaiMessage directly has zero orphaned signatures on legacy turn
    // (preventing `genai` Anthropic adapter's unpaired reasoning/signature warning).
    let mapped = super::request_map::map_messages_for_anthropic(&req.messages);
    assert!(
        !mapped[1].content.contains_thought_signature(),
        "legacy unpaired assistant turn must strip orphaned turn thought signatures"
    );
    assert!(
        mapped[1]
            .content
            .tool_calls()
            .into_iter()
            .all(|tc| tc.thought_signatures.is_none()),
        "legacy unpaired assistant turn must strip orphaned tool_call thought_signatures"
    );
    assert!(
        mapped[3].content.contains_thought_signature(),
        "paired resumed assistant turn must retain thought signatures"
    );

    let resp = provider.complete(req).await.unwrap();
    assert_eq!(resp.content, "ok-1");

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 1);
    let msgs = bodies[0]["messages"].as_array().unwrap();

    // Legacy assistant message (index 1): tool_use only, no thinking block and no orphaned sig.
    let legacy_blocks = msgs[1]["content"].as_array().unwrap();
    assert!(
        !legacy_blocks.iter().any(|b| b["type"] == "thinking"),
        "legacy unpaired assistant turn must not emit thinking block: {}",
        msgs[1]
    );
    assert!(
        legacy_blocks.iter().any(|b| b["type"] == "tool_use" && b["id"] == "toolu_legacy"),
        "legacy assistant turn must preserve tool_use: {}",
        msgs[1]
    );

    // Paired assistant message (index 3): preserves thinking block with signature + tool_use.
    let paired_blocks = msgs[3]["content"].as_array().unwrap();
    assert!(
        paired_blocks.iter().any(|b| {
            b["type"] == "thinking"
                && b["thinking"] == "Paired reasoning step"
                && b["signature"] == "sig_paired_ok"
        }),
        "paired resumed assistant turn must preserve thinking+signature block: {}",
        msgs[3]
    );
    assert!(
        paired_blocks.iter().any(|b| b["type"] == "tool_use" && b["id"] == "toolu_paired"),
        "paired resumed assistant turn must preserve tool_use: {}",
        msgs[3]
    );
}

#[test]
fn anthropic_post_compaction_leading_assistant_prepends_user_anchor() {
    use qioqio_core::{ToolCallId, ToolCallSpec};
    use serde_json::json;

    let msgs = vec![
        ChatMessage::system("Compaction summary:\n<authoritative_state>...</authoritative_state>"),
        ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCallSpec::new(
                ToolCallId::from_string("call_1"),
                "bash_pty",
                json!({"command": "ls"}),
            )],
        ),
        ChatMessage::tool_result(ToolCallId::from_string("call_1"), "bash_pty", "ok"),
    ];
    let mapped = super::request_map::map_messages_for_anthropic(&msgs);
    assert_eq!(mapped.len(), 4, "must prepend synthetic user anchor before leading assistant");
    assert_eq!(mapped[0].role, genai::chat::ChatRole::System);
    assert_eq!(mapped[1].role, genai::chat::ChatRole::User);
    assert_eq!(mapped[2].role, genai::chat::ChatRole::Assistant);
    assert_eq!(mapped[3].role, genai::chat::ChatRole::Tool);

    // Normal conversation already starting with User must remain untouched (0 extra messages).
    let normal = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("hello"),
        ChatMessage::assistant("hi"),
    ];
    let mapped_normal = super::request_map::map_messages_for_anthropic(&normal);
    assert_eq!(mapped_normal.len(), 3);
    assert_eq!(mapped_normal[1].role, genai::chat::ChatRole::User);
}

#[tokio::test]
async fn wire_max_effort_ceiling_caps_max_to_high_and_combines_native_thinking_budget() {
    let (base_url, server) = spawn_recording_http_server(vec![
        ("200 OK", "application/json", anthropic_json_reply("ok-1")),
        ("200 OK", "application/json", anthropic_json_reply("ok-2")),
        ("200 OK", "application/json", anthropic_json_reply("ok-3")),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("custom-anthropic")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_adapter_kind("anthropic")
                    .with_api_key("test-key"),
            )
            .with_model_wire_overrides(vec![ModelWireOverride {
                model_pattern: "glm-5*".to_owned(),
                min_reasoning_effort: Some(ReasoningEffort::Medium),
                max_reasoning_effort: Some(ReasoningEffort::High),
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                thinking_budget_tokens: Some(RoleBudgetTokens {
                    probe: Some(10240),
                    focus: Some(16384),
                    wrapup: Some(1024),
                    synthesizer: Some(2048),
                }),
            }]),
    )
    .unwrap();

    // 1. Requested Max on Focus tier -> clamped down to High + thinking.budget_tokens=16384.
    scope_reasoning_guard_tier(
        ReasoningGuardTier::Focus,
        provider.complete(make_request("glm-5.3", ReasoningEffort::Max, true)),
    )
    .await
    .unwrap();

    // 2. Requested Low on Probe tool turn -> clamped up to Medium + thinking.budget_tokens=10240.
    scope_reasoning_guard_tier(
        ReasoningGuardTier::Probe,
        provider.complete(make_request("glm-5.3", ReasoningEffort::Low, true)),
    )
    .await
    .unwrap();

    // 3. Minimal urgent salvage -> bypasses floor/ceiling & budget_tokens cleanly -> "low".
    provider
        .complete(make_request("glm-5.3", ReasoningEffort::Minimal, true))
        .await
        .unwrap();

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["output_config"]["effort"], "high");
    assert_eq!(bodies[0]["thinking"]["budget_tokens"], 16384);
    assert_eq!(bodies[1]["output_config"]["effort"], "medium");
    assert_eq!(bodies[1]["thinking"]["budget_tokens"], 10240);
    assert_eq!(bodies[2]["output_config"]["effort"], "low");
    assert_ne!(
        bodies[2].pointer("/thinking/budget_tokens"),
        Some(&serde_json::json!(16384))
    );
    assert_ne!(
        bodies[2].pointer("/thinking/budget_tokens"),
        Some(&serde_json::json!(10240))
    );
}

#[test]
fn openai_wire_coalesces_plugin_context_onto_trailing_tool_response_without_touching_real_user() {
    use super::request_map::map_messages_for_openai;
    use genai::chat::ChatRole;
    use qioqio_core::{ToolCallId, ToolCallSpec};

    let msgs = vec![
        ChatMessage::user("initial prompt"),
        ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCallSpec {
                call_id: ToolCallId::from("c1"),
                name: "bash_pty".to_owned(),
                arguments: serde_json::json!({"command": "echo hi"}),
                opaque_state: None,
            }],
        ),
        ChatMessage::tool_result(ToolCallId::from("c1"), "bash_pty", "hi"),
        ChatMessage::persisted_plugin_context("m02_imprints", "<skill_imprint>note</skill_imprint>"),
        ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCallSpec {
                call_id: ToolCallId::from("c2"),
                name: "bash_pty".to_owned(),
                arguments: serde_json::json!({"command": "pwd"}),
                opaque_state: None,
            }],
        ),
        ChatMessage::tool_result(ToolCallId::from("c2"), "bash_pty", "/work"),
        ChatMessage::user("real user steer"),
    ];

    let mapped = map_messages_for_openai(&msgs);
    // Expected roles: [User, Assistant, Tool(merged with imprint), Assistant, Tool, User(real steer)]
    assert_eq!(mapped.len(), 6);
    assert!(matches!(mapped[0].role, ChatRole::User));
    assert!(matches!(mapped[1].role, ChatRole::Assistant));
    assert!(matches!(mapped[2].role, ChatRole::Tool));
    let merged_tool = format!("{:?}", mapped[2].content);
    assert!(merged_tool.contains("hi"));
    assert!(merged_tool.contains("<skill_imprint>note</skill_imprint>"));
    assert!(matches!(mapped[3].role, ChatRole::Assistant));
    assert!(matches!(mapped[4].role, ChatRole::Tool));
    assert!(matches!(mapped[5].role, ChatRole::User));
    assert_eq!(mapped[5].content.joined_texts().as_deref(), Some("real user steer"));
}

#[test]
fn anthropic_wire_places_dual_cache_control_breakpoints_on_system_and_trailing_turn() {
    use super::request_map::to_genai_request;
    use genai::chat::{CacheControl, ChatRole};
    use qioqio_core::{ToolCallId, ToolCallSpec};

    let req = LlmRequest {
        model: "claude-sonnet-4-5".to_owned(),
        static_system_prefix: "Static system prefix".to_owned(),
        messages: vec![
            ChatMessage::user("initial prompt"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCallSpec {
                    call_id: ToolCallId::from("c1"),
                    name: "read".to_owned(),
                    arguments: serde_json::json!({"path": "a.txt"}),
                    opaque_state: None,
                }],
            ),
            ChatMessage::tool_result(ToolCallId::from("c1"), "read", "contents"),
        ],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    let chat_req = to_genai_request(&req, false, true, false, Some(CacheControl::Ephemeral));
    assert!(chat_req.system.is_none());
    let sys_msg = chat_req
        .messages
        .iter()
        .find(|m| matches!(m.role, ChatRole::System))
        .expect("static system prefix inserted as System message for explicit cache_control");
    assert!(sys_msg.options.as_ref().and_then(|o| o.cache_control.as_ref()).is_some());
    let last_msg = chat_req.messages.last().unwrap();
    assert!(matches!(last_msg.role, ChatRole::Tool | ChatRole::User));
    assert!(
        last_msg
            .options
            .as_ref()
            .and_then(|o| o.cache_control.as_ref())
            .is_some(),
        "trailing conversation turn must carry rolling Anthropic cache_control breakpoint"
    );
}

#[tokio::test]
async fn web_search_wire_alias_prevents_genai_builtin_hijack_and_round_trips_cleanly() {
    use qioqio_core::{ToolCallId, ToolCallSpec, ToolSpec};
    use serde_json::json;

    let tool_use_reply = r#"{
        "id": "msg_ws_1",
        "type": "message",
        "role": "assistant",
        "model": "deepseek-flash",
        "content": [
            {
                "type": "tool_use",
                "id": "toolu_ws_1",
                "name": "web_search_query",
                "input": { "query": "example project github handler.rs" }
            }
        ],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 120, "output_tokens": 30 }
    }"#;
    let final_reply = anthropic_json_reply("ok-1");

    let (base_url, server) = spawn_recording_http_server(vec![
        ("200 OK", "application/json", tool_use_reply),
        ("200 OK", "application/json", final_reply),
    ])
    .await;

    let provider = GenaiLlmProvider::new(GenaiProviderConfig::new("custom-anthropic").with_endpoint(
        EndpointOverride::new()
            .with_base_url(base_url)
            .with_adapter_kind("anthropic")
            .with_api_key("test-key"),
    ))
    .unwrap();

    let mut schema = std::collections::BTreeMap::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert(
        "properties".to_owned(),
        json!({ "query": { "type": "string" } }),
    );
    schema.insert("required".to_owned(), json!(["query"]));
    let ws_tool = ToolSpec::new("web_search", "Search the public web.", schema);

    let req1 = LlmRequest {
        model: "deepseek-flash".to_owned(),
        static_system_prefix: "System".to_owned(),
        messages: vec![ChatMessage::user("search something")],
        tools: vec![ws_tool.clone()],
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: Some(1024),
        timeout_ms: None,
    };

    let resp1 = provider.complete(req1).await.expect("turn 1 ok");
    assert_eq!(resp1.tool_calls.len(), 1);
    assert_eq!(
        resp1.tool_calls[0].name, "web_search",
        "wire alias must decode back to canonical 'web_search' tool name"
    );

    let req2 = LlmRequest {
        model: "deepseek-flash".to_owned(),
        static_system_prefix: "System".to_owned(),
        messages: vec![
            ChatMessage::user("search something"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCallSpec {
                    call_id: ToolCallId::from("toolu_ws_1"),
                    name: "web_search".to_owned(),
                    arguments: json!({ "query": "example project github handler.rs" }),
                    opaque_state: None,
                }],
            ),
            ChatMessage::tool_result(
                ToolCallId::from("toolu_ws_1"),
                "web_search",
                "=== Full Search Findings ===\nResult body",
            ),
        ],
        tools: vec![ws_tool],
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: Some(1024),
        timeout_ms: None,
    };
    let resp2 = provider.complete(req2).await.expect("turn 2 ok");
    assert_eq!(resp2.content, "ok-1");

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 2);

    // 1. Outgoing Anthropic tool schema MUST NOT be rewritten to builtin `web_search_20250305`.
    let sent_tool = &bodies[0]["tools"][0];
    assert_eq!(sent_tool["name"], "web_search_query");
    assert!(
        sent_tool.get("type").is_none(),
        "genai must NOT inject builtin server tool 'type' field: {sent_tool}"
    );
    assert_eq!(sent_tool["input_schema"]["type"], "object");

    // 2. Follow-up assistant tool_use history MUST carry matching wire alias `web_search_query`.
    let hist_tool_use = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap()["content"][0]
        .clone();
    assert_eq!(hist_tool_use["type"], "tool_use");
    assert_eq!(hist_tool_use["name"], "web_search_query");
}

#[tokio::test]
async fn minimal_salvage_uses_wrapup_thinking_budget_when_configured() {
    let ok_body = r#"{"id":"msg_1","type":"message","role":"assistant","model":"glm-5.3","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":2}}"#;
    let (base_url, server) =
        spawn_recording_http_server(vec![("200 OK", "application/json", ok_body)]).await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("glm-salvage")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_adapter_kind("anthropic")
                    .with_api_key("test-key"),
            )
            .with_model_wire_overrides(vec![ModelWireOverride {
                model_pattern: "glm-5*".to_owned(),
                min_reasoning_effort: Some(ReasoningEffort::Medium),
                max_reasoning_effort: Some(ReasoningEffort::High),
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
                thinking_budget_tokens: Some(RoleBudgetTokens {
                    probe: Some(10_240),
                    focus: Some(16_384),
                    wrapup: Some(1_024),
                    synthesizer: Some(2_048),
                }),
            }]),
    )
    .unwrap();

    // Even inside a Focus thinking-budget scope (16384), Minimal salvage MUST use wrapup (1024)
    // instead of inheriting 16384 or omitting thinking.budget_tokens completely.
    let mut req = make_request("glm-5.3", ReasoningEffort::Minimal, true);
    req.max_tokens = Some(8192);
    scope_thinking_budget_tokens(16_384, provider.complete(req))
        .await
        .expect("salvage complete ok");

    let bodies = server.await.unwrap();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["output_config"]["effort"], "low");
    assert_eq!(bodies[0]["thinking"]["budget_tokens"], 1024);
}

#[tokio::test]
async fn wire_salvage_force_tool_use_emits_required_and_skips_when_anthropic_thinking_active() {
    // 1. OpenAI-compatible endpoint receives `tool_choice: "required"` during forced salvage.
    let oai_cfg = GenaiProviderConfig::new("openai");
    let oai_req = make_request("gpt-5", ReasoningEffort::Minimal, true);
    let built_oai = crate::reasoning_guard_obs::scope_force_tool_use(true, async {
        to_genai_options(&oai_req, &oai_cfg, true, None, true, false, true, true)
    })
    .await;
    assert!(built_oai.sent_tool_choice_required);

    // 2. Anthropic endpoint with active thinking skips forced `tool_choice` to avoid API 400.
    let anth_cfg = GenaiProviderConfig::new("anthropic")
        .with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort)
        .with_model_wire_overrides(vec![ModelWireOverride {
            model_pattern: "glm-5*".to_owned(),
            min_reasoning_effort: Some(ReasoningEffort::Low),
            max_reasoning_effort: Some(ReasoningEffort::High),
            min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
            anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
            thinking_budget_tokens: Some(RoleBudgetTokens {
                wrapup: Some(1024),
                ..RoleBudgetTokens::default()
            }),
        }]);
    let anth_req = make_request("glm-5.3", ReasoningEffort::Minimal, true);
    let built_anth = crate::reasoning_guard_obs::scope_force_tool_use(true, async {
        to_genai_options(&anth_req, &anth_cfg, true, Some(4096), true, false, true, true)
    })
    .await;
    assert!(!built_anth.sent_tool_choice_required);
}

#[test]
fn openai_wire_strips_prior_turn_unsigned_reasoning_while_preserving_current_turn() {
    use super::request_map::map_messages_for_openai;
    use qioqio_core::{Role, ToolCallId, ToolCallSpec};
    use serde_json::json;

    let prior_asst = ChatMessage {
        role: Role::Assistant,
        content: "prior reply".to_owned(),
        tool_call_id: None,
        tool_name: None,
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from("c_old"),
            name: "read".to_owned(),
            arguments: json!({"path": "old.txt"}),
            opaque_state: None,
        }],
        reasoning_content: Some("OLD_LOOP_REASONING ".repeat(500)),
        opaque_state: Some(json!({
            "genai_v": 1,
            "parts": [
                {"ReasoningContent": "OLD_OPAQUE_REASONING"},
                {"Text": "prior reply"},
                {
                    "ToolCall": {
                        "call_id": "c_old",
                        "fn_name": "read",
                        "fn_arguments": {"path": "old.txt"}
                    }
                }
            ],
            "response_id": "chatcmpl_old"
        })),
    };
    let current_asst = ChatMessage {
        role: Role::Assistant,
        content: String::new(),
        tool_call_id: None,
        tool_name: None,
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from("c_cur"),
            name: "read".to_owned(),
            arguments: json!({"path": "new.txt"}),
            opaque_state: None,
        }],
        reasoning_content: Some("CURRENT_TURN_INTERLEAVED_REASONING".to_owned()),
        opaque_state: None,
    };

    let msgs = vec![
        ChatMessage::user("turn 1"),
        prior_asst,
        ChatMessage::tool_result(ToolCallId::from("c_old"), "read", "old contents"),
        ChatMessage::user("turn 2"),
        current_asst,
        ChatMessage::tool_result(ToolCallId::from("c_cur"), "read", "new contents"),
        ChatMessage::persisted_plugin_context("cli_introspection", "synthetic note"),
    ];

    let mapped = map_messages_for_openai(&msgs);
    // [User(turn 1), Asst(prior), Tool(old), User(turn 2), Asst(current), Tool(new + plugin_context)]
    assert_eq!(mapped.len(), 6);
    assert!(
        mapped[1].content.joined_reasoning_content().is_none(),
        "prior completed user turn must strip unsigned reasoning_content on OpenAI wire"
    );
    assert_eq!(
        mapped[1].content.joined_texts().as_deref(),
        Some("prior reply"),
        "prior turn substantive content must remain intact"
    );
    assert_eq!(
        mapped[4].content.joined_reasoning_content().as_deref(),
        Some("CURRENT_TURN_INTERLEAVED_REASONING"),
        "current user turn must preserve intra-turn reasoning_content even with trailing plugin_context"
    );
}
