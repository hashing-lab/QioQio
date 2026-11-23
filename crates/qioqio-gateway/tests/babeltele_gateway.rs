//! Experimental BabelTele Context Optimizer end-to-end Gateway integration tests.
//!
//! All tests run strictly on loopback (`127.0.0.1`) with zero external network calls:
//! - Mode OFF: byte-identical request/response, zero telemetry attached.
//! - Mode OBSERVE: upstream request untouched, estimated savings & skip reasons recorded.
//! - Mode A (Direct): historical prose compressed into `#BT`, boundaries preserved, SSE intact, cache hits on repeat.
//! - Mode B (Decoder): real direct loopback HTTP Decoder call (`UpstreamDecoderTransport`), SSE reconstruction (`thinking`/`signature`, fenced code, `stop_reason`, `usage`), safe skips, explicit 502 error without raw `#BT`, and gateway loop guard.

mod support;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use qioqio_contract::{BabelTeleMode, ProviderHealth, ProviderProtocol};
use qioqio_gateway::babeltele::{
    BabelTeleContextOptimizer, DecoderError, DecoderRequest, DecoderTransport,
    MockDecoderTransport, UpstreamDecoderTarget, UpstreamDecoderTransport, UserLanguage,
};
use qioqio_gateway::events::CaptureSink;
use qioqio_gateway::flow::{FlowOutcome, FlowRecorder};
use qioqio_gateway::llm::{KeyResolver, LlmGateway, store_provider_key};
use qioqio_gateway::sse::SseDecoder;
use qioqio_gateway::tls::UpstreamTls;
use qioqio_gateway::upstream::UpstreamConnector;
use qioqio_gateway::{Authority, UpstreamRoute};
use qioqio_platform::keychain::FakeKeychain;
use qioqio_policy::{BypassConfig, OrderedRuleStore, ProviderMeta, ProviderRegistry};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use support::{LlmTestSetup, TestEcosystem, target_port_of, test_config, test_identity, wait_for_flow};

#[derive(Clone)]
struct CapturedUpstreamReq {
    _path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

#[derive(Clone)]
struct MockReply {
    status: StatusCode,
    content_type: &'static str,
    content_encoding: Option<&'static str>,
    body: Vec<u8>,
}

impl MockReply {
    fn json(v: Value) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "application/json",
            content_encoding: None,
            body: serde_json::to_vec(&v).unwrap(),
        }
    }

    fn sse(payload: impl Into<Vec<u8>>) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "text/event-stream",
            content_encoding: None,
            body: payload.into(),
        }
    }
}

type HandlerFn =
    dyn Fn(&CapturedUpstreamReq) -> MockReply + Send + Sync + 'static;

#[derive(Clone)]
struct CustomMockService {
    seen: Arc<Mutex<Vec<CapturedUpstreamReq>>>,
    handler: Arc<HandlerFn>,
}

impl Service<http::Request<Incoming>> for CustomMockService {
    type Response = http::Response<support::BoxBody>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: http::Request<Incoming>) -> Self::Future {
        let seen = Arc::clone(&self.seen);
        let handler = Arc::clone(&self.handler);
        Box::pin(async move {
            let path = req.uri().path().to_string();
            let headers = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            let raw = req
                .into_body()
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let captured = CapturedUpstreamReq {
                _path: path,
                headers,
                body,
            };
            seen.lock().unwrap().push(captured.clone());
            let reply = (handler)(&captured);
            let mut builder = http::Response::builder()
                .status(reply.status)
                .header(http::header::CONTENT_TYPE, reply.content_type);
            if let Some(enc) = reply.content_encoding {
                builder = builder.header(http::header::CONTENT_ENCODING, enc);
            }
            let boxed = Full::new(Bytes::from(reply.body))
                .map_err(|e| Box::new(e) as support::BoxError)
                .boxed_unsync();
            Ok(builder.body(boxed).unwrap())
        })
    }
}

async fn spawn_custom_upstream<F>(
    handler: F,
) -> (u16, Arc<Mutex<Vec<CapturedUpstreamReq>>>)
where
    F: Fn(&CapturedUpstreamReq) -> MockReply + Send + Sync + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler: Arc<HandlerFn> = Arc::new(handler);
    let seen_task = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let svc = CustomMockService {
                seen: Arc::clone(&seen_task),
                handler: Arc::clone(&handler),
            };
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (port, seen)
}

async fn spawn_eco(
    optimizer: Arc<BabelTeleContextOptimizer>,
    upstream_port: u16,
) -> (TestEcosystem, Arc<FlowRecorder>) {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let mut providers = ProviderRegistry::empty();
    providers
        .upsert(ProviderMeta {
            id: "mock".to_string(),
            name: "Mock".to_string(),
            base_url: format!("http://127.0.0.1:{upstream_port}"),
            protocol: ProviderProtocol::Anthropic,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Ok,
        })
        .unwrap();

    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(
            qioqio_policy::RoutingRule::from_value(&json!({
                "id": "rule-bt-route",
                "name": "BT route",
                "origin": "custom",
                "order": 10,
                "match": {"endpoint": "ep-local-test", "model": "claude-*"},
                "action": {"kind": "route", "model": "mock-model", "provider": "mock"}
            }))
            .unwrap(),
            0.0,
        )
        .unwrap();

    let fake = FakeKeychain::new();
    store_provider_key(&fake, "mock", "sk-mock-secret").unwrap();
    let llm = Arc::new(LlmGateway::new(KeyResolver::new(Arc::new(fake))));

    let eco = TestEcosystem::spawn_with_llm(
        sink,
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            llm: Some(llm),
            flow: Some(Arc::clone(&recorder)),
            providers: Some(providers),
            rules: Some(rules),
            identity: Some(test_identity()),
            babeltele: Some(optimizer),
        },
    )
    .await;
    (eco, recorder)
}

fn verbose_multi_turn_anthropic_request(stream: bool) -> Value {
    json!({
        "model": "claude-sonnet-4",
        "max_tokens": 512,
        "stream": stream,
        "system": "You are a careful Rust engineer. Keep function signatures exact.",
        "tools": [
            {
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }
        ],
        "messages": [
            {
                "role": "user",
                "content": "你好请问一下，我们前面讨论并确认了 HTTP 重试策略：绝对不要引入任何第三方依赖库，只用标准库；只有 GET 请求可以重试，而且最大退避时间限制为 500 毫秒。非常感谢！"
            },
            {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "收到，这里再确认一下：如果出现 429 或 503 状态码则允许重试。"}
                ]
            },
            {
                "role": "user",
                "content": "请保留如下代码片段，不得修改：\n```rust\npub fn retry_delay_ms(attempt: u32) -> u64 { 100 }\n```"
            },
            {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": "tu_1", "name": "read_file", "input": {"path": "src/lib.rs"}}
                ]
            },
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "tu_1", "content": "status=429 retry-after=2s"}
                ]
            },
            {
                "role": "user",
                "content": "注意不要泄露这个密钥 sk-ant-api03-verysecretvalue12345678，记在备忘里就行。"
            },
            {
                "role": "user",
                "content": "请根据以上确认的规则，输出 `should_retry` 实现说明。非常感谢。"
            }
        ]
    })
}

#[tokio::test]
async fn mode_off_passes_request_and_response_byte_identically() {
    let (upstream_port, seen) = spawn_custom_upstream(|_req| {
        MockReply::json(json!({
            "id": "msg_off",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "normal reply"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 50, "output_tokens": 12}
        }))
    })
    .await;
    let optimizer = Arc::new(BabelTeleContextOptimizer::new());
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;

    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let req_body = verbose_multi_turn_anthropic_request(false);
    let (status, resp_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    let resp_json: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_json["content"][0]["text"], "normal reply");

    let upstream_reqs = seen.lock().unwrap().clone();
    assert_eq!(upstream_reqs.len(), 1);
    assert_eq!(
        upstream_reqs[0].body["messages"], req_body["messages"],
        "Mode OFF must leave messages untouched"
    );
    assert_eq!(upstream_reqs[0].body["system"], req_body["system"]);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    assert!(flow.babel_tele.is_none(), "Mode OFF attaches no telemetry");
}

#[tokio::test]
async fn mode_observe_analyzes_without_modifying_upstream_request() {
    let (upstream_port, seen) = spawn_custom_upstream(|_req| {
        MockReply::json(json!({
            "id": "msg_obs",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "observe reply"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 50, "output_tokens": 10}
        }))
    })
    .await;
    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Observe);
    let optimizer = Arc::new(BabelTeleContextOptimizer::from_agents(map));
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;

    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let req_body = verbose_multi_turn_anthropic_request(false);
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    let upstream_reqs = seen.lock().unwrap().clone();
    assert_eq!(upstream_reqs.len(), 1);
    assert_eq!(
        upstream_reqs[0].body["messages"], req_body["messages"],
        "Mode OBSERVE must NEVER alter messages sent upstream"
    );
    assert_eq!(upstream_reqs[0].body["system"], req_body["system"]);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    let bt = flow.babel_tele.expect("Observe attaches metrics");
    assert_eq!(bt.mode, BabelTeleMode::Observe);
    assert_eq!(bt.effective_mode, "observe");
    assert!(!bt.compressed);
    assert!(bt.compressed_segments >= 2, "{bt:?}");
    assert!(bt.original_estimated_tokens > bt.compressed_estimated_tokens);
    assert!(bt.saved_ratio > 0.0);
    assert!(!bt.skip_reasons.is_empty());
    assert_eq!(bt.decoder_status, "not_applicable");
}

#[tokio::test]
async fn mode_a_direct_compresses_history_protects_boundaries_and_hits_cache() {
    let (upstream_port, seen) = spawn_custom_upstream(|_req| {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_a\",\"usage\":{\"input_tokens\":33,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"已生成直接交付回答。\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":9}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        MockReply::sse(sse)
    })
    .await;

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Direct);
    let optimizer = Arc::new(BabelTeleContextOptimizer::from_agents(map));
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;

    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let req_body = verbose_multi_turn_anthropic_request(true);

    // 1st request: cache miss
    let (status, resp_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    let resp_str = String::from_utf8_lossy(&resp_bytes);
    assert!(resp_str.contains("已生成直接交付回答。"));

    let upstream_reqs = seen.lock().unwrap().clone();
    assert_eq!(upstream_reqs.len(), 1);
    let sent = &upstream_reqs[0].body;
    // System has original instructions preserved + Mode A `@out=zh-CN` note appended.
    let sys_sent = sent["system"].as_str().unwrap();
    assert!(sys_sent.contains("You are a careful Rust engineer."));
    assert!(sys_sent.contains("@out=zh-CN"));

    // Historical Turn 0 compressed to `#BT` while anchors survive.
    let turn0 = sent["messages"][0]["content"].as_str().unwrap();
    assert!(turn0.starts_with("#BT "), "expected #BT turn0, got: {turn0}");
    assert!(turn0.contains("500"));
    assert!(turn0.contains("GET"));

    // Protected boundaries untouched: fenced code, tool_use, tool_result, credential, latest user turn, tools.
    assert_eq!(sent["messages"][2], req_body["messages"][2]);
    assert_eq!(sent["messages"][3], req_body["messages"][3]);
    assert_eq!(sent["messages"][4], req_body["messages"][4]);
    assert_eq!(sent["messages"][5], req_body["messages"][5]);
    assert_eq!(sent["messages"][6], req_body["messages"][6]);
    assert_eq!(sent["tools"], req_body["tools"]);

    // 2nd identical request: cache hits > 0
    let (status2, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status2, 200);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let count = recorder
            .snapshot()
            .into_iter()
            .filter(|r| r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed)
            .count();
        if count >= 2 || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let flows: Vec<_> = recorder
        .snapshot()
        .into_iter()
        .filter(|r| r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed)
        .collect();
    assert_eq!(flows.len(), 2);
    let m1 = flows[0].babel_tele.as_ref().unwrap();
    let m2 = flows[1].babel_tele.as_ref().unwrap();
    assert!(m1.compressed);
    assert_eq!(m1.decoder_status, "not_applicable");
    assert!(m2.cache_hits >= 3, "second request must hit local cache: {m2:?}");
    assert_eq!(
        m2.cache_misses, 1,
        "only the secret-bearing segment must bypass caching: {m2:?}"
    );
}

#[tokio::test]
async fn mode_a_cache_control_prefix_remains_byte_identical() {
    let (upstream_port, seen) = spawn_custom_upstream(|_req| {
        MockReply::json(json!({
            "id": "msg_cc",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 20, "output_tokens": 5}
        }))
    })
    .await;

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Direct);
    let optimizer = Arc::new(BabelTeleContextOptimizer::from_agents(map));
    let (eco, _) = spawn_eco(optimizer, upstream_port).await;

    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let req_body = json!({
        "model": "claude-sonnet-4",
        "max_tokens": 256,
        "stream": false,
        "system": [
            {"type": "text", "text": "Immutable system rule.", "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [
            {
                "role": "user",
                "content": "你好请问一下，这条历史在缓存断点之前，请保持完全一致！谢谢。"
            },
            {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "缓存断点消息，请保持字节完全一致！谢谢。", "cache_control": {"type": "ephemeral"}}
                ]
            },
            {
                "role": "user",
                "content": "你好请问一下，我们前面讨论并确认了在缓存断点之后的这条历史消息允许压缩，并且绝对不要使用第三方依赖，谢谢。"
            },
            {
                "role": "user",
                "content": "请总结下一步。"
            }
        ]
    });

    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    let sent = seen.lock().unwrap()[0].body.clone();
    assert_eq!(
        serde_json::to_string(&sent["system"]).unwrap(),
        serde_json::to_string(&req_body["system"]).unwrap(),
        "system prefix before cache_control breakpoint must stay byte-identical"
    );
    assert_eq!(
        serde_json::to_string(&sent["messages"][0]).unwrap(),
        serde_json::to_string(&req_body["messages"][0]).unwrap()
    );
    assert_eq!(
        serde_json::to_string(&sent["messages"][1]).unwrap(),
        serde_json::to_string(&req_body["messages"][1]).unwrap()
    );
    let after_bound = sent["messages"][2]["content"].as_str().unwrap();
    assert!(after_bound.contains("#BT"));
    assert!(after_bound.contains("@out=zh-CN"));
    assert_eq!(sent["messages"][3], req_body["messages"][3]);
}

#[tokio::test]
async fn mode_b_decoder_real_http_decode_and_sse_reconstruction_preserves_thinking_signature_and_code() {
    // NO decoder_override: verifies QioQio MITM invokes UpstreamDecoderTransport directly
    // to mock upstream over HTTP without looping back through Frontend.
    let (upstream_port, seen) = spawn_custom_upstream(|req| {
        let sys_str = req.body["system"].as_str().unwrap_or("");
        if sys_str.contains("BT-Decoder") {
            let masked = req.body["messages"][0]["content"].as_str().unwrap();
            assert!(
                masked.contains("__BT_CODE_BLOCK_0__"),
                "code block must be masked before Decoder LLM: {masked}"
            );
            assert!(
                !masked.contains("pub fn should_retry"),
                "source code must never enter Decoder prompt"
            );
            return MockReply::json(json!({
                "id": "msg_dec",
                "type": "message",
                "role": "assistant",
                "content": [
                    {
                        "type": "text",
                        "text": "仅允许对 GET 请求在遇到 429 状态码时进行重试，且不使用第三方依赖：\n\n__BT_CODE_BLOCK_0__\n\n以上代码保留原样。"
                    }
                ],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 45, "output_tokens": 28}
            }));
        }

        // Main model response: thinking + signature + #BT prose + fenced Rust code block.
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_main_b\",\"usage\":{\"input_tokens\":40,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"analyze constraints\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_verified_xyz\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"#BT only:GET & 429=>retry | !ban:3rd_party_deps\\n```rust\\npub fn should_retry() -> bool { true }\\n```\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":22}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        MockReply::sse(sse)
    })
    .await;

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Decoder);
    let optimizer = Arc::new(BabelTeleContextOptimizer::from_agents(map));
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;

    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let req_body = verbose_multi_turn_anthropic_request(true);
    let (status, resp_bytes, headers) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("text/event-stream")),
        "Mode B must preserve SSE content-type"
    );

    // Parse reconstructed SSE cleanly using QioQio's SseDecoder.
    let mut sse_dec = SseDecoder::new(1024 * 1024);
    let mut events = sse_dec.push(&resp_bytes).unwrap();
    events.extend(sse_dec.finish());
    let mut thinking_sig = String::new();
    let mut text_out = String::new();
    let mut stop_reason = String::new();
    for ev in &events {
        if let Some(j) = ev.data_json() {
            match j.get("type").and_then(|v| v.as_str()) {
                Some("content_block_delta") => {
                    if let Some(sig) = j["delta"]["signature"].as_str() {
                        thinking_sig.push_str(sig);
                    }
                    if let Some(t) = j["delta"]["text"].as_str() {
                        text_out.push_str(t);
                    }
                }
                Some("message_delta") => {
                    if let Some(sr) = j["delta"]["stop_reason"].as_str() {
                        stop_reason = sr.to_string();
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(thinking_sig, "sig_verified_xyz");
    assert_eq!(stop_reason, "end_turn");
    assert!(text_out.contains("仅允许对 GET 请求在遇到 429 状态码时进行重试"));
    assert!(text_out.contains("```rust\npub fn should_retry() -> bool { true }\n```"));
    assert!(!text_out.contains("#BT"));

    // Upstream received exact 2 calls: 1 main stream + 1 direct BT-Decoder call (zero gateway loop).
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert!(
        captured[1]
            .headers
            .iter()
            .all(|(k, _)| !k.starts_with("x-agent-router-")),
        "Decoder request must sanitize internal headers"
    );

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    let bt = flow.babel_tele.expect("Mode B metrics");
    assert_eq!(bt.mode, BabelTeleMode::Decoder);
    assert_eq!(bt.effective_mode, "decoder");
    assert!(bt.decoder_executed);
    assert_eq!(bt.decoder_status, "executed");
    assert_eq!(bt.decoder_tokens_in, Some(45));
    assert_eq!(bt.decoder_tokens_out, Some(28));
    assert!(bt.decoder_duration_ms.is_some());
}

#[tokio::test]
async fn mode_b_skips_tool_use_structured_json_non_bt_and_compressed_responses() {
    let scenario = Arc::new(Mutex::new("plain"));
    let scenario_srv = Arc::clone(&scenario);
    let (upstream_port, seen) = spawn_custom_upstream(move |_req| match *scenario_srv.lock().unwrap() {
        "tool_use" => MockReply::sse(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_tu\",\"usage\":{\"input_tokens\":15,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_2\",\"name\":\"read_file\",\"input\":{\"path\":\"a.rs\"}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":8}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )),
        "gzip" => MockReply {
            status: StatusCode::OK,
            content_type: "application/json",
            content_encoding: Some("gzip"),
            body: vec![0x1f, 0x8b, 0x08, 0x00, 0x01, 0x02],
        },
        _ => MockReply::json(json!({
            "id": "msg_plain",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "Plain natural language answer."}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 15, "output_tokens": 6}
        })),
    })
    .await;

    let decoder_hits = Arc::new(Mutex::new(0usize));
    #[derive(Clone)]
    struct CountingDecoder(Arc<Mutex<usize>>);
    impl DecoderTransport for CountingDecoder {
        fn decode<'a>(
            &'a self,
            _req: DecoderRequest,
        ) -> qioqio_gateway::babeltele::decoder::BoxFuture<
            'a,
            Result<qioqio_gateway::babeltele::DecoderResponse, DecoderError>,
        > {
            *self.0.lock().unwrap() += 1;
            Box::pin(async move {
                panic!("decoder should not be called when skipped");
            })
        }
    }

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Decoder);
    let optimizer = Arc::new(
        BabelTeleContextOptimizer::from_agents(map)
            .with_decoder_override(Arc::new(CountingDecoder(Arc::clone(&decoder_hits)))),
    );
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 1. Plain natural language response (not #BT) -> skipped cleanly
    let (st1, body1, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &verbose_multi_turn_anthropic_request(false),
        &ca_cert,
    )
    .await;
    assert_eq!(st1, 200);
    assert!(String::from_utf8_lossy(&body1).contains("Plain natural language answer."));

    // 2. tool_use SSE -> skipped cleanly
    *scenario.lock().unwrap() = "tool_use";
    let (st2, body2, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &verbose_multi_turn_anthropic_request(true),
        &ca_cert,
    )
    .await;
    assert_eq!(st2, 200);
    assert!(String::from_utf8_lossy(&body2).contains("tool_use"));

    // 3. Content-Encoding: gzip -> bypassed safely without corrupting bytes
    *scenario.lock().unwrap() = "gzip";
    let (st3, body3, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &verbose_multi_turn_anthropic_request(false),
        &ca_cert,
    )
    .await;
    assert_eq!(st3, 200);
    assert_eq!(body3, vec![0x1f, 0x8b, 0x08, 0x00, 0x01, 0x02]);

    // 4. Structured output request (`output_config.format`) -> request does NOT force Mode B output
    *scenario.lock().unwrap() = "plain";
    let mut struct_req = verbose_multi_turn_anthropic_request(false);
    struct_req["output_config"] = json!({"format": {"type": "json_schema", "schema": {"type": "object"}}});
    let (st4, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &struct_req,
        &ca_cert,
    )
    .await;
    assert_eq!(st4, 200);
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert_eq!(*decoder_hits.lock().unwrap(), 0);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = recorder
            .snapshot()
            .into_iter()
            .filter(|r| r.path == "/v1/messages")
            .count();
        if n >= 4 || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let flows: Vec<_> = recorder
        .snapshot()
        .into_iter()
        .filter(|r| r.path == "/v1/messages")
        .collect();
    assert_eq!(flows.len(), 4);
    assert_eq!(
        flows[0].babel_tele.as_ref().unwrap().decoder_reason.as_deref(),
        Some("not_babeltele_response")
    );
    assert_eq!(
        flows[1].babel_tele.as_ref().unwrap().decoder_reason.as_deref(),
        Some("tool_use_block")
    );
    assert_eq!(
        flows[2].babel_tele.as_ref().unwrap().decoder_reason.as_deref(),
        Some("compressed_response_encoding")
    );
    assert_eq!(
        flows[3].babel_tele.as_ref().unwrap().decoder_reason.as_deref(),
        Some("structured_output")
    );
}

#[tokio::test]
async fn mode_b_decoder_failure_returns_explicit_502_never_leaks_raw_bt() {
    let (upstream_port, _seen) = spawn_custom_upstream(|_req| {
        MockReply::json(json!({
            "id": "msg_fail_b",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "#BT[@out=zh-CN] only:GET & !ban:raw_leak"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 25, "output_tokens": 11}
        }))
    })
    .await;

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Decoder);
    let optimizer = Arc::new(
        BabelTeleContextOptimizer::from_agents(map)
            .with_decoder_override(Arc::new(MockDecoderTransport::fail(
                DecoderError::UpstreamStatus(503),
            ))),
    );
    let (eco, recorder) = spawn_eco(optimizer, upstream_port).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let (status, body_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &verbose_multi_turn_anthropic_request(false),
        &ca_cert,
    )
    .await;
    assert_eq!(status, 502, "Decoder failure must surface explicit HTTP 502");
    let body_text = String::from_utf8_lossy(&body_bytes);
    assert!(
        !body_text.contains("raw_leak") && !body_text.contains("#BT"),
        "raw BabelTele payload must NEVER leak when Decoder fails: {body_text}"
    );
    let err_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(err_json["type"], "error");

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    let bt = flow.babel_tele.expect("failure telemetry");
    assert_eq!(bt.decoder_status, "failed");
    assert_eq!(bt.effective_mode, "decoder_error");
}

#[tokio::test]
async fn per_agent_runtime_switch_and_loop_guard_verification() {
    let (upstream_port, seen) = spawn_custom_upstream(|_req| {
        MockReply::json(json!({
            "id": "msg_switch",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 12, "output_tokens": 3}
        }))
    })
    .await;

    let mut map = BTreeMap::new();
    map.insert("test-agent".to_string(), BabelTeleMode::Direct);
    map.insert("other-agent".to_string(), BabelTeleMode::Decoder);
    let optimizer = Arc::new(BabelTeleContextOptimizer::from_agents(map));
    let (eco, _) = spawn_eco(Arc::clone(&optimizer), upstream_port).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // Verify loop guard blocks targeting QioQio Frontend port directly.
    let target = UpstreamDecoderTarget {
        authority: Authority::from_parts("127.0.0.1", eco.frontend_port()).unwrap(),
        use_tls: false,
        path_and_query: None,
        headers: HeaderMap::new(),
        upstream: Arc::new(UpstreamConnector::new(
            UpstreamRoute::Direct,
            Duration::from_secs(2),
        )),
        upstream_tls: Arc::new(UpstreamTls::new(std::slice::from_ref(&ca_cert)).unwrap()),
        handshake_timeout: Duration::from_secs(2),
        local_service_ports: vec![eco.frontend_port()],
    };
    let transport = UpstreamDecoderTransport::new(target);
    let loop_err = transport
        .decode(DecoderRequest {
            adapter: qioqio_gateway::llm::AdapterKind::AnthropicMessages,
            model: "claude-sonnet-4".to_string(),
            target_language: UserLanguage::ZhCn,
            masked_babeltele_text: "#BT only:GET=>retry".to_string(),
        })
        .await
        .unwrap_err();
    assert!(
        loop_err.to_string().contains("loop_guard_blocked"),
        "expected loop_guard_blocked, got: {loop_err}"
    );

    let req_body = verbose_multi_turn_anthropic_request(false);
    // 1st request under Direct: compressed.
    let (st1, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(st1, 200);

    // Switch test-agent to Off while other-agent remains Decoder.
    optimizer.set_agent_mode("test-agent", BabelTeleMode::Off);
    assert_eq!(
        optimizer.agents_map().get("other-agent").copied(),
        Some(BabelTeleMode::Decoder)
    );

    let (st2, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &req_body,
        &ca_cert,
    )
    .await;
    assert_eq!(st2, 200);

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert!(
        captured[0].body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("#BT "),
        "captured0={:?}",
        captured[0].body
    );
    assert_eq!(
        captured[1].body["messages"], req_body["messages"],
        "after switching test-agent to Off, new requests pass unmodified"
    );
}
