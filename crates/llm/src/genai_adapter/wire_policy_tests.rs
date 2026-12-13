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
use super::request_map::{clamp_min_effort, to_genai_options};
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
            min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
            anthropic_effort_relay: Some(AnthropicEffortRelayMode::OutputConfigEffort),
            thinking_budget_tokens: None,
        }]);
    let mut masked_wrapup = make_request("custom-v1", ReasoningEffort::Low, true);
    masked_wrapup.visible_tool_mask = Some(BTreeSet::new());
    let built = to_genai_options(&masked_wrapup, &cfg, false, None, true);
    assert_eq!(built.wire_effort_label.as_deref(), Some("low"));
    assert!(!built.sent_budget_tokens);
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
