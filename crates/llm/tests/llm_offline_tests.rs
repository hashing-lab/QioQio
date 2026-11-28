use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{
    CacheHint, CacheMode, ChatMessage, CoreError, FinishReason, HookStage, LlmProvider,
    LlmRequest, LlmResponse, LlmStreamChunk, ReasoningEffort, Role, TokenUsage, ToolCallId,
    ToolCallSpec, ToolSpec,
};
use qioqio_llm::{
    EndpointOverride, ExecutionPhase, FailoverConfig, FailoverProviderPool, FailoverTarget,
    GenaiLlmProvider, GenaiProviderConfig, MockLlmProvider, PrefixStabilityGuard,
    ReasoningSandwich, ReasoningSandwichConfig, ReasoningSandwichProvider,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn base_request(model: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "You are a deterministic test harness.".to_owned(),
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

fn tool_with_unordered_schema(name: &str, reverse_keys: bool) -> ToolSpec {
    let mut inner = serde_json::Map::new();
    let mut props = serde_json::Map::new();
    if reverse_keys {
        inner.insert("z_flag".to_owned(), json!({"type": "boolean"}));
        inner.insert("a_path".to_owned(), json!({"type": "string"}));
        props.insert("nested".to_owned(), Value::Object(inner));
        props.insert("alpha".to_owned(), json!({"type": "integer"}));
    } else {
        inner.insert("a_path".to_owned(), json!({"type": "string"}));
        inner.insert("z_flag".to_owned(), json!({"type": "boolean"}));
        props.insert("alpha".to_owned(), json!({"type": "integer"}));
        props.insert("nested".to_owned(), Value::Object(inner));
    }

    let mut schema = BTreeMap::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(props));
    ToolSpec::new(name, format!("Tool {name}"), schema)
}

#[derive(Debug)]
struct CapturedHttpRequest {
    path: String,
    body: Value,
}

async fn spawn_mock_http_server(
    responses: Vec<(&'static str, String)>,
) -> (String, Arc<Mutex<Vec<CapturedHttpRequest>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        for (content_type, body_str) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end;
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    header_end = buf.len();
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }

            let headers_str = String::from_utf8_lossy(&buf[..header_end]);
            let first_line = headers_str.lines().next().unwrap_or_default();
            let path = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();

            let content_len = headers_str
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        val.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);

            while buf.len() < header_end + content_len {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }

            let body_slice = &buf[header_end..buf.len().min(header_end + content_len)];
            let json_body: Value =
                serde_json::from_slice(body_slice).unwrap_or_else(|_| json!({}));
            captured_clone
                .lock()
                .unwrap()
                .push(CapturedHttpRequest { path, body: json_body });

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                body_str.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });

    (format!("http://{addr}/"), captured, handle)
}

#[tokio::test]
async fn mock_llm_provider_fifo_stream_and_exhaustion() {
    let mock = MockLlmProvider::new("mock-1");
    mock.push_text("first");
    mock.push_tool_calls(
        "calling tool",
        vec![ToolCallSpec::new(
            ToolCallId::from("call_1"),
            "read",
            json!({"path": "Cargo.toml"}),
        )],
    );
    mock.push_stream_chunks(vec![
        Ok(LlmStreamChunk::ReasoningDelta("hmm ".to_owned())),
        Ok(LlmStreamChunk::TextDelta("done".to_owned())),
        Ok(LlmStreamChunk::Done(LlmResponse {
            model: "mock-model".to_owned(),
            content: "done".to_owned(),
            reasoning_content: Some("hmm ".to_owned()),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })),
    ]);
    mock.push_rate_limit("slow down");

    assert_eq!(mock.remaining_responses(), 4);

    let r1 = mock.complete(base_request("m")).await.unwrap();
    assert_eq!(r1.content, "first");

    let r2 = mock.complete(base_request("m")).await.unwrap();
    assert_eq!(r2.finish_reason, FinishReason::ToolCalls);
    assert_eq!(r2.tool_calls[0].name, "read");

    let mut stream = mock.stream(base_request("m")).await.unwrap();
    let mut chunks = Vec::new();
    while let Some(item) = stream.recv().await {
        chunks.push(item.unwrap());
    }
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0], LlmStreamChunk::ReasoningDelta("hmm ".to_owned()));
    assert_eq!(chunks[1], LlmStreamChunk::TextDelta("done".to_owned()));

    let err = mock.complete(base_request("m")).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[transient:429]")));

    let exhausted = mock.complete(base_request("m")).await.unwrap_err();
    assert!(matches!(exhausted, CoreError::Model(m) if m.contains("exhausted")));
    assert_eq!(mock.request_count(), 5);
    assert_eq!(mock.recorded_requests().len(), 5);
}

#[tokio::test]
async fn prefix_stability_guard_enforces_kv_cache_discipline() {
    let mock = Arc::new(MockLlmProvider::new("mock-prefix"));
    for _ in 0..4 {
        mock.push_text("ok");
    }
    let guard = PrefixStabilityGuard::new(mock.clone());

    let t_a = tool_with_unordered_schema("alpha", false);
    let t_b = tool_with_unordered_schema("beta", false);

    let mut req1 = base_request("m");
    req1.tools = vec![t_a.clone(), t_b.clone()];
    guard.complete(req1.clone()).await.unwrap();
    let baseline = guard.baseline_hash().unwrap();

    // Changing visible_tool_mask is permitted.
    let mut req2 = req1.clone();
    req2.visible_tool_mask = Some(BTreeSet::from(["alpha".to_owned()]));
    guard.complete(req2).await.unwrap();
    assert_eq!(guard.baseline_hash().as_deref(), Some(baseline.as_str()));

    // Opposite JSON key insertion order under serde_json/preserve_order produces identical hash.
    let mut req3 = req1.clone();
    req3.tools = vec![
        tool_with_unordered_schema("alpha", true),
        tool_with_unordered_schema("beta", true),
    ];
    guard.complete(req3).await.unwrap();

    // Mutating static_system_prefix fails closed.
    let mut req_bad_prefix = req1.clone();
    req_bad_prefix.static_system_prefix = "Dynamic timestamp 12:34:56".to_owned();
    let err = guard.complete(req_bad_prefix).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("static_system_prefix mutated")));

    // Reordering tools fails closed (even in stream).
    let mut req_reordered = req1.clone();
    req_reordered.tools = vec![t_b, t_a];
    let err = guard.stream(req_reordered).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("tool list order")));

    // Adding or mutating a tool fails closed.
    let mut req_mutated = req1;
    req_mutated.tools[0].description = "changed".to_owned();
    let err = guard.complete(req_mutated).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("tool definition/schema mutated")));

    // Only the 3 valid calls reached the inner provider.
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn prefix_stability_guard_reset_advances_epoch_and_re_establishes_baseline() {
    let mock = Arc::new(MockLlmProvider::new("mock-prefix-reset"));
    for _ in 0..3 {
        mock.push_text("ok");
    }
    let guard = PrefixStabilityGuard::new(mock.clone());
    assert_eq!(guard.epoch(), 0);

    let t_a = tool_with_unordered_schema("alpha", false);
    let t_b = tool_with_unordered_schema("beta", false);

    let mut req1 = base_request("m");
    req1.tools = vec![t_a.clone()];
    guard.complete(req1.clone()).await.unwrap();
    let hash1 = guard.baseline_hash().unwrap();

    // Mutating prefix/tools fails before reset.
    let mut req2 = base_request("m");
    req2.static_system_prefix = "New prompt prefix after settings change".to_owned();
    req2.tools = vec![t_a, t_b];
    let err = guard.complete(req2.clone()).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("static_system_prefix mutated")));

    // Reset clears baseline and increments epoch.
    guard.reset();
    assert_eq!(guard.epoch(), 1);
    assert!(guard.baseline_hash().is_none());

    // Mutated request now succeeds as the new baseline.
    guard.complete(req2.clone()).await.unwrap();
    let hash2 = guard.baseline_hash().unwrap();
    assert_ne!(hash1, hash2);

    // Subsequent matching request succeeds.
    guard.complete(req2).await.unwrap();
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn reasoning_sandwich_maps_phases_and_roles() {
    let cfg = ReasoningSandwichConfig::default().with_execute_effort(ReasoningEffort::Low);
    assert_eq!(
        ReasoningSandwich::effort_for(ExecutionPhase::Plan, &cfg),
        ReasoningEffort::High
    );
    assert_eq!(
        ReasoningSandwich::effort_for(ExecutionPhase::Execute, &cfg),
        ReasoningEffort::Low
    );
    assert_eq!(
        ReasoningSandwich::effort_for(ExecutionPhase::Verify, &cfg),
        ReasoningEffort::High
    );

    assert_eq!(ReasoningSandwich::phase_from_role("planner"), ExecutionPhase::Plan);
    assert_eq!(ReasoningSandwich::phase_from_role("worker"), ExecutionPhase::Execute);
    assert_eq!(ReasoningSandwich::phase_from_role("critic"), ExecutionPhase::Verify);

    let mock = Arc::new(MockLlmProvider::new("mock-reasoning"));
    mock.push_text("p");
    mock.push_text("e");
    mock.push_text("v");

    let provider = ReasoningSandwichProvider::new(mock.clone(), cfg, ExecutionPhase::Plan);
    provider.complete(base_request("m")).await.unwrap();
    provider.set_phase(ExecutionPhase::Execute);
    provider.complete(base_request("m")).await.unwrap();
    provider.set_phase(ExecutionPhase::Verify);
    provider.complete(base_request("m")).await.unwrap();

    let recorded = mock.recorded_requests();
    assert_eq!(recorded[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(recorded[1].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(recorded[2].reasoning_effort, Some(ReasoningEffort::High));
}

#[tokio::test(start_paused = true)]
async fn failover_provider_pool_cooldown_and_recovery() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));

    // Call 1: primary returns 429 -> fails over to backup, puts primary in 30s cooldown.
    primary.push_rate_limit("rpm exceeded");
    backup.push_text("from backup 1");

    // Call 2 (within cooldown): primary is skipped completely -> backup handles directly.
    backup.push_text("from backup 2");

    // Call 3 (after advancing 31s): primary has recovered!
    primary.push_text("from primary recovered");

    let pool = FailoverProviderPool::new(
        "pool-1",
        vec![
            FailoverTarget::new(primary.clone()).with_model_override("primary-model"),
            FailoverTarget::new(backup.clone()).with_model_override("backup-model"),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();

    let r1 = pool.complete(base_request("req-model")).await.unwrap();
    assert_eq!(r1.content, "from backup 1");
    assert!(pool.is_in_cooldown(0));
    assert!(!pool.is_in_cooldown(1));

    let r2 = pool.complete(base_request("req-model")).await.unwrap();
    assert_eq!(r2.content, "from backup 2");
    assert_eq!(primary.request_count(), 1);
    assert_eq!(backup.request_count(), 2);
    assert_eq!(backup.recorded_requests()[0].model, "backup-model");

    // Advance past 30s cooldown -> primary is attempted again and succeeds.
    tokio::time::advance(Duration::from_secs(31)).await;
    let r3 = pool.complete(base_request("req-model")).await.unwrap();
    assert_eq!(r3.content, "from primary recovered");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(primary.request_count(), 2);
    assert_eq!(primary.recorded_requests()[1].model, "primary-model");

    // Non-failover errors (SafetyViolation / Cancelled / permanent 4xx) must NOT fail over.
    primary.push_error(CoreError::SafetyViolation("blocked".to_owned()));
    let err = pool.complete(base_request("req-model")).await.unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(backup.request_count(), 2);

    primary.push_error(CoreError::HookBlocked {
        stage: HookStage::WrapModelCall,
        plugin_id: "m10".to_owned(),
        reason: "policy".to_owned(),
    });
    let err = pool.complete(base_request("req-model")).await.unwrap_err();
    assert!(matches!(err, CoreError::HookBlocked { .. }));
    assert!(!pool.is_in_cooldown(0));

    // Permanent 4xx does not fail over.
    primary.push_error(CoreError::Model("[permanent:400] bad request".to_owned()));
    let err = pool.complete(base_request("req-model")).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[permanent:400]")));
    assert_eq!(backup.request_count(), 2);

    // All providers in cooldown -> fails fast with [transient:cooldown].
    primary.push_transient_error("503");
    backup.push_transient_error("503");
    let _ = pool.complete(base_request("req-model")).await.unwrap_err();
    assert!(pool.is_in_cooldown(0));
    assert!(pool.is_in_cooldown(1));
    let err = pool.complete(base_request("req-model")).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[transient:cooldown]")));
}

#[tokio::test]
async fn genai_provider_openai_complete_and_stream_offline_http() {
    let complete_body = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "gpt-4o-mini-2024-07-18",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Checking file now.",
                "tool_calls": [{
                    "id": "call_read_1",
                    "type": "function",
                    "function": {
                        "name": "read",
                        "arguments": "{\"path\":\"Cargo.toml\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {
            "prompt_tokens": 120,
            "completion_tokens": 30,
            "total_tokens": 150,
            "prompt_tokens_details": { "cached_tokens": 80 },
            "completion_tokens_details": { "reasoning_tokens": 5 }
        }
    })
    .to_string();

    let sse_stream = [
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"step1 "},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{"content":"Hel"},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{"content":"lo!"},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_2","type":"function","function":{"name":"read","arguments":"{\"pa"}}]},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"lib.rs\"}"}}]},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-2","model":"gpt-4o-mini","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":50,"completion_tokens":15,"total_tokens":65,"prompt_tokens_details":{"cached_tokens":20}}}"#,
        "data: [DONE]",
        "",
    ]
    .join("\n\n");

    let (base_url, captured, server) = spawn_mock_http_server(vec![
        ("application/json", complete_body),
        ("text/event-stream", sse_stream),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("openai-mock").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_api_key("test-key")
                .with_adapter_kind("openai"),
        ),
    )
    .unwrap();

    // Turn 1: complete without tools (verify tools omitted in outgoing JSON) + reasoning/cache.
    let mut req1 = base_request("gpt-4o-mini");
    req1.reasoning_effort = Some(ReasoningEffort::Medium);
    req1.cache_hint = Some(CacheHint {
        mode: CacheMode::Ephemeral,
        cache_key: Some("session-k1".to_owned()),
    });
    let resp1 = provider.complete(req1).await.unwrap();
    assert_eq!(resp1.model, "gpt-4o-mini-2024-07-18");
    assert_eq!(resp1.content, "Checking file now.");
    assert_eq!(resp1.finish_reason, FinishReason::ToolCalls);
    assert_eq!(resp1.usage.input_tokens, 120);
    assert_eq!(resp1.usage.output_tokens, 30);
    assert_eq!(resp1.usage.cached_tokens, 80);
    assert_eq!(resp1.usage.reasoning_tokens, 5);
    assert_eq!(resp1.tool_calls.len(), 1);
    assert_eq!(resp1.tool_calls[0].name, "read");

    // Turn 2: stream with tool schema + tool response.
    let mut req2 = base_request("gpt-4o-mini");
    req2.tools = vec![tool_with_unordered_schema("read", true)];
    req2.messages.push(ChatMessage::assistant_tool_calls(
        resp1.content.clone(),
        resp1.tool_calls.clone(),
    ));
    req2.messages.push(ChatMessage::tool_result(
        ToolCallId::from("call_read_1"),
        "read",
        "file contents",
    ));

    let mut stream = provider.stream(req2).await.unwrap();
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut args_accum = String::new();
    let mut done_resp: Option<LlmResponse> = None;

    while let Some(item) = stream.recv().await {
        match item.unwrap() {
            LlmStreamChunk::TextDelta(t) => text.push_str(&t),
            LlmStreamChunk::ReasoningDelta(r) => reasoning.push_str(&r),
            LlmStreamChunk::ToolCallDelta {
                arguments_delta, ..
            } => args_accum.push_str(&arguments_delta),
            LlmStreamChunk::Done(resp) => done_resp = Some(resp),
        }
    }

    assert_eq!(text, "Hello!");
    assert_eq!(reasoning, "step1 ");
    assert_eq!(args_accum, r#"{"path":"lib.rs"}"#);
    let done = done_resp.expect("Done chunk");
    assert_eq!(done.usage.cached_tokens, 20);
    assert_eq!(done.tool_calls.len(), 1);
    assert_eq!(done.tool_calls[0].call_id.as_str(), "call_2");

    server.await.unwrap();

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].path.contains("chat/completions"));
    // Request 1 had empty tools -> tools key omitted completely.
    assert!(reqs[0].body.get("tools").is_none());
    assert_eq!(reqs[0].body.get("prompt_cache_key"), Some(&json!("session-k1")));

    // Request 2 serialized nested schema keys in canonical sorted order.
    let raw_tool_schema = serde_json::to_string(&reqs[1].body["tools"][0]["function"]["parameters"]).unwrap();
    assert!(raw_tool_schema.contains(r#""a_path":{"type":"string"},"z_flag":{"type":"boolean"}"#));
}

#[tokio::test]
async fn genai_provider_anthropic_opaque_state_roundtrip_offline_http() {
    let turn1_body = json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5",
        "stop_reason": "tool_use",
        "content": [
            {
                "type": "thinking",
                "thinking": "Analyzing request",
                "signature": "sig_think_1"
            },
            {
                "type": "redacted_thinking",
                "data": "opaque_redacted_blob"
            },
            {
                "type": "tool_use",
                "id": "toolu_1",
                "name": "read",
                "input": {"path": "README.md"}
            }
        ],
        "usage": {
            "input_tokens": 100,
            "output_tokens": 40,
            "cache_creation_input_tokens": 60,
            "cache_read_input_tokens": 30
        }
    })
    .to_string();

    let turn2_body = json!({
        "id": "msg_2",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5",
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": "All done."}],
        "usage": {"input_tokens": 180, "output_tokens": 12}
    })
    .to_string();

    let (base_url, captured, server) = spawn_mock_http_server(vec![
        ("application/json", turn1_body),
        ("application/json", turn2_body),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("anthropic-mock").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_api_key("test-anthropic-key")
                .with_adapter_kind("anthropic"),
        ),
    )
    .unwrap();

    let mut req1 = base_request("claude-sonnet-4-5");
    req1.tools = vec![tool_with_unordered_schema("read", false)];
    req1.cache_hint = Some(CacheHint {
        mode: CacheMode::Ephemeral5m,
        cache_key: None,
    });
    let resp1 = provider.complete(req1.clone()).await.unwrap();
    assert_eq!(resp1.usage.cache_creation_tokens, 60);
    assert_eq!(resp1.usage.cached_tokens, 30);
    assert!(resp1.opaque_state.is_some());

    // Replay assistant message with opaque_state + tool result on Turn 2.
    let mut assistant_msg =
        ChatMessage::assistant_tool_calls(resp1.content.clone(), resp1.tool_calls.clone());
    assistant_msg.reasoning_content = resp1.reasoning_content.clone();
    assistant_msg.opaque_state = resp1.opaque_state.clone();

    let mut req2 = req1;
    req2.messages.push(assistant_msg);
    req2.messages.push(ChatMessage::tool_result(
        ToolCallId::from("toolu_1"),
        "read",
        "readme text",
    ));
    let resp2 = provider.complete(req2).await.unwrap();
    assert_eq!(resp2.content, "All done.");

    server.await.unwrap();

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    // Verify Turn 2 preserved thinking + signature + redacted_thinking + tool_use in exact order!
    let assistant_content = reqs[1].body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(assistant_content[0]["type"], "thinking");
    assert_eq!(assistant_content[0]["signature"], "sig_think_1");
    assert_eq!(assistant_content[1]["type"], "redacted_thinking");
    assert_eq!(assistant_content[1]["data"], "opaque_redacted_blob");
    assert_eq!(assistant_content[2]["type"], "tool_use");
    assert_eq!(assistant_content[2]["id"], "toolu_1");
}

#[tokio::test]
async fn genai_provider_gemini_thought_signature_and_fn_name_offline_http() {
    let turn1_body = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    {
                        "functionCall": {
                            "name": "read",
                            "args": {"path": "main.rs"}
                        },
                        "thoughtSignature": "gem_sig_abc"
                    }
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 40,
            "candidatesTokenCount": 10,
            "thoughtsTokenCount": 7,
            "totalTokenCount": 57
        }
    })
    .to_string();

    let turn2_body = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{"text": "Gemini done."}]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 60,
            "candidatesTokenCount": 8,
            "totalTokenCount": 68
        }
    })
    .to_string();

    let (base_url, captured, server) = spawn_mock_http_server(vec![
        ("application/json", turn1_body),
        ("application/json", turn2_body),
    ])
    .await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("gemini-mock").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_api_key("test-gemini-key")
                .with_adapter_kind("gemini"),
        ),
    )
    .unwrap();

    let mut req1 = base_request("gemini-2.5-pro");
    req1.tools = vec![tool_with_unordered_schema("read", false)];
    let resp1 = provider.complete(req1.clone()).await.unwrap();
    assert_eq!(resp1.usage.reasoning_tokens, 7);
    assert_eq!(resp1.tool_calls.len(), 1);
    assert!(resp1.tool_calls[0].opaque_state.is_some());

    // Turn 2: verify functionCall thoughtSignature AND functionResponse.name are forwarded!
    let mut assistant_msg =
        ChatMessage::assistant_tool_calls(resp1.content.clone(), resp1.tool_calls.clone());
    assistant_msg.opaque_state = resp1.opaque_state.clone();
    let call_id = resp1.tool_calls[0].call_id.clone();

    let mut req2 = req1;
    req2.messages.push(assistant_msg);
    req2.messages
        .push(ChatMessage::tool_result(call_id, "read", "fn main() {}"));
    let resp2 = provider.complete(req2).await.unwrap();
    assert_eq!(resp2.content, "Gemini done.");

    server.await.unwrap();

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let model_parts = reqs[1].body["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts[0]["thoughtSignature"], "gem_sig_abc");
    assert_eq!(model_parts[0]["functionCall"]["name"], "read");

    let user_tool_resp_parts = reqs[1].body["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(user_tool_resp_parts[0]["functionResponse"]["name"], "read");
}

#[test]
fn genai_provider_rejects_invalid_adapter_kind_without_network() {
    let err = GenaiLlmProvider::new(
        GenaiProviderConfig::new("bad").with_endpoint(
            EndpointOverride::new()
                .with_base_url("http://127.0.0.1:9999/")
                .with_adapter_kind("nonexistent_adapter"),
        ),
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("unknown genai adapter_kind")));
    let _ = Role::Assistant;
}

async fn spawn_raw_http_server(
    raw_responses: Vec<Vec<u8>>,
    stall_connections: usize,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        for raw in raw_responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut tmp = [0u8; 4096];
            let mut buf = Vec::new();
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = socket.write_all(&raw).await;
            let _ = socket.shutdown().await;
        }
        for _ in 0..stall_connections {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(socket);
        }
    });

    (format!("http://{addr}/"), handle)
}

fn build_http_json_response(status_line: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[tokio::test]
async fn genai_stream_direct_errors_on_http_503_429_timeout_and_premature_eof() {
    let http_503 = build_http_json_response(
        "503 Service Unavailable",
        r#"{"error":{"message":"overloaded","code":503}}"#,
    );
    let http_429 = build_http_json_response(
        "429 Too Many Requests",
        r#"{"error":{"message":"rate limit","code":429}}"#,
    );
    let premature_sse = concat!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n"
    )
    .as_bytes()
    .to_vec();

    let (base_url, server) =
        spawn_raw_http_server(vec![http_503, http_429, premature_sse], 1).await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("openai-err").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_api_key("test-key")
                .with_adapter_kind("openai"),
        ),
    )
    .unwrap();

    // 1. HTTP 503 surfaces directly from stream() (before returning Ok(rx)).
    let err_503 = provider.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        matches!(&err_503, CoreError::Model(m) if m.contains("[transient:503]")),
        "expected [transient:503], got {err_503:?}"
    );

    // 2. HTTP 429 surfaces directly from stream().
    let err_429 = provider.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        matches!(&err_429, CoreError::Model(m) if m.contains("[transient:429]")),
        "expected [transient:429], got {err_429:?}"
    );

    // 3. Premature SSE EOF (HTTP 200 OK without [DONE]) emits [transient:network] on rx.
    let mut eof_rx = provider.stream(base_request("gpt-4o")).await.unwrap();
    let first = eof_rx.recv().await.unwrap().unwrap();
    assert_eq!(first, LlmStreamChunk::TextDelta("hi".to_owned()));
    let second = eof_rx.recv().await.unwrap().unwrap_err();
    assert!(
        matches!(&second, CoreError::Model(m) if m.contains("[transient:network]")),
        "expected [transient:network], got {second:?}"
    );

    // 4. Stalled HTTP handshake times out directly in stream().
    let mut timeout_req = base_request("gpt-4o");
    timeout_req.timeout_ms = Some(100);
    let err_timeout = provider.stream(timeout_req).await.unwrap_err();
    assert!(
        matches!(&err_timeout, CoreError::Model(m) if m.contains("[transient:timeout]")),
        "expected [transient:timeout], got {err_timeout:?}"
    );

    server.await.unwrap();
}

#[tokio::test]
async fn failover_pool_stream_fails_over_on_genai_http_503_429_timeout_and_peek_error() {
    let http_503 = build_http_json_response(
        "503 Service Unavailable",
        r#"{"error":{"message":"overloaded","code":503}}"#,
    );
    let http_429 = build_http_json_response(
        "429 Too Many Requests",
        r#"{"error":{"message":"rate limit","code":429}}"#,
    );
    let http_400 = build_http_json_response(
        "400 Bad Request",
        r#"{"error":{"message":"bad_request","code":400}}"#,
    );

    let (base_url, server) =
        spawn_raw_http_server(vec![http_503, http_429, http_400], 1).await;

    let primary_genai = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("primary-genai").with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_api_key("test-key")
                    .with_adapter_kind("openai"),
            ),
        )
        .unwrap(),
    );

    // 1. HTTP 503 on GenaiLlmProvider fails over to MockLlmProvider and marks cooldown.
    let backup1 = Arc::new(MockLlmProvider::new("backup-1"));
    backup1.push_text("backup after 503");
    let pool1 = FailoverProviderPool::from_providers(
        "pool-503",
        vec![primary_genai.clone(), backup1.clone()],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();
    let mut s1 = pool1.stream(base_request("gpt-4o")).await.unwrap();
    assert!(pool1.is_in_cooldown(0));
    assert!(!pool1.is_in_cooldown(1));
    assert_eq!(
        s1.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after 503".to_owned())
    );

    // 2. HTTP 429 on GenaiLlmProvider fails over to MockLlmProvider.
    let backup2 = Arc::new(MockLlmProvider::new("backup-2"));
    backup2.push_text("backup after 429");
    let pool2 = FailoverProviderPool::from_providers(
        "pool-429",
        vec![primary_genai.clone(), backup2.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut s2 = pool2.stream(base_request("gpt-4o")).await.unwrap();
    assert!(pool2.is_in_cooldown(0));
    assert_eq!(
        s2.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after 429".to_owned())
    );

    // 3. Permanent HTTP 400 on GenaiLlmProvider does NOT fail over and does NOT enter cooldown.
    let backup3 = Arc::new(MockLlmProvider::new("backup-3"));
    backup3.push_text("should not run");
    let pool3 = FailoverProviderPool::from_providers(
        "pool-400",
        vec![primary_genai.clone(), backup3.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    let err_400 = pool3.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(matches!(err_400, CoreError::Model(m) if m.contains("[permanent:400]")));
    assert!(!pool3.is_in_cooldown(0));
    assert_eq!(backup3.request_count(), 0);

    // 4. Stalled handshake timeout on GenaiLlmProvider fails over to MockLlmProvider.
    let backup4 = Arc::new(MockLlmProvider::new("backup-4"));
    backup4.push_text("backup after timeout");
    let pool4 = FailoverProviderPool::from_providers(
        "pool-timeout",
        vec![primary_genai, backup4],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut req_to = base_request("gpt-4o");
    req_to.timeout_ms = Some(100);
    let mut s4 = pool4.stream(req_to).await.unwrap();
    assert!(pool4.is_in_cooldown(0));
    assert_eq!(
        s4.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after timeout".to_owned())
    );

    // 5. Channel-level immediate transient error (peeked via rx.recv()) fails over cleanly,
    //    and empty stream (None) is handled gracefully.
    let mock_primary = Arc::new(MockLlmProvider::new("mock-primary"));
    mock_primary.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:503] delayed channel error".to_owned(),
    ))]);
    mock_primary.push_stream_chunks(vec![]);
    let mock_backup = Arc::new(MockLlmProvider::new("mock-backup"));
    mock_backup.push_text("backup after channel peek");

    let pool_peek = FailoverProviderPool::from_providers(
        "pool-peek",
        vec![mock_primary.clone(), mock_backup],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();
    let mut s5 = pool_peek.stream(base_request("m")).await.unwrap();
    assert!(pool_peek.is_in_cooldown(0));
    assert_eq!(
        s5.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after channel peek".to_owned())
    );

    let pool_empty = FailoverProviderPool::from_providers(
        "pool-empty",
        vec![mock_primary],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut empty_stream = pool_empty.stream(base_request("m")).await.unwrap();
    assert!(empty_stream.recv().await.is_none());

    server.await.unwrap();
}
