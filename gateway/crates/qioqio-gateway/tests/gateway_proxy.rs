//! qioqio-gateway loopback 集成测试（无公网依赖）。
//!
//! 覆盖面（对应阶段任务清单）：
//! 1. absolute-form HTTP/1.1 代理（origin-form 400、Host 合成、大 body、流式）
//! 2. HTTPS CONNECT（未知 endpoint raw tunnel、已知 endpoint → MITM 链路、
//!    MITM down → known 502 fail-closed）
//! 3. TLS MITM（测试 CA、SAN=host、ALPN http/1.1 与 h2、明文 entry）
//! 4. pre-TLS policy 接线（global bypass 压过 known endpoint）
//! 5. body limit（413）
//! 6. 客户端取消/断流（前端继续服务新连接）
//! 7. 内部 token 拒绝（403）、会话凭据拒绝（407）、防代理环 403
//! 8. 端口校验（listen==mitm、upstream 撞服务端口、auto upstream 拒绝）

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Method, Request};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use qioqio_contract::{AttributionConfidence, FlowKind, UsageQuality};
use qioqio_gateway::events::CaptureSink;
use qioqio_gateway::flow::{FlowOutcome, FlowRecorder};
use qioqio_gateway::{
    FixedIdentityResolver, FrontendDeps, FrontendServer, GatewayConfig, GatewayError, Limits,
    MitmDeps, MitmServer, PolicyPlane, UpstreamRoute,
};
use qioqio_policy::{AppIdentity, BypassConfig, EndpointRegistry, OrderedRuleStore};
use support::{
    TestEcosystem, http_get_via_mitm, https_get_with_alpn, https_post_with_alpn, raw_http,
    sse_llm_expected_bytes, target_port_of, test_config, tls_connect_via_proxy_with_alpn,
    wait_for_event, wait_for_event_matching, wait_for_flow,
};

async fn spawn_ecosystem(
    sink: Arc<CaptureSink>,
    overrides: impl FnOnce(&mut GatewayConfig),
) -> TestEcosystem {
    spawn_ecosystem_with_bypass(sink, overrides, BypassConfig::empty()).await
}

async fn spawn_ecosystem_with_bypass(
    sink: Arc<CaptureSink>,
    overrides: impl FnOnce(&mut GatewayConfig),
    bypass: BypassConfig,
) -> TestEcosystem {
    let mut config = test_config();
    overrides(&mut config);
    TestEcosystem::spawn(sink, config, bypass).await
}

fn frontend_deps(sink: Arc<CaptureSink>, policy: Arc<PolicyPlane>) -> Arc<FrontendDeps> {
    Arc::new(FrontendDeps {
        policy,
        sink,
        resolver: Arc::new(FixedIdentityResolver::new(known_identity())),
        flow: None,
        fingerprints: None,
    })
}

fn known_identity() -> AppIdentity {
    AppIdentity {
        name: "test-agent".to_string(),
        executable: "/usr/local/bin/test-agent".to_string(),
        pid: Some(4242),
        source: qioqio_contract::AttributionSource::CliWrapper,
        confidence: AttributionConfidence::Authoritative,
        ..AppIdentity::default()
    }
}

// ---------------------------------------------------------------------
// 1. absolute-form HTTP/1.1
// ---------------------------------------------------------------------

#[tokio::test]
async fn absolute_form_http_unknown_endpoint_forwarded_raw() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");

    let (status, body, headers) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET http://127.0.0.1:{origin_port}/echo?q=1 HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status, 200, "status line/body: {body}");
    assert!(
        body.contains("echo"),
        "origin echo must pass through: {body}"
    );
    // 事件链：decision(passthrough) + connection.closed。
    let decisions: Vec<_> = sink
        .snapshot()
        .into_iter()
        .filter(|(name, _)| name == "decision")
        .collect();
    assert!(
        decisions
            .iter()
            .any(|(_, fields)| fields["decision"] == "passthrough" && fields["phase"] == "request"),
        "request-phase passthrough decision expected: {decisions:?}"
    );
    // 明文入口的 request 阶段决策事件同样带 method（extra 载荷；
    // 真机复核：request 阶段 decision 事件缺 method，事后无法判别 GET/POST）。
    assert!(
        decisions
            .iter()
            .any(|(_, fields)| fields["phase"] == "request" && fields["extra"]["method"] == "GET"),
        "frontend request decision must carry method: {decisions:?}"
    );
    assert!(
        wait_for_event(&sink, "connection.closed", Duration::from_secs(2)).await,
        "events={:?}",
        sink.snapshot()
    );
    let _ = headers;
}

#[tokio::test]
async fn origin_form_request_is_rejected_400() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(sink, |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET /echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(
        status, 400,
        "origin-form must be rejected (absolute-form only)"
    );
    assert!(body.contains("absolute-form"), "{body}");
}

#[tokio::test]
async fn large_body_round_trip_within_limit() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(sink, |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let payload = "x".repeat(512 * 1024);
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "POST http://127.0.0.1:{origin_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        ),
    )
    .await;
    assert_eq!(status, 200);
    // origin 回显收到的 body 长度：512KiB 全量到达 = round-trip。
    assert!(
        body.contains("body_len=524288"),
        "512KiB body must round-trip: {body}"
    );
}

#[tokio::test]
async fn sse_streaming_is_not_buffered() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(sink, |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let (status, first_chunk_delay_ms, total_delay_ms) = support::sse_first_chunk_timing(
        eco.frontend_port(),
        &format!("http://127.0.0.1:{origin_port}/sse"),
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        first_chunk_delay_ms + 150 < total_delay_ms,
        "first chunk ({first_chunk_delay_ms}ms) must arrive well before stream end ({total_delay_ms}ms)"
    );
}

#[tokio::test]
async fn request_over_body_limit_is_413() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |config| {
        config.limits = Limits {
            max_request_body_bytes: 1024,
            ..Limits::default()
        };
    })
    .await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let payload = "y".repeat(4096);
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "POST http://127.0.0.1:{origin_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        ),
    )
    .await;
    assert_eq!(status, 413, "over-limit body must be rejected: {body}");
    assert!(body.contains("exceeds configured limit"), "{body}");
}

// ---------------------------------------------------------------------
// 2. CONNECT / raw tunnel
// ---------------------------------------------------------------------

#[tokio::test]
async fn connect_unknown_endpoint_raw_tunnel_relay_bytes() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    // TLS 直连 origin（不经过 MITM）拿到基准响应。
    let origin_port = target_port_of(&eco, "origin_tls");
    // 经 frontend 的 CONNECT 隧道做同样请求：响应字节必须一致（无 MITM）。
    let ca_cert = eco.ca_cert_der();
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        "127.0.0.1",
        origin_port,
        "/echo",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200, "raw tunnel must not MITM: {body}");
    assert!(body.contains("origin-echo"), "{body}");
    // pre-TLS 决策为 passthrough。
    let events = sink.snapshot();
    assert!(
        events.iter().any(|(name, fields)| name == "decision"
            && fields["phase"] == "pre_tls"
            && fields["decision"] == "passthrough"),
        "pre_tls passthrough expected: {events:?}"
    );
    let counted = wait_for_event_matching(
        &sink,
        |name, fields| {
            name == "connection.closed"
                && fields["bytes_to_upstream"].as_u64().unwrap_or(0) > 0
                && fields["bytes_to_client"].as_u64().unwrap_or(0) > 0
        },
        Duration::from_secs(3),
    )
    .await;
    assert!(
        counted,
        "tunnel close + byte counts must be recorded: {:?}",
        sink.snapshot()
    );
}

#[tokio::test]
async fn connect_unknown_endpoint_records_exactly_one_tunnel_flow() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    // CONNECT 到 127.0.0.1（非 registry host）→ pre-TLS passthrough raw tunnel。
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        "127.0.0.1",
        origin_port,
        "/echo",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200, "raw tunnel must serve the request: {body}");
    assert!(body.contains("origin-echo"), "{body}");

    // 隧道结束必须恰好落 1 条 kind=tunnel 记录（metadata-only）。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| {
            r.listener == "frontend"
                && r.kind == FlowKind::Tunnel
                && r.method == "CONNECT"
                && r.host == "127.0.0.1"
                && r.port == origin_port
                && r.path.is_empty()
                && r.decision == "passthrough"
                && r.outcome == FlowOutcome::Completed
                && r.status == 200
                && r.bytes_to_upstream > 0
                && r.bytes_to_client > 0
                && r.usage.is_none()
        },
        Duration::from_secs(5),
    )
    .await
    .expect("frontend must record exactly one tunnel flow row");
    assert_eq!(record.app, "test-agent", "identity reaches the tunnel row");
    // pre-TLS 决策的评估轨迹随隧道行落盘（未知 endpoint → endpoint-registry
    // 未命中步），/api/requests 的 tunnel 行 trace 不再恒空。
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "endpoint-registry" && !step.matched),
        "tunnel row must carry the pre-TLS trace: {record:?}"
    );
    assert_eq!(record.selected_rule_id, "", "unknown endpoint 未命中规则");
    let records = recorder.snapshot();
    assert_eq!(
        records.len(),
        1,
        "exactly one record (no doubles): {records:?}"
    );
}

#[tokio::test]
async fn connect_known_endpoint_records_http_flow_not_tunnel() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    // 走 MITM 的已知 endpoint CONNECT。
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.listener == "mitm" && r.path == "/v1/messages",
        Duration::from_secs(5),
    )
    .await
    .expect("mitm http flow row");
    assert_eq!(record.kind, FlowKind::Http);
    // method 不再缺失（此前恒空串）。
    assert_eq!(record.method, "GET", "mitm row must carry the real method");
    // 已知 endpoint（无规则 → default keep）：决策词/endpoint/规则身份/trace
    // 全部落进 FlowRecord（/api/requests/{id}.trace 的数据源）。
    assert_eq!(
        record.decision, "keep",
        "no rules → default keep: {record:?}"
    );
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
    // CONNECT 自身不落隧道行（不重复计数）。
    let records = recorder.snapshot();
    assert!(
        records.iter().all(|r| r.kind != FlowKind::Tunnel),
        "mitm'd CONNECT must not also produce a tunnel row: {records:?}"
    );
    assert_eq!(records.len(), 1, "exactly the http row: {records:?}");
}

#[tokio::test]
async fn mitm_known_host_non_routed_request_records_passthrough_trace() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    // 真机 2026-11-23 场景的 loopback 复现：已知 host（CONNECT 命中
    // ep-local-test → 进 MITM），但请求 path 不在该 endpoint 的 routes 里
    //（内置注册表对 /v1/messages 只登记 POST——该精确组合由
    // src/mitm.rs 的 base_flow_record 单测钉住）→ request 阶段 passthrough
    // （endpoint 声明 https → 原样 TLS 转发 origin）。
    let tls_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        tls_port,
        "/v1/healthz",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200, "non-routed path must still relay: {body}");
    assert!(body.contains("origin-echo"), "{body}");

    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.listener == "mitm" && r.path == "/v1/healthz",
        Duration::from_secs(5),
    )
    .await
    .expect("mitm http flow row for non-routed request");
    assert_eq!(record.decision, "passthrough", "{record:?}");
    assert_eq!(record.endpoint_id, "", "非路由请求无 endpoint");
    assert_eq!(record.method, "GET");
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "endpoint-registry" && !step.matched),
        "trace must explain the registry miss: {record:?}"
    );
    // 决策事件带 method（真机复核：request 阶段 decision 事件缺 method）。
    assert!(
        wait_for_event_matching(
            &sink,
            |name, fields| {
                name == "decision"
                    && fields["listener"] == "mitm"
                    && fields["phase"] == "request"
                    && fields["method"] == "GET"
            },
            Duration::from_secs(3)
        )
        .await,
        "request-phase decision must carry method: {:?}",
        sink.snapshot()
    );
}

#[tokio::test]
async fn connect_global_bypass_records_exactly_one_bypass_tunnel_flow() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let bypass = BypassConfig::from_json(
        &serde_json::json!({"global_bypass_hosts": ["localhost"]}),
        None,
    )
    .unwrap();
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        bypass,
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    // global bypass 命中 known host → raw tunnel + decision=bypass。
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("tls-origin-echo"), "{body}");
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| {
            r.kind == FlowKind::Tunnel
                && r.decision == "bypass"
                && r.method == "CONNECT"
                && r.host == eco.known_host()
                && r.port == origin_port
                && r.outcome == FlowOutcome::Completed
                && r.bytes_to_upstream > 0
                && r.bytes_to_client > 0
        },
        Duration::from_secs(5),
    )
    .await
    .expect("bypass tunnel flow row");
    // bypass 硬门的评估轨迹同样随隧道行落盘。
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "pre-tls:global-bypass" && step.matched),
        "bypass tunnel row must carry the hard-gate trace: {record:?}"
    );
    let records = recorder.snapshot();
    assert_eq!(records.len(), 1, "exactly one bypass row: {records:?}");
}

#[tokio::test]
async fn connect_known_endpoint_goes_through_mitm_with_tls() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 信任网关 CA 的客户端 → leaf 证书由网关动态签发，请求成功终止于 MITM。
    // 伪造的内部头在 TLS 内部注入，转发 origin 前必须被剥离。
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[
            ("x-agent-router-token", "spoofed"),
            ("x-mock-protocol", "spoofed"),
        ],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200, "MITM'd request must succeed: {body}");
    assert!(body.contains("tls-origin-echo"), "{body}");
    // origin 侧确认：请求头里没有伪造的内部头。
    let seen_headers = eco.origin_seen_headers();
    let seen = seen_headers.lock().unwrap().join("\n");
    assert!(
        !seen.contains("x-agent-router-token"),
        "internal headers must be stripped before origin: {seen}"
    );
    assert!(!seen.contains("x-mock-protocol"), "{seen}");

    // 事件链：pre_tls keep/route → MITM request 阶段 decision(listener=mitm，
    // 带 method——真机复核：request 阶段 decision 事件缺 method)。
    let identity_reached = wait_for_event_matching(
        &sink,
        |name, fields| {
            name == "decision"
                && fields["listener"] == "mitm"
                && fields["app"] == "test-agent"
                && fields["confidence"] == "authoritative"
                && fields["method"] == "GET"
        },
        Duration::from_secs(3),
    )
    .await;
    let events = sink.snapshot();
    assert!(
        events.iter().any(|(name, fields)| name == "decision"
            && fields["phase"] == "pre_tls"
            && fields["decision"] == "gateway"),
        "pre_tls gateway decision expected: {events:?}"
    );
    assert!(
        identity_reached,
        "identity payload must reach the mitm listener: {events:?}"
    );
}

#[tokio::test]
async fn connect_global_bypass_overrides_known_endpoint() {
    let sink = Arc::new(CaptureSink::default());
    // global bypass 声明 known host → bypass 必须压过 endpoint keep（pre-TLS）。
    let bypass = BypassConfig::from_json(
        &serde_json::json!({"global_bypass_hosts": ["localhost"]}),
        None,
    )
    .unwrap();
    let eco = spawn_ecosystem_with_bypass(Arc::clone(&sink), |_| {}, bypass).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("tls-origin-echo"), "{body}");
    let events = sink.snapshot();
    assert!(
        events.iter().any(|(name, fields)| name == "decision"
            && fields["phase"] == "pre_tls"
            && fields["reason"] == "global_bypass"),
        "global bypass must win pre-TLS: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|(name, fields)| name == "decision" && fields["listener"] == "mitm"),
        "bypassed host must never reach the mitm listener: {events:?}"
    );
}

#[tokio::test]
async fn connect_with_mitm_down_fails_closed_502() {
    let sink = Arc::new(CaptureSink::default());
    let eco = TestEcosystem::spawn_frontend_only(
        sink,
        {
            let mut config = test_config();
            // frontend 指向一个不存在的 MITM 端口。
            config.mitm_port = 59999;
            config
        },
        BypassConfig::empty(),
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &ca_cert,
        b"http/1.1",
    )
    .await;
    assert_eq!(
        status, 502,
        "known endpoint with mitm down must fail closed: {body}"
    );
}

// ---------------------------------------------------------------------
// 3. MITM listener 自身
// ---------------------------------------------------------------------

#[tokio::test]
async fn mitm_rejects_missing_internal_token_403() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let mitm_port = eco.mitm_port();

    // 直接连 MITM（不带 token）。
    let (status, body) = https_get_with_alpn(
        mitm_port,
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &eco.ca_cert_der(),
        b"http/1.1",
    )
    .await;
    assert_eq!(status, 403, "missing token must be rejected: {body}");
    assert!(wait_for_event(&sink, "internal_connect_rejected", Duration::from_secs(2)).await);
}

#[tokio::test]
async fn mitm_rejects_wrong_internal_token_403() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_tls");

    // 带 CONNECT + 错误 token。
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", eco.mitm_port()))
        .await
        .unwrap();
    let request = format!(
        "CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\nX-Agent-Router-Token: wrong-token\r\n\r\n",
        eco.known_host(),
        origin_port,
        eco.known_host(),
        origin_port
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    assert!(text.starts_with("HTTP/1.1 403"), "{text}");
    assert!(!text.contains("internal_connect_rejected"));
    drop(stream);

    // 事件确认 invalid token 原因。
    let events = sink.snapshot();
    assert!(
        events
            .iter()
            .any(|(name, fields)| name == "internal_connect_rejected"
                && fields["reason"] == "invalid_internal_token"),
        "{events:?}"
    );
}

#[tokio::test]
async fn mitm_h2_alpn_end_to_end() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // 客户端只声明 h2 → MITM 协商 h2（hyper h2 处理），请求翻译为 h1 上游。
    let (status, body) = https_get_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
        &[],
        &ca_cert,
        b"h2",
    )
    .await;
    assert_eq!(status, 200, "h2 through MITM must work: {body}");
    assert!(body.contains("tls-origin-echo"), "{body}");

    // h2 GET 经 MITM 恰好落 1 条 http FlowRecord（t-h2-flow-guard：不重复、
    // 不缺行；已 MITM 的 CONNECT 不再产生隧道行）。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.listener == "mitm" && r.path == "/v1/messages" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("h2 GET must record exactly one completed flow row");
    assert_eq!(record.kind, FlowKind::Http);
    assert_eq!(record.method, "GET", "{record:?}");
    assert_eq!(record.status, 200);
    assert_eq!(
        record.decision, "keep",
        "no rules → default keep: {record:?}"
    );
    // 规则身份断言（t-h2-recorder 残余）：default keep 的规则身份与轨迹。
    assert_eq!(record.selected_rule_id, "default", "{record:?}");
    assert!(
        !record.rule_name.is_empty(),
        "rule_name 非空（default 命中）: {record:?}"
    );
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "default" && step.matched),
        "h2 row must carry the default-rule trace step: {record:?}"
    );
    assert!(!record.streaming, "text/plain 响应非流式: {record:?}");
    let records = recorder.snapshot();
    assert_eq!(records.len(), 1, "exactly one h2 row: {records:?}");

    // MITM 侧决策事件带 alpn=h2（connection.closed）。
    let found = wait_for_event_matching(
        &sink,
        |name, fields| {
            name == "connection.closed" && fields["role"] == "mitm" && fields["alpn"] == "h2"
        },
        Duration::from_secs(3),
    )
    .await;
    assert!(
        found,
        "mitm h2 session must be recorded: {:?}",
        sink.snapshot()
    );
}

/// h2（claude 实际 ALPN）POST+SSE 经 MITM：恰好 1 条 Completed 记录，
/// method=POST、streaming=true、usage 为上游真实值（usage 解析挂在 h2 路径）。
#[tokio::test]
async fn mitm_h2_post_sse_records_exactly_one_completed_flow() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    let request_body = serde_json::json!({
        "model": "claude-sonnet-4",
        "max_tokens": 64,
        "stream": true,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let (status, sse_body, headers) = https_post_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/sse-llm",
        &[],
        &request_body,
        &ca_cert,
        b"h2",
    )
    .await;
    assert_eq!(
        status, 200,
        "h2 POST+SSE through MITM must work: {sse_body}"
    );
    assert!(
        headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("content-type")
                && value.contains("text/event-stream")),
        "SSE content-type expected: {headers:?}"
    );
    // 读尽 SSE：字节与 origin 原样一致（usage 解析不得改变内容/顺序）。
    assert_eq!(
        sse_body.into_bytes(),
        sse_llm_expected_bytes(),
        "SSE bytes must be byte-identical end to end"
    );

    // 恰好 1 条 Completed：method/streaming/usage 全部来自 h2 真实链路。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/sse-llm" && r.outcome == FlowOutcome::Completed,
        Duration::from_secs(5),
    )
    .await
    .expect("h2 POST+SSE must record exactly one completed flow row");
    assert_eq!(record.listener, "mitm");
    assert_eq!(record.kind, FlowKind::Http);
    assert_eq!(record.method, "POST", "{record:?}");
    assert!(record.streaming, "{record:?}");
    assert_eq!(record.status, 200);
    assert_eq!(
        record.decision, "keep",
        "endpoint hit → default keep: {record:?}"
    );
    // 规则身份断言（t-h2-recorder 残余）：default keep 的规则身份与轨迹。
    assert_eq!(record.selected_rule_id, "default", "{record:?}");
    assert!(
        !record.rule_name.is_empty(),
        "rule_name 非空（default 命中）: {record:?}"
    );
    assert!(
        record
            .trace
            .iter()
            .any(|step| step.rule_id == "default" && step.matched),
        "h2 SSE row must carry the default-rule trace step: {record:?}"
    );
    let usage = record
        .usage
        .expect("usage must be parsed from upstream SSE over h2");
    assert_eq!(usage.quality, UsageQuality::Upstream);
    assert_eq!(
        (usage.tokens_in, usage.tokens_out, usage.cached),
        (35, 17, 4),
        "usage must equal the real upstream values: {usage:?}"
    );
    let records = recorder.snapshot();
    assert_eq!(records.len(), 1, "exactly one h2 row: {records:?}");
}

/// h2 客户端读到首块后中断流：drop response body → hyper h2 client 对该
/// stream 发 RST_STREAM(CANCEL)（等价 abort 手段；随后 drop sender 关连接）。
/// 守卫：取消传导到 origin，且恰好 1 条 ClientCancelled（tap Drop 唯一终态，
/// 不出现 Completed 双记录）。
#[tokio::test]
async fn mitm_h2_client_abort_records_exactly_one_client_cancelled() {
    let sink = Arc::new(CaptureSink::default());
    let recorder = Arc::new(FlowRecorder::new());
    let eco = TestEcosystem::spawn_with_llm(
        Arc::clone(&sink),
        test_config(),
        BypassConfig::empty(),
        support::LlmTestSetup {
            flow: Some(Arc::clone(&recorder)),
            ..support::LlmTestSetup::default()
        },
    )
    .await;
    let origin_port = target_port_of(&eco, "origin_tls");
    let ca_cert = eco.ca_cert_der();

    // h2 client：POST /sse-cancel（持续 SSE 流，最长 8s）。
    let tls = tls_connect_via_proxy_with_alpn(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        &ca_cert,
        b"h2",
    )
    .await;
    let io = TokioIo::new(tls);
    let (mut sender, connection) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
        .handshake(io)
        .await
        .expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "https://{}:{}/sse-cancel",
            eco.known_host(),
            origin_port
        ))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            r#"{"model":"claude-sonnet-4","stream":true}"#.to_string(),
        )))
        .unwrap();
    let response = sender.send_request(request).await.expect("h2 request");
    assert_eq!(response.status(), 200, "SSE head must arrive over h2");

    // 读到首个数据块后中断：drop body（RST_STREAM CANCEL）+ drop sender。
    let mut body = response.into_body();
    let mut got_first_chunk = false;
    let first = tokio::time::timeout(
        Duration::from_secs(5),
        http_body_util::BodyExt::frame(&mut body),
    )
    .await;
    if let Ok(Some(Ok(frame))) = first
        && frame.data_ref().is_some()
    {
        got_first_chunk = true;
    }
    assert!(
        got_first_chunk,
        "must receive the first SSE chunk before abort: {:?}",
        recorder.snapshot()
    );
    drop(body);
    drop(sender);

    // 取消传导到 origin（upstream send 失败置位 observed 标记）。
    let observed = eco.sse_cancel_observed();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !observed.load(Ordering::SeqCst) {
        if std::time::Instant::now() > deadline {
            panic!(
                "upstream must observe the h2 client abort: {:?}",
                recorder.snapshot()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 恰好 1 条 ClientCancelled（唯一终态；无 Completed 双记录）。
    let record = wait_for_flow(
        recorder.as_ref(),
        |r| r.path == "/sse-cancel" && r.outcome == FlowOutcome::ClientCancelled,
        Duration::from_secs(5),
    )
    .await
    .expect("h2 abort must record exactly one client_cancelled row");
    assert_eq!(record.method, "POST", "{record:?}");
    assert!(record.streaming, "{record:?}");
    assert!(record.bytes_to_client > 0, "{record:?}");
    let records = recorder.snapshot();
    assert_eq!(
        records.len(),
        1,
        "exactly one client_cancelled row: {records:?}"
    );
}

#[tokio::test]
async fn mitm_plain_entry_forwards_known_http_endpoint() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");

    let (status, body) = http_get_via_mitm(
        eco.frontend_port(),
        eco.known_host(),
        origin_port,
        "/v1/messages",
    )
    .await;
    assert_eq!(status, 200, "plain known endpoint via MITM: {body}");
    assert!(body.contains("origin-echo"), "{body}");
    // 明文 entry 也要有 token 门禁已过的记录（无 internal_connect_rejected）。
    let events = sink.snapshot();
    assert!(
        !events
            .iter()
            .any(|(name, _)| name == "internal_connect_rejected"),
        "frontend-supplied token must pass: {events:?}"
    );
    assert!(
        wait_for_event_matching(
            &sink,
            |name, fields| { name == "decision" && fields["listener"] == "mitm" },
            Duration::from_secs(2)
        )
        .await,
        "{events:?}"
    );
}

#[tokio::test]
async fn websocket_upgrade_to_known_endpoint_is_501_with_event() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET http://{}:{}/v1/realtime HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nConnection: close\r\n\r\n",
            eco.known_host(),
            origin_port,
            eco.known_host(),
            origin_port
        ),
    )
    .await;
    assert_eq!(
        status, 501,
        "plain-WS through MITM must be explicit: {body}"
    );
    assert!(sink.contains("websocket_not_supported"));
}

// ---------------------------------------------------------------------
// 4. 防代理环 / 会话凭据 / 取消
// ---------------------------------------------------------------------

#[tokio::test]
async fn proxy_loop_target_connect_is_403() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let mitm_port = eco.mitm_port();
    // CONNECT 指向自身 frontend 端口 → 403。
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            eco.frontend_port(),
            eco.frontend_port()
        ),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(sink.contains("proxy_loop_blocked"));
    // CONNECT 指向 MITM 端口同样拒绝（防止把 18081 当开放代理用）。
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            mitm_port, mitm_port
        ),
    )
    .await;
    assert_eq!(
        status,
        403,
        "status={status} body={body} mitm={mitm_port} events={:?}",
        sink.snapshot()
    );
}

#[tokio::test]
async fn wrong_session_credential_is_407() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |config| {
        config.session_secret = Some("launch-secret".to_string());
    })
    .await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET http://127.0.0.1:{origin_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nProxy-Authorization: Bearer wrong\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status, 407, "{body}");
    assert!(sink.contains("session_auth_rejected"));
}

#[tokio::test]
async fn correct_session_credential_is_accepted() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |config| {
        config.session_secret = Some("launch-secret".to_string());
    })
    .await;
    let origin_port = target_port_of(&eco, "origin_plain");
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET http://127.0.0.1:{origin_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nProxy-Authorization: Bearer launch-secret\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn client_cancellation_keeps_frontend_serving() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(Arc::clone(&sink), |_| {}).await;
    let origin_port = target_port_of(&eco, "origin_plain");

    // CONNECT 隧道内发起 SSE 请求，读到首 chunk 后突然断开。
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", eco.frontend_port()))
        .await
        .unwrap();
    let connect_request = format!(
        "CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n"
    );
    stream.write_all(connect_request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.unwrap();
        assert!(n > 0, "CONNECT head eof");
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    assert!(String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"));
    let inner =
        format!("GET /sse HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(inner.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 128];
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await;
    // 读到首 chunk 后突然断开（取消）。
    drop(stream);

    // 前端必须继续服务新连接。
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        &format!(
            "GET http://127.0.0.1:{origin_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(
        status, 200,
        "frontend must survive client cancellation: {body}"
    );
    assert!(
        wait_for_event_matching(
            &sink,
            |name, fields| { name == "connection.closed" && fields["reason"] == "raw_relay_done" },
            Duration::from_secs(3)
        )
        .await,
        "events={:?}",
        sink.snapshot()
    );
}

#[tokio::test]
async fn dead_origin_is_502() {
    let sink = Arc::new(CaptureSink::default());
    let eco = spawn_ecosystem(sink, |_| {}).await;
    // 注册表 host 指向未监听端口（origin_plain 特例：用占位死端口）。
    let (status, body, _) = raw_http(
        eco.frontend_port(),
        "GET http://127.0.0.1:59998/echo HTTP/1.1\r\nHost: 127.0.0.1:59998\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("upstream unavailable"), "{body}");
}

// ---------------------------------------------------------------------
// 5. 配置校验（防环 / token / upstream）
// ---------------------------------------------------------------------

#[tokio::test]
async fn config_rejects_listen_equals_mitm() {
    let mut config = test_config();
    config.frontend_port = 18080;
    config.mitm_port = 18080;
    let err = FrontendServer::bind(
        Arc::new(config),
        frontend_deps(Arc::new(CaptureSink::default()), policy_plane_builtin()),
    )
    .await;
    match err {
        Err(GatewayError::Config(violations)) => assert!(
            violations.iter().any(|v| v.code == "port_conflict"),
            "{violations:?}"
        ),
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("listen==mitm must be rejected"),
    }
}

#[tokio::test]
async fn config_rejects_upstream_hitting_service_port() {
    let mut config = test_config();
    config.frontend_port = 18080;
    config.mitm_port = 18081;
    config.upstream = UpstreamRoute::Http {
        host: "127.0.0.1".to_string(),
        port: 18080,
    };
    let err = FrontendServer::bind(
        Arc::new(config),
        frontend_deps(Arc::new(CaptureSink::default()), policy_plane_builtin()),
    )
    .await;
    match err {
        Err(GatewayError::Config(violations)) => assert!(
            violations.iter().any(|v| v.code == "upstream_conflict"),
            "{violations:?}"
        ),
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("upstream hitting service port must be rejected"),
    }
}

#[tokio::test]
async fn config_rejects_empty_internal_token() {
    let mut config = test_config();
    config.internal_token = String::new();
    let err = MitmServer::bind(
        Arc::new(config),
        Arc::new(MitmDeps {
            policy: policy_plane_builtin(),
            sink: Arc::new(CaptureSink::default()),
            ca: Arc::new(qioqio_gateway::tls::LeafCertAuthority::generate().unwrap()),
            upstream: Arc::new(qioqio_gateway::upstream::UpstreamConnector::new(
                UpstreamRoute::Direct,
                Duration::from_secs(5),
            )),
            upstream_tls: Arc::new(qioqio_gateway::tls::UpstreamTls::new(&[]).unwrap()),
            llm: None,
            flow: None,
            babeltele: None,
            egress: None,
            fingerprints: None,
            middleware: None,
            hooks: None,
            capability_bridge: None,
        }),
    )
    .await;
    match err {
        Err(GatewayError::Config(violations)) => assert!(
            violations
                .iter()
                .any(|v| v.code == "internal_token_missing"),
            "{violations:?}"
        ),
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("empty internal token must be rejected"),
    }
}

#[tokio::test]
async fn raw_tunnel_routes_through_explicit_upstream_proxy() {
    let sink = Arc::new(CaptureSink::default());

    // 假上游代理：记录 CONNECT 目标并回 200。
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let seen_targets: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let seen_targets = Arc::clone(&seen_targets);
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen = Arc::clone(&seen_targets);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    if let Some(target) = request
                        .strip_prefix("CONNECT ")
                        .and_then(|rest| rest.split(' ').next())
                    {
                        seen.lock().unwrap().push(target.to_string());
                    }
                    use tokio::io::AsyncWriteExt;
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                        .await;
                    // 隧道内回显一小段数据，证明双向往来。
                    let mut echo_buf = vec![0u8; 256];
                    if let Ok(Ok(n)) =
                        tokio::time::timeout(Duration::from_secs(2), sock.read(&mut echo_buf)).await
                    {
                        let _ = sock.write_all(&echo_buf[..n]).await;
                    }
                });
            }
        });
    }

    let eco = spawn_ecosystem(Arc::clone(&sink), |config| {
        config.upstream = UpstreamRoute::Http {
            host: "127.0.0.1".to_string(),
            port: proxy_port,
        };
    })
    .await;
    let origin_port = target_port_of(&eco, "origin_plain");

    // CONNECT 未知 endpoint → 经显式上游代理的隧道。
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", eco.frontend_port()))
        .await
        .unwrap();
    let request = format!(
        "CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.unwrap();
        assert!(n > 0);
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
        "tunnel established via upstream proxy: {}",
        String::from_utf8_lossy(&head)
    );
    // 隧道内写数据 → 假代理回显 → 数据经 proxy 双向流动。
    stream.write_all(b"via-proxy").await.unwrap();
    let mut echo = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut echo)).await;
    assert!(
        String::from_utf8_lossy(&echo).contains("via-proxy"),
        "echo through proxy tunnel: {}",
        String::from_utf8_lossy(&echo)
    );
    let targets = seen_targets.lock().unwrap();
    assert!(
        targets
            .iter()
            .any(|t| t == &format!("127.0.0.1:{origin_port}")),
        "upstream proxy must see the CONNECT target: {targets:?}"
    );
}

#[tokio::test]
async fn keep_alive_connection_reuses_attribution_identity() {
    use std::sync::atomic::AtomicUsize;

    struct CountingResolver {
        calls: AtomicUsize,
        identity: AppIdentity,
    }

    impl qioqio_gateway::IdentityResolver for CountingResolver {
        fn identify(&self, _client_port: u16) -> AppIdentity {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.identity.clone()
        }
    }

    let origin_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin_port = origin_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });

    let sink: Arc<dyn qioqio_gateway::EventSink> = Arc::new(CaptureSink::default());
    let resolver = Arc::new(CountingResolver {
        calls: AtomicUsize::new(0),
        identity: known_identity(),
    });
    let deps = Arc::new(FrontendDeps {
        policy: policy_plane_builtin(),
        sink,
        resolver: resolver.clone(),
        flow: None,
        fingerprints: None,
    });
    let frontend = FrontendServer::bind(Arc::new(test_config()), deps)
        .await
        .expect("bind frontend");
    let frontend_port = frontend.local_addr().port();

    // 第一条 Keep-Alive TCP 连接发送 3 次 HTTP/1.1 请求：归因只应执行 1 次。
    let stream1 = tokio::net::TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .unwrap();
    let (mut sender1, conn1) = hyper::client::conn::http1::handshake(TokioIo::new(stream1))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn1.await;
    });

    for idx in 0..3 {
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("http://127.0.0.1:{origin_port}/ka-{idx}"))
            .header("host", format!("127.0.0.1:{origin_port}"))
            .body(http_body_util::Empty::<Bytes>::new())
            .unwrap();
        let resp = sender1.send_request(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        http_body_util::BodyExt::collect(resp.into_body())
            .await
            .unwrap();
    }
    assert_eq!(
        resolver.calls.load(Ordering::SeqCst),
        1,
        "multiple requests over a single Keep-Alive connection must invoke identify() once"
    );

    // 第二条新 TCP 连接再发 1 次请求：应触发第 2 次归因（按连接隔离，而非全局死缓存）。
    let stream2 = tokio::net::TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .unwrap();
    let (mut sender2, conn2) = hyper::client::conn::http1::handshake(TokioIo::new(stream2))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn2.await;
    });
    let req2 = Request::builder()
        .method(Method::GET)
        .uri(format!("http://127.0.0.1:{origin_port}/conn2"))
        .header("host", format!("127.0.0.1:{origin_port}"))
        .body(http_body_util::Empty::<Bytes>::new())
        .unwrap();
    let resp2 = sender2.send_request(req2).await.unwrap();
    assert_eq!(resp2.status(), 200);
    assert_eq!(
        resolver.calls.load(Ordering::SeqCst),
        2,
        "a new TCP connection must resolve attribution independently"
    );

    frontend.shutdown();
}

#[tokio::test]
async fn max_concurrent_requests_caps_simultaneous_inflight_requests() {
    use std::sync::atomic::AtomicUsize;

    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let origin_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin_port = origin_listener.local_addr().unwrap().port();
    let active_origin = Arc::clone(&active);
    let max_seen_origin = Arc::clone(&max_seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else {
                break;
            };
            let active_req = Arc::clone(&active_origin);
            let max_req = Arc::clone(&max_seen_origin);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let cur = active_req.fetch_add(1, Ordering::SeqCst) + 1;
                max_req.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                active_req.fetch_sub(1, Ordering::SeqCst);
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });

    let sink = Arc::new(CaptureSink::default());
    let mut cfg = test_config();
    cfg.limits = Limits {
        max_concurrent_requests: 2,
        ..Limits::default()
    };
    let deps = frontend_deps(sink, policy_plane_builtin());
    let frontend = FrontendServer::bind(Arc::new(cfg), deps)
        .await
        .expect("bind bounded frontend");
    let frontend_port = frontend.local_addr().port();

    let mut handles = Vec::with_capacity(6);
    for idx in 0..6 {
        handles.push(tokio::spawn(async move {
            raw_http(
                frontend_port,
                &format!(
                    "GET http://127.0.0.1:{origin_port}/slow-{idx} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await
        }));
    }
    for h in handles {
        let (status, body, _) = h.await.unwrap();
        assert_eq!(status, 200, "bounded request must succeed: {body}");
    }
    let high_water = max_seen.load(Ordering::SeqCst);
    assert!(
        (1..=2).contains(&high_water),
        "max_concurrent_requests=2 must cap simultaneous origin concurrency at <=2, observed {high_water}"
    );
    frontend.shutdown();
}

// ---------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------

fn policy_plane_builtin() -> Arc<PolicyPlane> {
    Arc::new(PolicyPlane::new(
        BypassConfig::empty(),
        OrderedRuleStore::new(),
        EndpointRegistry::builtin(),
    ))
}
