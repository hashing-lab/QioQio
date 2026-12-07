//! Stage 06 end-to-end tests: Gateway Middleware order, disable rollback, non-buffered SSE streaming, and lifecycle Hooks.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use qioqio_contract::{
    GatewayHookEvent, GatewayHookSpec, HookKind, HookMode, IngressMode, MiddlewareErrorPolicy,
    MiddlewareKind, MiddlewarePhase, MiddlewareSpec,
};
use qioqio_gateway::config::{
    BodyCapture, DevMode, GatewayConfig, Limits, Timeouts, UploadConfig, UpstreamRoute,
};
use qioqio_gateway::events::CaptureSink;
use qioqio_gateway::flow::{FlowRecorder, FlowSink};
use qioqio_gateway::forward::BoxBody;
use qioqio_gateway::frontend::{FrontendDeps, FrontendServer};
use qioqio_gateway::hooks::HookBus;
use qioqio_gateway::identity::FixedIdentityResolver;
use qioqio_gateway::middleware::MiddlewarePipeline;
use qioqio_gateway::mitm::{MitmDeps, MitmServer};
use qioqio_gateway::policy::PolicyPlane;
use qioqio_gateway::tls::{LeafCertAuthority, UpstreamTls};
use qioqio_gateway::upstream::UpstreamConnector;
use qioqio_policy::{AppIdentity, BypassConfig, EndpointRegistry, OrderedRuleStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls;

type CapturedReq = (Vec<(String, String)>, Value);

#[derive(Clone, Default)]
struct CapturedUpstreamReq {
    reqs: Arc<Mutex<Vec<CapturedReq>>>,
}

#[derive(Clone)]
struct StreamingOriginSvc {
    captured: CapturedUpstreamReq,
}

impl Service<Request<Incoming>> for StreamingOriginSvc {
    type Response = Response<BoxBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let captured = self.captured.clone();
        Box::pin(async move {
            let hdrs: Vec<(String, String)> = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            let raw = req
                .into_body()
                .collect()
                .await
                .map(http_body_util::Collected::to_bytes)
                .unwrap_or_default();
            let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            captured.reqs.lock().unwrap().push((hdrs, parsed));

            let (tx, rx) =
                tokio::sync::mpsc::channel::<Result<Frame<Bytes>, crate::BoxErrorAlias>>(4);
            tokio::spawn(async move {
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"content\":\"chunk1\"}}]}\n\n",
                    ))))
                    .await;
                tokio::time::sleep(Duration::from_millis(80)).await;
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"content\":\"chunk2\"}}]}\n\ndata: [DONE]\n\n",
                    ))))
                    .await;
            });
            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });
            let body: BoxBody = StreamBody::new(stream).boxed_unsync();
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(body)
                .unwrap())
        })
    }
}

type BoxErrorAlias = Box<dyn std::error::Error + Send + Sync>;

fn spec(id: &str, kind: MiddlewareKind, order: i32, config: Value) -> MiddlewareSpec {
    MiddlewareSpec {
        id: id.into(),
        name: id.into(),
        kind,
        phase: if kind == MiddlewareKind::ResponseHeaderFix {
            MiddlewarePhase::ResponseHeaders
        } else {
            MiddlewarePhase::Request
        },
        enabled: true,
        order,
        timeout_ms: 50,
        error_policy: MiddlewareErrorPolicy::FailOpen,
        side_effects: vec![],
        io_spec: "test".into(),
        config,
        updated_at: None,
    }
}

#[tokio::test]
async fn streaming_middleware_order_hooks_and_disable_rollback() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let captured = CapturedUpstreamReq::default();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin_port = listener.local_addr().unwrap().port();
    let cap_clone = captured.clone();
    let origin_handle = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let svc = StreamingOriginSvc {
                captured: cap_clone.clone(),
            };
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), svc)
                    .await;
            });
        }
    });

    let endpoints = json!({
        "version": 1,
        "endpoints": [{
            "id": "ep-oai",
            "provider": "openai",
            "hosts": ["localhost"],
            "ports": [origin_port],
            "protocols": ["https"],
            "adapter": "openai_chat",
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"], "protocols": ["https"]}],
            "enabled": true
        }]
    });
    let registry = EndpointRegistry::from_document_str(&endpoints.to_string()).unwrap();
    let plane = Arc::new(PolicyPlane::new(
        BypassConfig::empty(),
        OrderedRuleStore::new(),
        registry,
    ));
    let ca = Arc::new(LeafCertAuthority::generate().unwrap());
    let recorder = Arc::new(FlowRecorder::new());
    let sink = Arc::new(CaptureSink::default());
    let middleware = Arc::new(MiddlewarePipeline::from_specs(
        1,
        vec![
            spec(
                "mw-hdr",
                MiddlewareKind::HeaderNormalize,
                10,
                json!({"set":{"x-mw-tag":"stage06"}}),
            ),
            spec(
                "mw-alias",
                MiddlewareKind::ModelAlias,
                20,
                json!({"aliases":{"gpt-fast":"gpt-4o-mini"}}),
            ),
            spec(
                "mw-param",
                MiddlewareKind::ParamTransform,
                30,
                json!({"overrides":{"temperature":0.1}}),
            ),
            spec(
                "mw-resp",
                MiddlewareKind::ResponseHeaderFix,
                40,
                json!({"set":{"x-resp-fixed":"yes"}}),
            ),
        ],
    ));
    let hooks = Arc::new(HookBus::new(Some(sink.clone())));
    hooks.replace_all(vec![GatewayHookSpec {
        id: "hk-stream".into(),
        name: "Stream Audit".into(),
        kind: HookKind::AuditLog,
        enabled: true,
        events: vec![
            GatewayHookEvent::RequestReceived,
            GatewayHookEvent::UpstreamBeforeSend,
            GatewayHookEvent::UpstreamChunk,
            GatewayHookEvent::ResponseCompleted,
        ],
        mode: HookMode::Async,
        timeout_ms: 100,
        target_url: None,
        updated_at: None,
    }]);

    let mut cfg = GatewayConfig {
        frontend_port: 0,
        mitm_port: 0,
        reserved_ports: vec![],
        upstream: UpstreamRoute::Direct,
        internal_token: "stage06-token".into(),
        session_secret: None,
        ingress_mode: IngressMode::SystemProxy,
        limits: Limits::default(),
        upload: UploadConfig::default(),
        timeouts: Timeouts::default(),
        body_capture: BodyCapture::default(),
        dev_mode: DevMode::default(),
    };
    let mitm_deps = Arc::new(MitmDeps {
        policy: Arc::clone(&plane),
        sink: sink.clone(),
        ca,
        upstream: Arc::new(UpstreamConnector::new(
            UpstreamRoute::Direct,
            Duration::from_secs(5),
        )),
        upstream_tls: Arc::new(UpstreamTls::new(&[]).unwrap()),
        llm: None,
        flow: Some(Arc::clone(&recorder) as Arc<dyn FlowSink>),
        babeltele: None,
        egress: None,
        fingerprints: None,
        middleware: Some(Arc::clone(&middleware)),
        hooks: Some(Arc::clone(&hooks)),
        capability_bridge: None,
    });
    let mitm = MitmServer::bind(Arc::new(cfg.clone()), mitm_deps)
        .await
        .unwrap();
    cfg.mitm_port = mitm.port();

    let fe_deps = Arc::new(FrontendDeps {
        policy: plane,
        sink,
        resolver: Arc::new(FixedIdentityResolver::new(AppIdentity {
            name: "stage06-client".into(),
            ..AppIdentity::default()
        })),
        flow: Some(Arc::clone(&recorder) as Arc<dyn FlowSink>),
        fingerprints: None,
    });
    let fe = FrontendServer::bind(Arc::new(cfg), fe_deps).await.unwrap();

    // 1. 开启 Middleware + SSE 流式请求：验证 chunk1 立即到达（未被缓冲）且收到响应头改写
    let req_json = json!({
        "model": "gpt-fast",
        "stream": true,
        "messages": [{"role":"user","content":"ping"}]
    })
    .to_string();
    let wire_req = format!(
        "POST http://localhost:{origin_port}/v1/chat/completions HTTP/1.1\r\nHost: localhost:{origin_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{req_json}",
        req_json.len()
    );
    let mut sock = TcpStream::connect(fe.local_addr()).await.unwrap();
    sock.write_all(wire_req.as_bytes()).await.unwrap();

    let started = Instant::now();
    let mut head_and_first = Vec::new();
    let mut buf = [0u8; 4096];
    let first_chunk_elapsed = loop {
        let n = sock.read(&mut buf).await.unwrap();
        assert!(n > 0, "eof before first SSE chunk");
        head_and_first.extend_from_slice(&buf[..n]);
        let txt = String::from_utf8_lossy(&head_and_first);
        if txt.contains("chunk1") {
            break started.elapsed();
        }
    };
    assert!(
        first_chunk_elapsed < Duration::from_millis(60),
        "first chunk delayed ({first_chunk_elapsed:?}) -> response may have been buffered!"
    );
    let mut rest = Vec::new();
    sock.read_to_end(&mut rest).await.unwrap();
    head_and_first.extend_from_slice(&rest);
    let full_resp = String::from_utf8_lossy(&head_and_first).to_string();
    assert!(full_resp.to_ascii_lowercase().contains("x-resp-fixed: yes"));
    assert!(full_resp.contains("chunk2"));

    tokio::time::sleep(Duration::from_millis(40)).await;
    {
        let reqs = captured.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let (hdrs, body) = &reqs[0];
        assert!(hdrs.iter().any(|(k, v)| k == "x-mw-tag" && v == "stage06"));
        assert_eq!(body["model"], "gpt-4o-mini");
        assert_eq!(body["temperature"], 0.1);
    }
    let flows = recorder.snapshot();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0].middleware_trace.len(), 4);
    assert!(hooks.stats()["hk-stream"].delivered >= 4);

    // 2. 禁用全部 Middleware 后恢复原始透传
    middleware.replace_all(2, vec![]);
    let mut sock2 = TcpStream::connect(fe.local_addr()).await.unwrap();
    sock2.write_all(wire_req.as_bytes()).await.unwrap();
    let mut resp2 = Vec::new();
    sock2.read_to_end(&mut resp2).await.unwrap();
    let full_resp2 = String::from_utf8_lossy(&resp2).to_string();
    assert!(!full_resp2.to_ascii_lowercase().contains("x-resp-fixed"));

    {
        let reqs = captured.reqs.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let (hdrs2, body2) = &reqs[1];
        assert!(!hdrs2.iter().any(|(k, _)| k == "x-mw-tag"));
        assert_eq!(body2["model"], "gpt-fast");
        assert!(body2.get("temperature").is_none());
    }
    let flows2 = recorder.snapshot();
    assert_eq!(flows2.len(), 2);
    assert!(flows2[1].middleware_trace.is_empty());

    fe.shutdown();
    mitm.shutdown();
    origin_handle.abort();
}
