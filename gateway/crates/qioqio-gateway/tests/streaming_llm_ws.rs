//! 流式与 LLM 网关集成测试（全部 loopback，无公网依赖）。
//!
//! 覆盖面（阶段任务 1-4）：
//! 1. SSE：分片/CRLF/多行事件逐块透传（字节一致）、TTFT、客户端取消级联
//!    取消 upstream、有界缓冲与背压、usage 解析不改变内容顺序或时序；
//! 2. WebSocket：RFC6455 握手（Accept 计算、不协商 permessage-deflate）、
//!    帧级 relay（分片/ping-pong/close 握手）、协议违规 1002、缺 key 400、
//!    非 WS adapter 显式 501、half-close；
//! 3. LLM Gateway：route（模型改写 + provider 重定向 + Keychain key 注入 +
//!    原 Authorization 剥离）、keep（观察不改写）、fallback 只在提交前、
//!    会话亲和（model selection）、未知 provider 降级 keep、gemini 识别但
//!    不改写；
//! 4. FlowSink：FlowRecord（outcome/ttft/usage）；正文按 storeBodies、
//!    头部/query 按 devMode 采集，凭据值掩码见 §6–§7。
//! 5. storeBodies（§6）：正文捕获默认开、64KiB/侧截断。
//! 6. devMode（§7）：保留所有字段——正文不截断、三组头部/query/上游 URL
//!    入记录、`redact` 决定凭据值掩码、失败行同样带完整请求。

mod support;

use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::{ProviderHealth, ProviderProtocol, RuleAction, UsageQuality};
use qioqio_gateway::events::CaptureSink;
use qioqio_gateway::flow::{FlowOutcome, FlowRecorder};
use qioqio_gateway::llm::protocol::adapter_kind_or_error;
use qioqio_gateway::llm::{KeyResolver, LlmGateway, store_provider_key};
use qioqio_gateway::sse::SseDecoder;
use qioqio_gateway::tls::LeafCertAuthority;
use qioqio_gateway::ws;
use qioqio_gateway::{MitmDeps, MitmServer, PolicyPlane, UpstreamRoute};
use qioqio_platform::keychain::FakeKeychain;
use qioqio_policy::{
    BypassConfig, EndpointRegistry, OrderedRuleStore, ProviderMeta, ProviderRegistry,
};
use support::{
    LlmTestSetup, TestEcosystem, parse_http_response, sse_llm_expected_bytes, target_port_of,
    test_config, test_identity_with_session, tls_connect_via_proxy, wait_for_flow,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const ROUTE_RULE_JSON: &str = r#"{
    "id": "rule-e2e-route",
    "name": "E2E route",
    "origin": "custom",
    "order": 10,
    "match": {"endpoint": "ep-local-test", "model": "claude-*"},
    "action": {"kind": "route", "model": "mock-strong", "provider": "mock"}
}"#;

fn provider_registry(base_url: &str) -> ProviderRegistry {
    let mut registry = ProviderRegistry::empty();
    registry
        .upsert(ProviderMeta {
            id: "mock".to_string(),
            name: "Mock".to_string(),
            base_url: base_url.to_string(),
            protocol: ProviderProtocol::Anthropic,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Ok,
            ..ProviderMeta::default()
        })
        .unwrap();
    registry
}

fn gateway_with_key() -> Arc<LlmGateway> {
    let fake = FakeKeychain::new();
    store_provider_key(&fake, "mock", "sk-mock-secret").unwrap();
    Arc::new(LlmGateway::new(KeyResolver::new(Arc::new(fake))))
}

fn route_rule() -> OrderedRuleStore {
    let mut store = OrderedRuleStore::new();
    store
        .add_rule(
            qioqio_policy::RoutingRule::from_value(
                &serde_json::from_str::<serde_json::Value>(ROUTE_RULE_JSON).unwrap(),
            )
            .unwrap(),
            0.0,
        )
        .unwrap();
    store
}

const ANTHROPIC_BODY: &str = r#"{"model":"claude-sonnet-4","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;

// =====================================================================
// 1. SSE
// =====================================================================

#[tokio::test]
async fn sse_fragments_crlf_multiline_are_byte_identical_with_usage() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 经 MITM 的已知 endpoint（keep 决策）请求 /sse-llm。
    let tls =
        tls_connect_via_proxy(eco.frontend_port(), eco.known_host(), origin_port, &ca_cert).await;
    let io = hyper_util::rt::TokioIo::new(tls);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = hyper::Request::builder()
        .method("GET")
        .uri(format!(
            "https://{}:{}/sse-llm",
            eco.known_host(),
            origin_port
        ))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream"),
        "SSE content-type expected"
    );

    // 逐块读取（不缓冲完整响应），收集全部字节。
    let mut body = response.into_body();
    let mut received = Vec::new();
    let mut chunk_count = 0usize;
    while let Some(Ok(frame)) = http_body_util::BodyExt::frame(&mut body).await {
        if let Some(data) = frame.data_ref() {
            received.extend_from_slice(data);
            chunk_count += 1;
        }
    }

    // 字节一致（usage 解析不得改变内容顺序/时序；分片/CRLF/多行保真）。
    let expected = sse_llm_expected_bytes();
    assert_eq!(received, expected, "透传必须逐字节一致");
    assert!(
        chunk_count > 1,
        "SSE 必须逐块到达（观察到 {chunk_count} 块）"
    );

    // 事件边界解析验证：多行 data 与 CRLF 被正确切分。
    let mut decoder = SseDecoder::new(1024 * 1024);
    let events = decoder.push(&received).unwrap();
    let mut events = events;
    events.extend(decoder.finish());
    assert!(events.len() >= 4, "expected ≥4 events, got {events:?}");
    assert_eq!(events[0].event.as_deref(), Some("message_start"));
    assert_eq!(
        events[1].data_json().unwrap()["type"],
        "content_block_start"
    );

    // FlowRecord：streaming + usage（真实 upstream 解析）+ TTFT。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/sse-llm" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    assert!(record.streaming, "{record:?}");
    assert_eq!(record.decision, "keep");
    // 决策身份随记录落盘：已知 endpoint + default keep + 完整评估轨迹。
    assert_eq!(record.endpoint_id, "ep-local-test");
    assert_eq!(record.selected_rule_id, "default");
    assert_eq!(record.rule_name, "Default rule");
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "default" && step.matched),
        "trace must contain the default-rule hit: {record:?}"
    );
    assert_eq!(record.status, 200);
    let usage = record.usage.expect("usage parsed from upstream SSE");
    assert_eq!(usage.quality, UsageQuality::Upstream);
    assert_eq!(
        (usage.tokens_in, usage.tokens_out, usage.cached),
        (35, 17, 4)
    );
    let ttft = record.ttft_ms.expect("ttft");
    assert!(ttft >= 150, "first chunk delayed ~200ms; ttft={ttft}ms");
    assert!(record.first_event_ms.is_some());
    assert!(record.bytes_to_client as usize >= expected.len());
}

#[tokio::test]
async fn sse_client_cancel_cancels_upstream_and_records_once() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 原始 socket：读两个 chunk 后直接断开（客户端取消）。
    let mut tls =
        tls_connect_via_proxy(eco.frontend_port(), eco.known_host(), origin_port, &ca_cert).await;
    let request = format!(
        "GET /sse-cancel HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        eco.known_host(),
        origin_port
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 512];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while got.iter().filter(|b| **b == b'\n').count() < 4 && std::time::Instant::now() < deadline {
        let n = tokio::time::timeout(Duration::from_millis(500), tls.read(&mut buf))
            .await
            .unwrap_or(Ok(0))
            .unwrap_or(0);
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert!(!got.is_empty(), "must receive initial SSE bytes");
    // 断开（取消）。
    drop(tls);

    // upstream 观察到取消（origin 侧 send 失败 → 标记置位）。
    let observed = eco.sse_cancel_observed();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !observed.load(std::sync::atomic::Ordering::SeqCst) {
        if std::time::Instant::now() > deadline {
            panic!("upstream must observe client cancellation");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // FlowRecord：唯一终态 = client_cancelled。
    let records = recorder.snapshot();
    let cancelled: Vec<_> = records.iter().filter(|r| r.path == "/sse-cancel").collect();
    assert_eq!(cancelled.len(), 1, "唯一终态记录: {records:?}");
    assert_eq!(cancelled[0].outcome, FlowOutcome::ClientCancelled);
    assert!(cancelled[0].bytes_to_client > 0);
}

#[tokio::test]
async fn sse_backpressure_slow_client_receives_all_bytes_in_order() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 慢客户端：小读 + 读间隔（origin channel 容量 1 → 全链路背压生效）。
    let mut tls =
        tls_connect_via_proxy(eco.frontend_port(), eco.known_host(), origin_port, &ca_cert).await;
    let request = format!(
        "GET /sse-cancel HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        eco.known_host(),
        origin_port
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut received: Vec<u8> = Vec::new();
    let mut buf = [0u8; 64];
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while received.windows(2).rev().take(1).count() == 0 || received.len() < 200 {
        if std::time::Instant::now() > deadline {
            break;
        }
        let n = tokio::time::timeout(Duration::from_millis(1000), tls.read(&mut buf))
            .await
            .unwrap_or(Ok(0))
            .unwrap_or(0);
        if n == 0 {
            break;
        }
        received.extend_from_slice(&buf[..n]);
        tokio::time::sleep(Duration::from_millis(80)).await; // 慢消费
        if received.len() > 600 {
            break; // 足够证明顺序与持续流动
        }
    }
    assert!(
        received.len() >= 200,
        "slow client must keep receiving: {}",
        received.len()
    );
    // 顺序保持：data: {"n":k} 严格递增。
    let text = String::from_utf8_lossy(&received).to_string();
    let mut last_n: i64 = -1;
    for piece in text.split("data: ") {
        let trimmed = piece.trim().trim_end_matches('\n');
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
            && let Some(n) = value.get("n").and_then(serde_json::Value::as_i64)
        {
            assert!(n > last_n, "order must be preserved: {n} after {last_n}");
            last_n = n;
        }
    }
    assert!(
        last_n >= 2,
        "expected multiple ordered events, last_n={last_n}"
    );
    drop(tls);
}

// =====================================================================
// 2. WebSocket
// =====================================================================

#[tokio::test]
async fn ws_codex_native_path_relay_echo_ping_pong_close() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            // 带 launch session 的身份：relay 行的 app/session_id 形状断言用。
            identity: Some(test_identity_with_session("ws-relay-round12")),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let ca_cert = eco.ca_cert_der();

    let mut conn = support::ws_connect_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        eco.ws_codex_path(),
        &ca_cert,
    )
    .await;

    // 从不协商 permessage-deflate。
    assert!(
        !conn
            .response_head
            .to_ascii_lowercase()
            .contains("sec-websocket-extensions"),
        "must not negotiate extensions: {}",
        conn.response_head
    );

    // 分片文本（FIN=0 + continuation FIN=1）→ origin 重组 echo。
    conn.send(&ws::Frame {
        fin: false,
        opcode: ws::Opcode::Text,
        payload: bytes::Bytes::from_static(b"hel"),
    })
    .await;
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Continuation,
        payload: bytes::Bytes::from_static(b"lo"),
    })
    .await;
    let echoed = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("echo");
    assert_eq!(echoed.opcode, ws::Opcode::Text);
    assert!(echoed.fin);
    assert_eq!(echoed.payload.as_ref(), b"hello");

    // ping → origin 端点自动 pong（RFC6455 §5.5.2）。
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Ping,
        payload: bytes::Bytes::from_static(b"keepalive"),
    })
    .await;
    let pong = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("pong");
    assert_eq!(pong.opcode, ws::Opcode::Pong);
    assert_eq!(pong.payload.as_ref(), b"keepalive");

    // binary echo。
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Binary,
        payload: bytes::Bytes::from_static(&[0u8, 1, 2, 255]),
    })
    .await;
    let bin = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("bin echo");
    assert_eq!(bin.opcode, ws::Opcode::Binary);
    assert_eq!(bin.payload.as_ref(), &[0u8, 1, 2, 255]);

    // close 握手。
    conn.send(&ws::Frame::close(ws::CLOSE_NORMAL, "bye")).await;
    let close = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("close reply");
    assert_eq!(close.opcode, ws::Opcode::Close);
    assert_eq!(close.close_parts(), (Some(ws::CLOSE_NORMAL), ""));

    // origin 侧帧日志（echo/pong/close 语义在 origin 端点生效）。
    let log = eco.ws_tls_log().lock().unwrap().clone();
    assert!(
        log.iter().any(|line| line == "Text:hello"),
        "reassembled echo expected: {log:?}"
    );
    assert!(log.iter().any(|line| line.starts_with("ping:")), "{log:?}");
    assert!(log.iter().any(|line| line == "close:1000"), "{log:?}");

    // FlowRecord：WS relay 元数据。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.status == 101 && r.streaming,
        Duration::from_secs(5),
    )
    .await
    .expect("ws flow record");
    assert_eq!(record.adapter, "openai_responses");
    assert_eq!(record.endpoint_id, "ep-codex-test");
    assert!(record.bytes_to_upstream > 0);
    assert!(record.bytes_to_client > 0);
    // WS relay 行带真实决策词与评估轨迹（不再硬编码 keep / 丢 trace）。
    assert_eq!(
        record.decision, "keep",
        "真实决策词（default keep）: {record:?}"
    );
    assert_eq!(record.selected_rule_id, "default");
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "default" && step.matched),
        "ws relay row must carry the evaluator trace: {record:?}"
    );
    // relay 行身份与耗时（t-ws-rows）：app/session_id 非空、duration_ms 实测。
    assert_eq!(record.app, "test-agent", "{record:?}");
    assert_eq!(record.session_id, "ws-relay-round12", "{record:?}");
    assert!(
        record.duration_ms > 0,
        "relay 行必须携带实测耗时（毫秒向上取整）: {record:?}"
    );
    assert!(record.ttft_ms.is_none(), "WS 行无 TTFT 语义: {record:?}");
}

#[tokio::test]
async fn ws_plain_frontend_relay_known_endpoint() {
    let sink = Arc::new(CaptureSink::default());
    let eco = TestEcosystem::spawn(Arc::clone(&sink), test_config(), BypassConfig::empty()).await;

    let mut conn = support::ws_connect_plain(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_plain_port(),
        eco.ws_codex_path(),
    )
    .await;
    assert!(
        !conn
            .response_head
            .to_ascii_lowercase()
            .contains("sec-websocket-extensions"),
        "plain relay must not negotiate extensions: {}",
        conn.response_head
    );
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Text,
        payload: bytes::Bytes::from_static(b"plain-hello"),
    })
    .await;
    let echoed = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("echo");
    assert_eq!(echoed.payload.as_ref(), b"plain-hello");
    conn.send(&ws::Frame::close(ws::CLOSE_NORMAL, "")).await;
    let close = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("close reply");
    assert_eq!(close.opcode, ws::Opcode::Close);
    let log = eco.ws_plain_log().lock().unwrap().clone();
    assert!(log.iter().any(|line| line == "Text:plain-hello"), "{log:?}");
}

#[tokio::test]
async fn ws_unmasked_client_frame_gets_close_1002() {
    let sink = Arc::new(CaptureSink::default());
    let eco = TestEcosystem::spawn(Arc::clone(&sink), test_config(), BypassConfig::empty()).await;
    let ca_cert = eco.ca_cert_der();
    let mut conn = support::ws_connect_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        eco.ws_codex_path(),
        &ca_cert,
    )
    .await;

    // 未 mask 的客户端帧（协议违规）。
    let frame = ws::Frame {
        fin: true,
        opcode: ws::Opcode::Text,
        payload: bytes::Bytes::from_static(b"nomask"),
    };
    ws::write_frame(&mut conn.stream, &frame, false)
        .await
        .unwrap();
    let close = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("close 1002");
    assert_eq!(close.opcode, ws::Opcode::Close);
    assert_eq!(close.close_parts().0, Some(ws::CLOSE_PROTOCOL_ERROR));
}

#[tokio::test]
async fn ws_missing_sec_websocket_key_is_400() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let ca_cert = eco.ca_cert_der();
    let mut tls = tls_connect_via_proxy(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        &ca_cert,
    )
    .await;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\r\n",
        eco.ws_codex_path(),
        eco.known_host(),
        eco.ws_tls_port()
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut raw)).await;
    let (status, body, _) = parse_http_response(&raw);
    assert_eq!(status, 400, "missing key must be explicit 400: {body}");

    // 早退也落 FlowRecord（t-ws-rows）：恰好 1 条 400 行，outcome 非完成。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.listener == "mitm" && r.status == 400,
        Duration::from_secs(5),
    )
    .await
    .expect("400 早退必须落 1 条 FlowRecord");
    assert_eq!(record.method, "GET", "{record:?}");
    assert_eq!(record.path, eco.ws_codex_path(), "{record:?}");
    assert_eq!(record.endpoint_id, "ep-codex-test", "{record:?}");
    assert_eq!(record.outcome, FlowOutcome::Rejected, "{record:?}");
    assert_eq!(record.app, "test-agent", "{record:?}");
    // decision 与该连接 request 阶段 decision 事件一致（canonical_decision）。
    support::wait_for_event_matching(
        &sink,
        |name, fields| {
            name == "decision"
                && fields["listener"] == "mitm"
                && fields["websocket"] == true
                && fields["connection_id"].as_str() == Some(record.connection_id.as_str())
        },
        Duration::from_secs(3),
    )
    .await;
    let decision_event = sink
        .snapshot()
        .into_iter()
        .find(|(name, fields)| {
            name == "decision"
                && fields["listener"] == "mitm"
                && fields["connection_id"].as_str() == Some(record.connection_id.as_str())
        })
        .map(|(_, fields)| fields)
        .expect("request 阶段 decision 事件必须已 emit");
    assert_eq!(
        record.decision, decision_event["canonical_decision"],
        "早退行 decision 必须与 request 阶段 decision 事件一致: {record:?}"
    );
    // 恰好 1 条行（CONNECT 隧道行不落、成功行不存在）。
    let records = recorder.snapshot();
    assert_eq!(records.len(), 1, "exactly one row: {records:?}");
    // metadata-only：detail 为原因类别，无 err 原文/头值通道。
    assert_eq!(
        record.detail, "bad_client_websocket_handshake",
        "{record:?}"
    );
}

#[tokio::test]
async fn ws_on_non_ws_adapter_mitm_path_is_explicit_501() {
    // TLS 路径：anthropic endpoint（adapter 无 WS 能力）上的 WS upgrade。
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let mut tls =
        tls_connect_via_proxy(eco.frontend_port(), eco.known_host(), origin_port, &ca_cert).await;
    let request = format!(
        "GET /v1/realtime HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        eco.known_host(),
        origin_port
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut raw)).await;
    let (status, body, _) = parse_http_response(&raw);
    assert_eq!(status, 501, "non-WS adapter must be explicit: {body}");
    assert!(
        support::wait_for_event_matching(
            &sink,
            |name, fields| {
                name == "websocket_not_supported"
                    && fields["listener"] == "mitm"
                    && fields["adapter"] == "anthropic_messages"
            },
            Duration::from_secs(3),
        )
        .await,
        "websocket_not_supported event expected: {:?}",
        sink.snapshot()
    );

    // 501 早退同样落 FlowRecord（t-ws-rows）：恰好 1 条 501 Rejected 行。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.listener == "mitm" && r.status == 501,
        Duration::from_secs(5),
    )
    .await
    .expect("501 早退必须落 1 条 FlowRecord");
    assert_eq!(record.method, "GET", "{record:?}");
    assert_eq!(record.path, "/v1/realtime", "{record:?}");
    assert_eq!(record.endpoint_id, "ep-local-test", "{record:?}");
    assert_eq!(record.adapter, "anthropic_messages", "{record:?}");
    assert_eq!(record.outcome, FlowOutcome::Rejected, "{record:?}");
    assert_eq!(record.app, "test-agent", "{record:?}");
    assert_eq!(record.detail, "websocket_not_supported_by_endpoint_adapter");
    // decision 与该连接 request 阶段 decision 事件一致（canonical_decision）。
    support::wait_for_event_matching(
        &sink,
        |name, fields| {
            name == "decision"
                && fields["listener"] == "mitm"
                && fields["websocket"] == true
                && fields["connection_id"].as_str() == Some(record.connection_id.as_str())
        },
        Duration::from_secs(3),
    )
    .await;
    let decision_event = sink
        .snapshot()
        .into_iter()
        .find(|(name, fields)| {
            name == "decision"
                && fields["listener"] == "mitm"
                && fields["connection_id"].as_str() == Some(record.connection_id.as_str())
        })
        .map(|(_, fields)| fields)
        .expect("request 阶段 decision 事件必须已 emit");
    assert_eq!(
        record.decision, decision_event["canonical_decision"],
        "早退行 decision 必须与 request 阶段 decision 事件一致: {record:?}"
    );
    // 恰好 1 条行（CONNECT 隧道行不落、501 后无上游行）。
    let records = recorder.snapshot();
    assert_eq!(records.len(), 1, "exactly one row: {records:?}");
}

#[tokio::test]
async fn ws_half_close_records_client_cancelled() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let ca_cert = eco.ca_cert_der();
    let mut conn = support::ws_connect_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        eco.ws_codex_path(),
        &ca_cert,
    )
    .await;
    // 发一条文本后直接 EOF（无 close 帧 → 1006 语义）。
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Text,
        payload: bytes::Bytes::from_static(b"last"),
    })
    .await;
    let echoed = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("echo");
    assert_eq!(echoed.payload.as_ref(), b"last");
    let stream = &mut conn.stream;
    stream.shutdown().await.unwrap();
    // 对端（origin echo）应观察到 EOF。
    let log = eco.ws_tls_log().clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !log.lock().unwrap().iter().any(|line| line == "eof") {
        if std::time::Instant::now() > deadline {
            panic!(
                "origin must observe half-close EOF: {:?}",
                log.lock().unwrap()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // FlowRecord：无 close 帧的断开 → client_cancelled（终态唯一）。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.status == 101,
        Duration::from_secs(5),
    )
    .await
    .expect("ws flow record");
    assert_eq!(record.outcome, FlowOutcome::ClientCancelled, "{record:?}");
}

// =====================================================================
// 3. LLM Gateway
// =====================================================================

async fn spawn_route_eco(
    sink: Arc<CaptureSink>,
    recorder: Arc<FlowRecorder>,
    providers: ProviderRegistry,
    rules: OrderedRuleStore,
    session: &str,
) -> (TestEcosystem, support::MockProvider) {
    spawn_route_eco_with_config(sink, recorder, providers, rules, session, test_config()).await
}

/// 同 [`spawn_route_eco`]，但允许自定义 GatewayConfig（body_capture 用例）。
#[allow(clippy::too_many_arguments)]
async fn spawn_route_eco_with_config(
    sink: Arc<CaptureSink>,
    recorder: Arc<FlowRecorder>,
    providers: ProviderRegistry,
    rules: OrderedRuleStore,
    session: &str,
    config: qioqio_gateway::config::GatewayConfig,
) -> (TestEcosystem, support::MockProvider) {
    let provider = support::spawn_mock_provider().await;
    let providers = {
        // 把 mock provider 的 base_url 指到本机 mock origin。
        let mut registry = providers;
        registry
            .upsert(ProviderMeta {
                id: "mock".to_string(),
                name: "Mock".to_string(),
                base_url: format!("http://127.0.0.1:{}", provider.port),
                protocol: ProviderProtocol::Anthropic,
                hosts: vec![],
                enabled: true,
                local: false,
                health: ProviderHealth::Ok,
                ..ProviderMeta::default()
            })
            .unwrap();
        registry
    };
    let eco = TestEcosystem::spawn_with_llm(
        sink,
        config,
        BypassConfig::empty(),
        LlmTestSetup {
            llm: Some(gateway_with_key()),
            flow: Some(recorder),
            providers: Some(providers),
            rules: Some(rules),
            identity: Some(test_identity_with_session(session)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    (eco, provider)
}

#[tokio::test]
async fn llm_route_rewrites_model_and_injects_provider_key() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let (eco, provider) = spawn_route_eco(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        route_rule(),
        "sess-route",
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, response_bytes, _headers) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(
        status,
        200,
        "route request must succeed: {}",
        String::from_utf8_lossy(&response_bytes)
    );

    // mock provider 收到改写后的请求：model=mock-strong、Authorization 换成
    // provider key（origin 凭据绝不外带）、Host 换 provider。
    let requests = provider.requests();
    assert_eq!(requests.len(), 1, "exactly one upstream submission");
    let record = &requests[0];
    assert_eq!(record.path, "/v1/messages");
    assert_eq!(
        record.body["model"], "mock-strong",
        "{:?}, origin model must be rewritten",
        record.body["model"]
    );
    assert_eq!(record.body["max_tokens"], 64, "non-model fields preserved");
    assert!(
        record.authorization.is_none(),
        "origin Authorization must be stripped on Anthropic API key route: {:?}",
        record.authorization
    );
    assert_eq!(
        record.x_api_key.as_deref(),
        Some("sk-mock-secret"),
        "Anthropic provider key injected via x-api-key"
    );
    assert_eq!(
        record.anthropic_version.as_deref(),
        Some("2023-06-01"),
        "anthropic-version injected if missing"
    );
    assert_eq!(
        record.host.as_deref(),
        Some(&*format!("127.0.0.1:{}", provider.port)),
        "Host rewritten to provider"
    );

    // 客户端收到 mock provider 的 SSE（逐字节）。
    let text = String::from_utf8_lossy(&response_bytes).to_string();
    assert!(text.contains("message_start"), "{text}");
    assert!(text.contains("\"output_tokens\":17"), "{text}");

    // FlowRecord：route 决策元数据 + usage。
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.decision == "route",
        Duration::from_secs(5),
    )
    .await
    .expect("route flow record");
    assert_eq!(flow.provider, "mock");
    assert_eq!(flow.original_model, "claude-sonnet-4");
    assert_eq!(flow.actual_model, "mock-strong");
    assert_eq!(flow.model_source, "rule");
    assert!(flow.request_modified);
    assert_eq!(flow.outcome, FlowOutcome::Completed);
    // route 命中：规则身份 + 评估轨迹随记录落盘（含被压过的 default 留痕）。
    assert_eq!(flow.endpoint_id, "ep-local-test");
    assert_eq!(flow.selected_rule_id, "rule-e2e-route");
    assert_eq!(flow.rule_name, "E2E route");
    assert!(
        flow.trace
            .iter()
            .any(|step| step.rule_id == "rule-e2e-route" && step.matched),
        "trace must contain the matched route rule: {flow:?}"
    );
    assert!(
        flow.trace
            .iter()
            .any(|step| step.rule_id == "default" && !step.matched),
        "default rule must appear as not evaluated: {flow:?}"
    );
    let usage = flow.usage.clone().expect("usage from provider SSE");
    assert_eq!(
        (usage.tokens_in, usage.tokens_out, usage.cached),
        (35, 17, 4)
    );
    assert!(flow.ttft_ms.is_some());
    // 敏感字段绝不入记录。
    let json = serde_json::to_string(&flow).unwrap();
    assert!(!json.contains("sk-mock-secret"), "{json}");
    assert!(!json.contains("origin-secret"), "{json}");
}

#[tokio::test]
async fn llm_keep_forwards_original_model_and_records_metadata() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    // 无规则 → default keep（观察不改写）。
    let (eco, _provider_unused) = spawn_route_eco(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-keep",
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, response_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&response_bytes));

    // origin（echo）收到原始 Authorization 与原始模型（未改写）。
    let seen = eco.origin_seen_headers().lock().unwrap().join("\n");
    assert!(
        seen.contains("Bearer origin-secret"),
        "keep 必须原样转发凭据: {seen}"
    );

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("keep flow record");
    assert_eq!(flow.decision, "keep");
    assert!(!flow.request_modified);
    assert_eq!(
        flow.original_model, "claude-sonnet-4",
        "keep 也要解析 original_model"
    );
    assert_eq!(flow.provider, "", "keep 无 provider 改写");
    // 已知路由请求（POST /v1/messages，无规则 → default keep）：
    // endpoint 非空 + trace 非空且含 default 命中步（复核验收口径）。
    assert_eq!(flow.endpoint_id, "ep-local-test", "{flow:?}");
    assert!(
        !flow.trace.is_empty()
            && flow
                .trace
                .iter()
                .any(|step| step.rule_id == "default" && step.matched),
        "trace must contain the default-rule hit: {flow:?}"
    );
    assert_eq!(flow.selected_rule_id, "default");
    assert_eq!(flow.rule_name, "Default rule");
    assert!(
        flow.usage.is_none() || flow.usage.as_ref().unwrap().quality == UsageQuality::Upstream,
        "usage 缺席（echo 非 LLM 响应）或为真实 upstream 值，绝不编造"
    );
}

#[tokio::test]
async fn llm_fallback_resolved_only_before_submission() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let provider = support::spawn_mock_provider().await;
    let mut providers = ProviderRegistry::empty();
    // primary down；fallback=mock 可用（同一个本机 mock origin）。
    providers
        .upsert(ProviderMeta {
            id: "primary".to_string(),
            name: "Primary".to_string(),
            base_url: format!("http://127.0.0.1:{}", provider.port),
            protocol: ProviderProtocol::Anthropic,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Down,
            ..ProviderMeta::default()
        })
        .unwrap();
    providers
        .upsert(ProviderMeta {
            id: "mock".to_string(),
            name: "Mock".to_string(),
            base_url: format!("http://127.0.0.1:{}", provider.port),
            protocol: ProviderProtocol::Anthropic,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Ok,
            ..ProviderMeta::default()
        })
        .unwrap();
    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(
            qioqio_policy::RoutingRule::from_value(&serde_json::json!({
                "id": "rule-fallback",
                "origin": "custom",
                "order": 10,
                "match": {"endpoint": "ep-local-test"},
                "action": {"kind": "route", "model": "mock-strong",
                           "provider": "primary", "fallbackProvider": "mock"}
            }))
            .unwrap(),
            0.0,
        )
        .unwrap();
    let eco = TestEcosystem::spawn_with_llm(
        sink,
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            llm: Some(gateway_with_key()),
            flow: Some(Arc::clone(&recorder)),
            providers: Some(providers),
            rules: Some(rules),
            identity: Some(test_identity_with_session("sess-fb")),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    // fallback 只发生在提交前：恰好一次上游提交。
    assert_eq!(provider.hit_count(), 1, "提交后绝不重试");
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.decision == "route",
        Duration::from_secs(5),
    )
    .await
    .expect("fallback flow record");
    assert_eq!(flow.provider, "mock");
    let fallback = flow.fallback.expect("fallback info recorded");
    assert_eq!(fallback.from, "primary");
    assert_eq!(fallback.to, "mock");
    assert!(
        fallback.reason.contains("provider_unavailable"),
        "{fallback:?}"
    );
}

#[tokio::test]
async fn llm_unknown_provider_degrades_to_keep() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let provider = support::spawn_mock_provider().await;
    let mut providers = ProviderRegistry::empty();
    providers
        .upsert(ProviderMeta {
            id: "mock".to_string(),
            name: "Mock".to_string(),
            base_url: format!("http://127.0.0.1:{}", provider.port),
            protocol: ProviderProtocol::Anthropic,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Ok,
            ..ProviderMeta::default()
        })
        .unwrap();
    // 规则指向未注册 provider → evaluator resolve_route 降级 keep。
    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(
            qioqio_policy::RoutingRule::from_value(&serde_json::json!({
                "id": "rule-ghost",
                "origin": "custom",
                "order": 10,
                "match": {"endpoint": "ep-local-test"},
                "action": {"kind": "route", "model": "mock-strong", "provider": "ghost"}
            }))
            .unwrap(),
            0.0,
        )
        .unwrap();
    let eco = TestEcosystem::spawn_with_llm(
        sink,
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            llm: Some(gateway_with_key()),
            flow: Some(Arc::clone(&recorder)),
            providers: Some(providers),
            rules: Some(rules),
            identity: Some(test_identity_with_session("sess-ghost")),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    // origin 收到原样请求（模型/凭据未动）。
    assert_eq!(provider.hit_count(), 0, "降级 keep 绝不重定向 provider");
    let seen = eco.origin_seen_headers().lock().unwrap().join("\n");
    assert!(seen.contains("Bearer origin-secret"), "{seen}");
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("flow record");
    assert_eq!(flow.decision, "keep");
    assert!(!flow.request_modified);
    assert_eq!(flow.original_model, "claude-sonnet-4");
    // 降级 keep 仍带规则身份与轨迹（命中的是 rule-ghost，而非 default）。
    assert_eq!(flow.endpoint_id, "ep-local-test");
    assert_eq!(flow.selected_rule_id, "rule-ghost");
    assert!(
        flow.trace
            .iter()
            .any(|step| step.rule_id == "rule-ghost" && step.matched),
        "trace must contain the ghost-rule hit: {flow:?}"
    );
}

#[test]
fn llm_route_rules_require_explicit_model_policy_validates() {
    // route 规则必须带显式模型（policy 校验 RouteNeedsModel）；因此
    // 「rule 模型为空 → model_selection（manual>session>application>
    // endpoint>default）+ 会话亲和」的回退路径在数据面由 LlmGateway::plan
    // 直接承接（见 src/llm/mod.rs 单元测试），规则层无法表达空模型。
    let mut store = OrderedRuleStore::new();
    let err = store
        .add_rule(
            qioqio_policy::RoutingRule::from_value(&serde_json::json!({
                "id": "rule-empty-model",
                "origin": "custom",
                "order": 10,
                "match": {"endpoint": "ep-local-test"},
                "action": {"kind": "route", "model": "", "provider": "mock"}
            }))
            .unwrap(),
            0.0,
        )
        .unwrap_err();
    assert!(
        matches!(err, qioqio_policy::PolicyError::RouteNeedsModel),
        "empty-model route rules must be rejected: {err:?}"
    );
}

#[tokio::test]
async fn llm_unsupported_adapter_error_refuses_fallback() {
    let err = adapter_kind_or_error("unknown_vendor").unwrap_err();
    assert!(err.to_string().contains("no gateway adapter"));
    let _ = RuleAction::Keep;
}

#[tokio::test]
async fn llm_gemini_route_rewrites_path_model_strips_query_key_and_parses_usage() {
    use http_body_util::BodyExt as _;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;

    type CapturedGeminiReq = (String, Option<String>, serde_json::Value);
    let captured_req: Arc<std::sync::Mutex<Option<CapturedGeminiReq>>> =
        Arc::new(std::sync::Mutex::new(None));
    let cap_clone = Arc::clone(&captured_req);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let provider_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                let cap = Arc::clone(&cap_clone);
                async move {
                    let pq = req
                        .uri()
                        .path_and_query()
                        .map(|p| p.as_str().to_string())
                        .unwrap_or_default();
                    let api_key = req
                        .headers()
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let bytes = req
                        .into_body()
                        .collect()
                        .await
                        .map(http_body_util::Collected::to_bytes)
                        .unwrap_or_default();
                    let body: serde_json::Value =
                        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
                    *cap.lock().unwrap() = Some((pq, api_key, body));
                    let resp_json = serde_json::json!({
                        "candidates": [{"content": {"parts": [{"text": "gemini ok"}]}}],
                        "usageMetadata": {
                            "promptTokenCount": 14,
                            "candidatesTokenCount": 8,
                            "cachedContentTokenCount": 2
                        }
                    });
                    let body = http_body_util::Full::new(bytes::Bytes::from(
                        serde_json::to_vec(&resp_json).unwrap(),
                    ));
                    Ok::<_, std::convert::Infallible>(
                        hyper::Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(body)
                            .unwrap(),
                    )
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        }
    });

    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let endpoints = serde_json::json!({
        "version": 1,
        "endpoints": [{
            "id": "ep-gemini",
            "provider": "gemini-origin",
            "hosts": ["localhost"],
            "ports": [provider_port],
            "protocols": ["https"],
            "adapter": "gemini",
            "routes": [
                {"path": "/v1beta/models/*:generateContent", "methods": ["POST"], "protocols": ["https"]}
            ],
            "enabled": true
        }]
    });
    let registry = EndpointRegistry::from_document_str(&endpoints.to_string()).unwrap();

    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(
            qioqio_policy::RoutingRule::from_value(&serde_json::json!({
                "id": "rule-gemini",
                "name": "Route Gemini",
                "origin": "custom",
                "order": 10,
                "match": { "endpoint": "ep-gemini" },
                "action": { "kind": "route", "model": "gemini-2.5-pro", "provider": "google-mock" }
            }))
            .unwrap(),
            0.0,
        )
        .unwrap();

    let mut providers = ProviderRegistry::empty();
    providers
        .upsert(ProviderMeta {
            id: "google-mock".to_string(),
            name: "Google Mock".to_string(),
            base_url: format!("http://127.0.0.1:{provider_port}"),
            protocol: ProviderProtocol::Gemini,
            hosts: vec![],
            enabled: true,
            local: false,
            health: ProviderHealth::Ok,
            ..ProviderMeta::default()
        })
        .unwrap();

    let fake_keys = FakeKeychain::new();
    store_provider_key(&fake_keys, "google-mock", "AIza-mock-routed-key").unwrap();
    let gw = Arc::new(LlmGateway::new(KeyResolver::new(Arc::new(fake_keys))));

    let plane = Arc::new(
        PolicyPlane::new(BypassConfig::empty(), rules, registry).with_providers(providers),
    );
    let (ca_cert_pem, ca_key_pem) = {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["QioQio Test CA".to_string()]).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "QioQio Test CA");
        let cert = params.self_signed(&ca_key).unwrap();
        (cert.pem(), ca_key.serialize_pem())
    };
    let ca_cert_der =
        rustls_pki_types::CertificateDer::from(support::pem_block(&ca_cert_pem, "CERTIFICATE"));
    let ca = Arc::new(LeafCertAuthority::from_pem(&ca_cert_pem, &ca_key_pem).unwrap());

    let mitm_deps = Arc::new(MitmDeps {
        policy: Arc::clone(&plane),
        sink: Arc::clone(&sink) as Arc<dyn qioqio_gateway::EventSink>,
        ca: Arc::clone(&ca),
        upstream: Arc::new(qioqio_gateway::upstream::UpstreamConnector::new(
            UpstreamRoute::Direct,
            Duration::from_secs(5),
        )),
        upstream_tls: Arc::new(
            qioqio_gateway::tls::UpstreamTls::new(std::slice::from_ref(&ca_cert_der)).unwrap(),
        ),
        llm: Some(gw),
        flow: Some(Arc::clone(&recorder) as Arc<dyn qioqio_gateway::FlowSink>),
        babeltele: None,
        egress: None,
        fingerprints: None,
        middleware: None,
        hooks: None,
        capability_bridge: None,
    });
    let mitm = MitmServer::bind(Arc::new(test_config()), mitm_deps)
        .await
        .unwrap();

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", mitm.port()))
        .await
        .unwrap();
    let payload = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
    let request = format!(
        "POST /v1beta/models/gemini-2.0-flash:generateContent?key=orig-secret&trace=ok HTTP/1.1\r\nHost: localhost:{provider_port}\r\nX-Agent-Router-Token: {token}\r\nX-Agent-Router-Forward-Host: localhost:{provider_port}\r\nX-Goog-Api-Key: origin-hdr-secret\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
        token = support::INTERNAL_TOKEN,
        len = payload.len(),
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.write_all(payload).await.unwrap();

    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw)).await;
    let (status, _, _) = parse_http_response(&raw);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&raw));

    let (seen_pq, seen_key, seen_body) = captured_req.lock().unwrap().clone().unwrap();
    assert_eq!(
        seen_pq,
        "/v1beta/models/gemini-2.5-pro:generateContent?trace=ok"
    );
    assert_eq!(seen_key.as_deref(), Some("AIza-mock-routed-key"));
    assert!(
        seen_body.get("model").is_none(),
        "Gemini JSON body must never be polluted with a top-level model field"
    );

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.adapter == "gemini",
        Duration::from_secs(5),
    )
    .await
    .expect("gemini flow record");
    assert_eq!(flow.decision, "route");
    assert!(flow.request_modified);
    assert_eq!(flow.original_model, "gemini-2.0-flash");
    assert_eq!(flow.actual_model, "gemini-2.5-pro");
    let usage = flow.usage.expect("gemini usage parsed");
    assert_eq!((usage.tokens_in, usage.tokens_out, usage.cached), (14, 8, 2));
}

// =====================================================================
// 6. storeBodies 正文捕获（2026-11-23 用户决策：默认开启；凭据仍恒脱敏）
// =====================================================================

#[tokio::test]
async fn store_bodies_captures_request_and_response_previews() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let (eco, _provider_unused) = spawn_route_eco(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-bodies",
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, response_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&response_bytes));

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("keep flow record");
    let request_body = flow.request_body.as_deref().expect("request body captured");
    assert!(
        request_body.contains("claude-sonnet-4"),
        "prompt 正文可见: {request_body}"
    );
    assert!(request_body.contains("\"hi\""));
    let response_body = flow
        .response_body
        .as_deref()
        .expect("response body captured");
    assert_eq!(
        response_body,
        String::from_utf8_lossy(&response_bytes),
        "响应预览与客户端收到的正文一致"
    );
    // 默认模式（devMode 关）：不采集头部/query，dev 缺席。
    assert!(flow.dev.is_none(), "默认模式不得出现 dev 采集: {flow:?}");
}

#[tokio::test]
async fn body_capture_disabled_keeps_records_metadata_only() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let mut config = test_config();
    config.body_capture.enabled = false;
    let (eco, _provider_unused) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-nobody",
        config,
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("keep flow record");
    assert!(flow.request_body.is_none(), "关闭捕获不得出现请求正文");
    assert!(flow.response_body.is_none(), "关闭捕获不得出现响应正文");
}

#[tokio::test]
async fn body_capture_truncates_at_cap_with_marker() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let mut config = test_config();
    config.body_capture.max_bytes = 16;
    let (eco, _provider_unused) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-trunc",
        config,
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("keep flow record");
    let request_body = flow
        .request_body
        .as_deref()
        .expect("truncated preview present");
    assert!(
        request_body.contains("\n…[truncated at 16 bytes]"),
        "截断标记: {request_body}"
    );
}

// =====================================================================
// 7. devMode（2026-11-23 用户决策：开发模式保留所有字段）
// =====================================================================

/// 开发模式配置：正文不截断（与 supervisor 的派生同一函数）+ 头部/query
/// 采集；`redact` 决定凭据值是否掩码。
fn dev_config(redact: bool) -> qioqio_gateway::config::GatewayConfig {
    let mut config = test_config();
    config.body_capture = qioqio_gateway::config::BodyCapture::from_settings(true, true);
    config.dev_mode = qioqio_gateway::config::DevMode {
        enabled: true,
        redact_credentials: redact,
    };
    config
}

fn header<'a>(pairs: &'a [qioqio_contract::HeaderPair], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|pair| pair.name == name)
        .map(|pair| pair.value.as_str())
}

/// 一个确定没人监听的本机端口（bind 后立即释放）。
async fn dead_port() -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    listener.local_addr().unwrap().port()
}

/// route 规则指向指定端口的 mock provider（[`spawn_route_eco`] 会把端口
/// 覆盖成活着的 mock，这里需要自定义目标）。
async fn spawn_route_to_provider(
    sink: Arc<CaptureSink>,
    recorder: Arc<FlowRecorder>,
    provider_port: u16,
    session: &str,
    config: qioqio_gateway::config::GatewayConfig,
) -> TestEcosystem {
    TestEcosystem::spawn_with_llm(
        sink,
        config,
        BypassConfig::empty(),
        LlmTestSetup {
            llm: Some(gateway_with_key()),
            flow: Some(recorder),
            providers: Some(provider_registry(&format!(
                "http://127.0.0.1:{provider_port}"
            ))),
            rules: Some(route_rule()),
            identity: Some(test_identity_with_session(session)),
            ..LlmTestSetup::default()
        },
    )
    .await
}

/// keep + devMode + redact：正文不截断；query 与三组头部的凭据值掩码，
/// 非凭据头原样；记录全文不含任何凭据原文。
#[tokio::test]
async fn dev_mode_keeps_full_bodies_headers_and_query_with_credentials_masked() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let (eco, _provider_unused) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-dev",
        dev_config(true),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let known_host = eco.known_host();

    // 正文远超默认 64KiB 截断上限；query 与头部各带凭据。hyper 底层连接
    // API 不自动加 Host，显式带上（真实客户端恒发送）。
    let body = serde_json::json!({
        "model": "claude-sonnet-4",
        "max_tokens": 64,
        "stream": true,
        "messages": [{"role": "user", "content": "x".repeat(100 * 1024)}]
    });
    let expected_host = format!("{known_host}:{origin_port}");
    let (status, response_bytes, response_headers) = support::https_post(
        eco.frontend_port(),
        known_host,
        origin_port,
        "/v1/messages?beta=1&api_key=abcdefgh12345678",
        &[
            ("Host", expected_host.as_str()),
            ("Authorization", "Bearer origin-secret"),
            ("anthropic-beta", "prompt-caching-2024-07-31"),
            ("X-Api-Key", "abcdefgh12345678"),
        ],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&response_bytes));

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("dev flow record");

    // 正文不截断：请求侧与发送字节逐字节一致，响应侧与客户端收到的逐字节一致。
    let expected_request = body.to_string();
    assert!(
        expected_request.len() > 64 * 1024,
        "fixture must exceed the default cap"
    );
    let request_body = flow.request_body.as_deref().expect("request body");
    assert_eq!(request_body, expected_request, "devMode 下正文不截断");
    let response_text = String::from_utf8_lossy(&response_bytes);
    assert_eq!(
        flow.response_body.as_deref(),
        Some(response_text.as_ref()),
        "响应全文保留"
    );

    // query：非凭据参数原样，凭据参数值掩码；upstreamUrl 用同一份掩码 query。
    let dev = flow.dev.as_ref().expect("dev capture: {flow:?}");
    assert_eq!(dev.query.as_deref(), Some("beta=1&api_key=abc…678"));
    assert_eq!(
        dev.upstream_url,
        format!("https://{known_host}:{origin_port}/v1/messages?beta=1&api_key=abc…678")
    );

    // 客户端 → 网关：原始请求头，凭据值掩码、其余原样。
    let request_headers = &dev.request_headers;
    assert_eq!(
        header(request_headers, "authorization"),
        Some("Bearer or…et")
    );
    assert_eq!(header(request_headers, "x-api-key"), Some("abc…678"));
    assert_eq!(
        header(request_headers, "anthropic-beta"),
        Some("prompt-caching-2024-07-31")
    );
    assert_eq!(
        header(request_headers, "host"),
        Some(expected_host.as_str())
    );
    assert_eq!(
        header(request_headers, "content-type"),
        Some("application/json")
    );

    // 网关 → 上游（keep）：清洗后的转发头——hop-by-hop 剥离，凭据同样掩码。
    let upstream_headers = &dev.upstream_request_headers;
    assert!(header(upstream_headers, "content-length").is_none());
    assert_eq!(
        header(upstream_headers, "authorization"),
        Some("Bearer or…et")
    );
    assert_eq!(
        header(upstream_headers, "anthropic-beta"),
        Some("prompt-caching-2024-07-31")
    );

    // 上游 → 网关：采集到的响应头 = 客户端实际收到的端到端头（逐项一致；
    // hyper 重新定帧产生的 framing 头不在其列）。
    const FRAMING: [&str; 4] = [
        "connection",
        "transfer-encoding",
        "content-length",
        "keep-alive",
    ];
    let key_value = |pair: &qioqio_contract::HeaderPair| (pair.name.clone(), pair.value.clone());
    let captured: std::collections::BTreeSet<(String, String)> =
        dev.response_headers.iter().map(key_value).collect();
    let received: std::collections::BTreeSet<(String, String)> = response_headers
        .iter()
        .filter(|(name, _)| !FRAMING.contains(&name.as_str()))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    assert_eq!(captured, received, "响应头采集必须与客户端收到的逐项一致");
    assert!(!captured.is_empty(), "fixture 必须至少带一个端到端响应头");
    for hop_by_hop in FRAMING {
        assert!(
            header(&dev.response_headers, hop_by_hop).is_none(),
            "{hop_by_hop} must not be captured as an end-to-end header"
        );
    }

    // 记录全文不含任何凭据原文（正文里的 "x" 之外没有夹带）。
    let json = serde_json::to_string(&flow).unwrap();
    for secret in ["origin-secret", "abcdefgh12345678"] {
        assert!(!json.contains(secret), "credential leaked: {secret}");
    }
}

/// devMode + redact=false：凭据值原样保留（用户显式选择）。
#[tokio::test]
async fn dev_mode_with_redact_off_keeps_credential_values_raw() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let (eco, _provider_unused) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-dev-raw",
        dev_config(false),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages?api_key=abcdefgh12345678",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.dev.as_ref().is_some_and(|dev| dev.query.is_some()),
        Duration::from_secs(5),
    )
    .await
    .expect("dev flow record with query");
    let dev = flow.dev.as_ref().expect("dev capture");
    assert_eq!(
        dev.query.as_deref(),
        Some("api_key=abcdefgh12345678"),
        "redact=false：query 原值"
    );
    assert!(dev.upstream_url.ends_with("?api_key=abcdefgh12345678"));
    assert_eq!(
        header(&dev.request_headers, "authorization"),
        Some("Bearer origin-secret")
    );

    // 无 query 的请求：query 缺席（不是空串），upstreamUrl 不带 `?`。
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.dev.as_ref().is_some_and(|dev| dev.query.is_none()),
        Duration::from_secs(5),
    )
    .await
    .expect("dev flow record without query");
    let dev = flow.dev.as_ref().expect("dev capture");
    assert!(dev.query.is_none());
    assert!(!dev.upstream_url.contains('?'), "{}", dev.upstream_url);
}

/// route + devMode：记录里的上游请求头是**实际发往 provider** 的那一份
/// （Host 换 provider、provider key 注入——同样掩码），upstreamUrl 指向
/// provider；origin 凭据与 provider key 原文都不入记录。
#[tokio::test]
async fn dev_mode_route_records_masked_injected_key_and_provider_url() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let providers = provider_registry("http://placeholder.invalid");
    let (eco, provider) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        route_rule(),
        "sess-dev-route",
        dev_config(true),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    let (status, response_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&response_bytes));

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.decision == "route",
        Duration::from_secs(5),
    )
    .await
    .expect("route flow record");
    let dev = flow.dev.as_ref().expect("dev capture: {flow:?}");
    let provider_authority = format!("127.0.0.1:{}", provider.port);
    assert_eq!(
        dev.upstream_url,
        format!("http://{provider_authority}/v1/messages")
    );
    assert_eq!(
        header(&dev.request_headers, "authorization"),
        Some("Bearer or…et"),
        "客户端原始头：origin 凭据掩码"
    );
    assert_eq!(
        header(&dev.upstream_request_headers, "host"),
        Some(provider_authority.as_str()),
        "上游请求头是换过 Host 的那一份"
    );
    assert!(
        header(&dev.upstream_request_headers, "authorization").is_none(),
        "origin Authorization stripped on Anthropic route"
    );
    assert_eq!(
        header(&dev.upstream_request_headers, "x-api-key"),
        Some("sk…et"),
        "注入的 provider key 掩码 (x-api-key)"
    );
    // 上游（mock provider）的 SSE 响应头。
    let content_type = header(&dev.response_headers, "content-type").expect("content-type");
    assert!(content_type.contains("text/event-stream"), "{content_type}");
    let json = serde_json::to_string(&flow).unwrap();
    assert!(!json.contains("sk-mock-secret"), "{json}");
    assert!(!json.contains("origin-secret"), "{json}");
}

/// 上游连接失败（502）：失败行同样带完整请求——默认模式带正文，开发模式
/// 另带 query/请求头/本应发出的上游请求头（响应头为空，因为没收到响应）。
#[tokio::test]
async fn upstream_failure_row_carries_full_request() {
    let dead = dead_port().await;

    // 默认模式（storeBodies 开、devMode 关）。
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = spawn_route_to_provider(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        dead,
        "sess-502",
        test_config(),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let body: serde_json::Value = serde_json::from_str(ANTHROPIC_BODY).unwrap();
    // 记录的是客户端发出的原始请求（route 改写后的转发体不入 requestBody）。
    let sent_body = body.to_string();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 502);
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages" && r.outcome == FlowOutcome::UpstreamError,
        Duration::from_secs(5),
    )
    .await
    .expect("502 flow record");
    assert_eq!(flow.status, 502);
    assert_eq!(flow.decision, "route");
    assert_eq!(
        flow.request_body.as_deref(),
        Some(sent_body.as_str()),
        "失败行带完整请求正文"
    );
    assert!(flow.response_body.is_none());
    assert!(flow.dev.is_none(), "默认模式不采集: {flow:?}");

    // 开发模式。
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = spawn_route_to_provider(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        dead,
        "sess-502-dev",
        dev_config(true),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let (status, _, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages?beta=1",
        &[("Authorization", "Bearer origin-secret")],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 502);
    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages" && r.outcome == FlowOutcome::UpstreamError,
        Duration::from_secs(5),
    )
    .await
    .expect("502 dev flow record");
    assert_eq!(flow.request_body.as_deref(), Some(sent_body.as_str()));
    let dev = flow
        .dev
        .as_ref()
        .expect("dev capture on failure row: {flow:?}");
    assert_eq!(dev.query.as_deref(), Some("beta=1"));
    assert_eq!(
        dev.upstream_url,
        format!("http://127.0.0.1:{dead}/v1/messages?beta=1")
    );
    assert_eq!(
        header(&dev.request_headers, "authorization"),
        Some("Bearer or…et")
    );
    assert!(header(&dev.upstream_request_headers, "authorization").is_none());
    assert_eq!(
        header(&dev.upstream_request_headers, "x-api-key"),
        Some("sk…et")
    );
    assert!(dev.response_headers.is_empty(), "{dev:?}");
    let json = serde_json::to_string(&flow).unwrap();
    assert!(!json.contains("sk-mock-secret"), "{json}");
    assert!(!json.contains("origin-secret"), "{json}");
}

/// WS relay 行（devMode）：握手 query 与客户端握手头、发给上游的握手头、
/// 上游 101 应答头入记录；默认模式的 WS 行 dev 缺席。
#[tokio::test]
async fn dev_mode_ws_relay_row_carries_handshake_headers_and_query() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        dev_config(true),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let ca_cert = eco.ca_cert_der();

    let mut conn = support::ws_connect_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        "/backend-api/codex/responses?session_id=s-42&access_token=tok_1234567890abc",
        &ca_cert,
    )
    .await;
    conn.send(&ws::Frame {
        fin: true,
        opcode: ws::Opcode::Text,
        payload: bytes::Bytes::from_static(b"hi"),
    })
    .await;
    let echoed = conn
        .recv_timeout(Duration::from_secs(5))
        .await
        .expect("echo");
    assert_eq!(echoed.payload.as_ref(), b"hi");
    conn.send(&ws::Frame::close(ws::CLOSE_NORMAL, "bye")).await;
    let _ = conn.recv_timeout(Duration::from_secs(5)).await;

    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.status == 101 && r.streaming && r.dev.is_some(),
        Duration::from_secs(5),
    )
    .await
    .expect("ws dev flow record");
    let dev = record.dev.as_ref().expect("dev capture");
    // 非凭据参数原样；access_token 值掩码（17 字符 → 首尾各 3）。
    assert_eq!(
        dev.query.as_deref(),
        Some("session_id=s-42&access_token=tok…abc")
    );
    assert_eq!(
        dev.upstream_url,
        format!(
            "wss://{}:{}/backend-api/codex/responses?session_id=s-42&access_token=tok…abc",
            eco.known_host(),
            eco.ws_tls_port()
        )
    );
    let expected_host = format!("{}:{}", eco.known_host(), eco.ws_tls_port());
    assert_eq!(
        header(&dev.request_headers, "host"),
        Some(expected_host.as_str())
    );
    // sec-websocket-key 不是凭据，原样可见。
    assert_eq!(
        header(&dev.request_headers, "sec-websocket-key"),
        Some("dGhlIHNhbXBsZSBub25jZQ==")
    );
    assert_eq!(
        header(&dev.upstream_request_headers, "host"),
        Some(expected_host.as_str()),
        "发给上游的握手头"
    );
    // 上游 101 应答头。
    assert!(
        header(&dev.response_headers, "sec-websocket-accept")
            .is_some_and(|accept| !accept.is_empty()),
        "{:?}",
        dev.response_headers
    );
    let json = serde_json::to_string(&record).unwrap();
    assert!(!json.contains("tok_1234567890abc"), "{json}");

    // 默认模式：同一链路的 WS 行 dev 缺席。
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..LlmTestSetup::default()
        },
    )
    .await;
    let ca_cert = eco.ca_cert_der();
    let mut conn = support::ws_connect_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        eco.ws_tls_port(),
        eco.ws_codex_path(),
        &ca_cert,
    )
    .await;
    conn.send(&ws::Frame::close(ws::CLOSE_NORMAL, "bye")).await;
    let _ = conn.recv_timeout(Duration::from_secs(5)).await;
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.status == 101 && r.streaming,
        Duration::from_secs(5),
    )
    .await
    .expect("ws flow record");
    assert!(record.dev.is_none(), "默认模式 WS 行无 dev: {record:?}");
}

// =====================================================================
// 8. 大文件上传 Fast-Path、溢写临时文件与二进制响应屏蔽
// =====================================================================

#[tokio::test]
async fn fast_path_streams_large_binary_upload_omitting_request_body_while_keeping_response_text() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let mut config = test_config();
    // 故意把内存检查阈值设得很小，验证 multipart 上传不进内存检查且不受其限制。
    config.upload.in_memory_inspect_bytes = 1024;
    config.upload.max_inspect_body_bytes = 2048;

    let providers = provider_registry("http://placeholder.invalid");
    let (eco, _provider_unused) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        OrderedRuleStore::new(),
        "sess-fastpath",
        config,
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let payload = vec![b'F'; 256 * 1024];
    let tls =
        tls_connect_via_proxy(eco.frontend_port(), eco.known_host(), origin_port, &ca_cert).await;
    let io = hyper_util::rt::TokioIo::new(tls);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let req = hyper::Request::builder()
        .method(hyper::Method::POST)
        .uri(format!(
            "https://{}:{origin_port}/v1/files",
            eco.known_host()
        ))
        .header(
            hyper::header::CONTENT_TYPE,
            "multipart/form-data; boundary=qioqio-boundary",
        )
        .body(http_body_util::Full::new(bytes::Bytes::from(
            payload.clone(),
        )))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let resp_bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let resp_text = String::from_utf8_lossy(&resp_bytes);
    assert!(
        resp_text.contains(&format!("body_len={}", payload.len())),
        "origin must receive exact full upload: {resp_text}"
    );

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/files",
        Duration::from_secs(5),
    )
    .await
    .expect("fast-path flow");
    assert_eq!(flow.bytes_to_upstream, payload.len() as u64);
    assert!(
        flow.request_binary_omitted,
        "multipart 大文件请求应跳过正文捕获"
    );
    assert!(flow.request_body.is_none());
    assert!(
        flow.response_body
            .as_deref()
            .is_some_and(|s| s.contains("origin-echo")),
        "大文件上传的文本响应仍应保留: {:?}",
        flow.response_body
    );
}

#[tokio::test]
async fn spilled_llm_json_rewrites_model_adjusts_content_length_and_cleans_spool() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let spool_dir = std::env::temp_dir().join(format!(
        "qioqio-gw-spill-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut config = test_config();
    config.upload.in_memory_inspect_bytes = 4 * 1024;
    config.upload.spool_dir = Some(spool_dir.clone());

    let providers = provider_registry("http://placeholder.invalid");
    let (eco, provider) = spawn_route_eco_with_config(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        providers,
        route_rule(),
        "sess-spill",
        config,
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let big_body = serde_json::json!({
        "model": "claude-sonnet-4-20250514",
        "max_tokens": 64,
        "stream": false,
        "messages": [{"role": "user", "content": "A".repeat(80 * 1024)}]
    });
    let expected_host = format!("{}:{origin_port}", eco.known_host());
    let (status, resp_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Host", expected_host.as_str())],
        &big_body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&resp_bytes));

    let seen = provider.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body["model"], "mock-strong");
    assert_eq!(
        seen[0].body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .len(),
        80 * 1024
    );

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("spilled flow");
    assert_eq!(flow.original_model, "claude-sonnet-4-20250514");
    assert!(flow.request_modified);
    assert!(
        flow.request_body_truncated,
        "超出默认 64KiB/侧或溢写预览上限时标记截断"
    );

    // 等待异步 feeder task 退出并确认 .spool 已被清理。
    for _ in 0..20 {
        let count = std::fs::read_dir(&spool_dir)
            .map(Iterator::count)
            .unwrap_or(0);
        if count == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let leftover = std::fs::read_dir(&spool_dir)
        .map(Iterator::count)
        .unwrap_or(0);
    assert_eq!(leftover, 0, "spool files must be cleaned up");
    let _ = std::fs::remove_dir_all(&spool_dir);
}

#[tokio::test]
async fn binary_download_in_dev_mode_delivers_exact_bytes_and_omits_capture() {
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;

    let binary_payload = {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend(vec![0x42u8; 32 * 1024]);
        v
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let bin_port = listener.local_addr().unwrap().port();
    let payload_for_srv = binary_payload.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_for_srv.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |_req: hyper::Request<hyper::body::Incoming>| {
                    let payload = payload.clone();
                    async move {
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .status(200)
                                .header(hyper::header::CONTENT_TYPE, "application/octet-stream")
                                .body(http_body_util::Full::new(bytes::Bytes::from(payload)))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = spawn_route_to_provider(
        Arc::clone(&sink),
        Arc::clone(&recorder),
        bin_port,
        "sess-bindl",
        dev_config(true),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let body = serde_json::json!({
        "model": "claude-sonnet-4",
        "messages": [{"role": "user", "content": "download"}]
    });
    let expected_host = format!("{}:{origin_port}", eco.known_host());
    let (status, got_bytes, _) = support::https_post(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[("Host", expected_host.as_str())],
        &body,
        &ca_cert,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(got_bytes, binary_payload);

    let flow = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("binary download flow");
    assert!(
        flow.response_binary_omitted,
        "devMode 下二进制下载也必须跳过捕获"
    );
    assert!(flow.response_body.is_none());
    assert_eq!(flow.bytes_to_client, binary_payload.len() as u64);
}
