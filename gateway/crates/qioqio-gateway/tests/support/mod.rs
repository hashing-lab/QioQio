//! 集成测试支撑：本机 origin 服务器（plain/TLS）、WS echo origin、
//! mock LLM provider origin、假客户端、测试 CA 生态。
//! 全部流量都在 127.0.0.1 上，无公网依赖。

#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector, client::TlsStream};

use qioqio_gateway::config::BodyCapture;
use qioqio_gateway::events::CaptureSink;
use qioqio_gateway::flow::{FlowRecorder, FlowSink};
use qioqio_gateway::tls::{LeafCertAuthority, UpstreamTls};
use qioqio_gateway::ws;
use qioqio_gateway::{
    FixedIdentityResolver, FrontendDeps, FrontendHandle, FrontendServer, GatewayConfig, Limits,
    LlmGateway, MitmDeps, MitmHandle, MitmServer, PolicyPlane, Timeouts, UpstreamRoute,
};
use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore, ProviderRegistry};

pub const KNOWN_HOST: &str = "localhost";
pub const INTERNAL_TOKEN: &str = "test-internal-token";

pub type BoxError = qioqio_gateway::forward::BoxError;
pub type BoxBody = UnsyncBoxBody<Bytes, BoxError>;

/// 测试配置：全部临时端口（0），直连 upstream，内部 token 固定值。
pub fn test_config() -> GatewayConfig {
    GatewayConfig {
        frontend_port: 0,
        mitm_port: 0,
        reserved_ports: vec![],
        upstream: UpstreamRoute::Direct,
        internal_token: INTERNAL_TOKEN.to_string(),
        session_secret: None,
        ingress_mode: qioqio_contract::IngressMode::SystemProxy,
        limits: Limits::default(),
        upload: qioqio_gateway::config::UploadConfig::default(),
        timeouts: Timeouts {
            head: Duration::from_secs(10),
            upstream_connect: Duration::from_secs(5),
            mitm_handshake: Duration::from_secs(10),
        },
        // 与生产默认一致（storeBodies=true）；关闭捕获的用例显式覆盖。
        body_capture: BodyCapture::default(),
        // 生产默认 devMode=off；开发模式用例显式覆盖。
        dev_mode: qioqio_gateway::config::DevMode::default(),
    }
}

/// 测试身份（带 launch session id；会话亲和测试用）。
pub fn test_identity_with_session(session: &str) -> qioqio_policy::AppIdentity {
    qioqio_policy::AppIdentity {
        launch_session_id: session.to_string(),
        ..test_identity()
    }
}

/// 测试身份。
pub fn test_identity() -> qioqio_policy::AppIdentity {
    qioqio_policy::AppIdentity {
        name: "test-agent".to_string(),
        executable: "/usr/local/bin/test-agent".to_string(),
        pid: Some(4242),
        source: qioqio_contract::AttributionSource::CliWrapper,
        confidence: qioqio_contract::AttributionConfidence::Authoritative,
        ..qioqio_policy::AppIdentity::default()
    }
}

/// 已见请求头记录（内部头剥离断言）。
pub type SeenHeaders = Arc<Mutex<Vec<String>>>;
/// WS echo origin 收到的帧记录（"text:...", "ping", "close:1000"...）。
pub type WsLog = Arc<Mutex<Vec<String>>>;

/// LLM 测试装配（route 规则/provider/密钥/Flow 记录）。
#[derive(Default)]
pub struct LlmTestSetup {
    pub llm: Option<Arc<LlmGateway>>,
    pub flow: Option<Arc<FlowRecorder>>,
    pub providers: Option<ProviderRegistry>,
    pub rules: Option<OrderedRuleStore>,
    pub identity: Option<qioqio_policy::AppIdentity>,
    pub babeltele: Option<Arc<qioqio_gateway::BabelTeleContextOptimizer>>,
}

pub struct TestEcosystem {
    pub config: GatewayConfig,
    pub plain_origin_port: u16,
    frontend: FrontendHandle,
    mitm: Option<MitmHandle>,
    ca: Arc<LeafCertAuthority>,
    policy: Arc<PolicyPlane>,
    seen: SeenHeaders,
    sink: Arc<CaptureSink>,
    ws_plain_port: u16,
    ws_tls_port: u16,
    ws_plain_log: WsLog,
    ws_tls_log: WsLog,
    sse_cancel_observed: Arc<AtomicBool>,
    flow: Option<Arc<FlowRecorder>>,
}

impl TestEcosystem {
    /// 绑定 origin(plain) → origin(tls) → MITM → Frontend。
    /// origin(tls) 的端口写进 endpoint 注册表（已知 endpoint = localhost）。
    pub async fn spawn(
        sink: Arc<CaptureSink>,
        config: GatewayConfig,
        bypass: BypassConfig,
    ) -> Self {
        Self::spawn_with_llm(sink, config, bypass, LlmTestSetup::default()).await
    }

    /// 仅 Frontend（MITM 端口指向不可达地址；fail-closed 链路测试用）。
    pub async fn spawn_frontend_only(
        sink: Arc<CaptureSink>,
        config: GatewayConfig,
        bypass: BypassConfig,
    ) -> Self {
        Self::spawn_inner(sink, config, bypass, LlmTestSetup::default(), false).await
    }

    /// 带 LLM Gateway / Flow 记录 / 自定义 rules+providers 的完整生态。
    pub async fn spawn_with_llm(
        sink: Arc<CaptureSink>,
        config: GatewayConfig,
        bypass: BypassConfig,
        setup: LlmTestSetup,
    ) -> Self {
        Self::spawn_inner(sink, config, bypass, setup, true).await
    }

    async fn spawn_inner(
        sink: Arc<CaptureSink>,
        mut config: GatewayConfig,
        bypass: BypassConfig,
        setup: LlmTestSetup,
        with_mitm: bool,
    ) -> Self {
        let seen: SeenHeaders = Arc::new(Mutex::new(Vec::new()));
        let sse_cancel_observed = Arc::new(AtomicBool::new(false));

        // 1. 测试 CA：先在测试侧生成材料，再交给 LeafCertAuthority（与
        //    `from_platform_store` 同一加载路径），origin 证书由同一 CA 签发。
        let (ca_key, ca_cert_pem, ca_key_pem) = generate_ca_material();
        let ca_cert_der = CertificateDer::from(pem_block(&ca_cert_pem, "CERTIFICATE"));

        // 2. plain origin。
        let plain_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let plain_port = plain_listener.local_addr().unwrap().port();
        spawn_origin_server(
            plain_listener,
            Arc::clone(&seen),
            Arc::clone(&sse_cancel_observed),
        );

        // 3. TLS origin（SAN: localhost + 127.0.0.1，由测试 CA 签发）。
        let tls_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();

        // MITM CA 与 origin CA 是同一份材料；from_pem 走与生产一致的加载路径。
        let ca = Arc::new(LeafCertAuthority::from_pem(&ca_cert_pem, &ca_key_pem).expect("test ca"));

        // 4. WS echo origins（plain + TLS；RFC6455 帧 echo / ping-pong / close）。
        let ws_plain_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let ws_plain_port = ws_plain_listener.local_addr().unwrap().port();
        let ws_plain_log: WsLog = Arc::new(Mutex::new(Vec::new()));
        spawn_ws_echo_plain(ws_plain_listener, Arc::clone(&ws_plain_log));
        let ws_tls_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let ws_tls_port = ws_tls_listener.local_addr().unwrap().port();
        let ws_tls_log: WsLog = Arc::new(Mutex::new(Vec::new()));
        // 同一 CA 材料重建 keypair（KeyPair 不可 Clone；DER 往返）。
        let ca_key_der = ca_key.serialize_der();
        spawn_origin_tls_server(
            tls_listener,
            ca_key,
            &ca_cert_der,
            Arc::clone(&seen),
            Arc::clone(&sse_cancel_observed),
        );
        let ca_key_for_ws = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(ca_key_der),
            &rcgen::PKCS_ECDSA_P256_SHA256,
        )
        .expect("ca key rebuild");
        spawn_ws_echo_tls(
            ws_tls_listener,
            ca_key_for_ws,
            &ca_cert_der,
            Arc::clone(&ws_tls_log),
        );

        // 5. endpoint 注册表：
        //    - ep-local-test（anthropic_messages）：/v1/messages、/sse、/sse-llm、
        //      /sse-cancel（GET+POST——h2 POST+SSE 用例需要 POST 命中 adapter，
        //      否则 registry miss → 无 usage 解析）、/v1/realtime（WS 路由但
        //      adapter 无 WS 能力 → 501）；
        //    - ep-codex-test（openai_responses）：Codex 原生 WS 路由（可 relay）。
        let endpoints_json = serde_json::json!({
            "version": 1,
            "endpoints": [{
                "id": "ep-local-test",
                "provider": "local-test",
                "hosts": [KNOWN_HOST],
                "ports": [tls_port, plain_port],
                "protocols": ["https"],
                "adapter": "anthropic_messages",
                "routes": [
                    {"path": "/v1/messages", "methods": ["GET", "POST"], "protocols": ["https"]},
                    {"path": "/v1/realtime", "methods": ["GET"], "protocols": ["websocket", "https"]},
                    {"path": "/sse", "methods": ["GET"], "protocols": ["https"]},
                    {"path": "/sse-llm", "methods": ["GET", "POST"], "protocols": ["https"]},
                    {"path": "/sse-cancel", "methods": ["GET", "POST"], "protocols": ["https"]}
                ],
                "enabled": true
            }, {
                "id": "ep-codex-test",
                "provider": "codex-test",
                "hosts": [KNOWN_HOST],
                "ports": [ws_tls_port, ws_plain_port],
                "protocols": ["https"],
                "adapter": "openai_responses",
                "routes": [
                    {"path": "/backend-api/codex/responses", "methods": ["GET"], "protocols": ["websocket", "https"]},
                    {"path": "/v1/responses", "methods": ["POST"], "protocols": ["https"]}
                ],
                "enabled": true
            }]
        });
        let registry = EndpointRegistry::from_document_str(&endpoints_json.to_string())
            .expect("test endpoint document");
        let mut plane = PolicyPlane::new(bypass, setup.rules.unwrap_or_default(), registry);
        if let Some(providers) = setup.providers {
            plane = plane.with_providers(providers);
        }
        let plane = Arc::new(plane);

        // 6. MITM（端口 0 → 实际端口写回 config 给 frontend 用）。
        let mitm = if with_mitm {
            let mitm_deps = Arc::new(MitmDeps {
                policy: Arc::clone(&plane),
                sink: sink.clone(),
                ca: Arc::clone(&ca),
                upstream: Arc::new(qioqio_gateway::upstream::UpstreamConnector::new(
                    config.upstream.clone(),
                    config.timeouts.upstream_connect,
                )),
                upstream_tls: Arc::new(
                    UpstreamTls::new(std::slice::from_ref(&ca_cert_der)).unwrap(),
                ),
                llm: setup.llm,
                flow: setup
                    .flow
                    .clone()
                    .map(|recorder| recorder as Arc<dyn FlowSink>),
                babeltele: setup.babeltele,
                egress: None,
                fingerprints: None,
                middleware: None,
                hooks: None,
                capability_bridge: None,
            });
            let mitm = MitmServer::bind(Arc::new(config.clone()), mitm_deps)
                .await
                .expect("mitm bind");
            config.mitm_port = mitm.port();
            Some(mitm)
        } else {
            None
        };

        // 7. Frontend（与 MitmDeps 共用同一个 Flow recorder：HTTP 行与
        //    CONNECT 隧道行都进同一记录序列，便于精确计数断言）。
        let frontend_deps = Arc::new(FrontendDeps {
            policy: Arc::clone(&plane),
            sink: sink.clone(),
            resolver: Arc::new(FixedIdentityResolver::new(
                setup.identity.clone().unwrap_or_else(test_identity),
            )),
            flow: setup
                .flow
                .clone()
                .map(|recorder| recorder as Arc<dyn FlowSink>),
            fingerprints: None,
        });
        let frontend = FrontendServer::bind(Arc::new(config.clone()), frontend_deps)
            .await
            .expect("frontend bind");
        config.frontend_port = frontend.port();

        if with_mitm {
            assert!(mitm.is_some(), "mitm must bind");
        }
        Self {
            config,
            plain_origin_port: plain_port,
            frontend,
            mitm,
            ca,
            policy: plane,
            seen,
            sink,
            ws_plain_port,
            ws_tls_port,
            ws_plain_log,
            ws_tls_log,
            sse_cancel_observed,
            flow: setup.flow,
        }
    }

    pub fn frontend_port(&self) -> u16 {
        self.frontend.port()
    }

    pub fn mitm_port(&self) -> u16 {
        self.mitm.as_ref().expect("mitm bound").port()
    }

    pub fn policy_plane(&self) -> Arc<PolicyPlane> {
        Arc::clone(&self.policy)
    }

    pub fn known_host(&self) -> &'static str {
        KNOWN_HOST
    }

    pub fn ca_cert_der(&self) -> CertificateDer<'static> {
        self.ca.ca_cert_der().clone()
    }

    pub fn origin_seen_headers(&self) -> SeenHeaders {
        Arc::clone(&self.seen)
    }

    pub fn sink(&self) -> Arc<CaptureSink> {
        Arc::clone(&self.sink)
    }

    pub fn ws_plain_port(&self) -> u16 {
        self.ws_plain_port
    }

    pub fn ws_tls_port(&self) -> u16 {
        self.ws_tls_port
    }

    pub fn ws_plain_log(&self) -> WsLog {
        Arc::clone(&self.ws_plain_log)
    }

    pub fn ws_tls_log(&self) -> WsLog {
        Arc::clone(&self.ws_tls_log)
    }

    pub fn sse_cancel_observed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.sse_cancel_observed)
    }

    pub fn flow_recorder(&self) -> Arc<FlowRecorder> {
        self.flow.as_ref().expect("flow recorder wired").clone()
    }

    pub fn ws_codex_path(&self) -> &'static str {
        "/backend-api/codex/responses"
    }
}

/// 目标端口查找。
pub fn target_port_of(eco: &TestEcosystem, name: &str) -> u16 {
    match name {
        "origin_tls" => eco
            .policy
            .endpoints()
            .endpoints()
            .iter()
            .find(|ep| ep.id == "ep-local-test")
            .and_then(|ep| ep.ports.first().copied())
            .expect("registry port"),
        "origin_plain" => eco.plain_origin_port,
        _ => panic!("unknown target {name}"),
    }
}

// ---------------------------------------------------------------------
// origin 服务器
// ---------------------------------------------------------------------

/// 可流式 body：channel 驱动（poll_recv 正确注册 waker）。
struct ChannelBody {
    rx: mpsc::Receiver<Bytes>,
}

impl http_body::Body for ChannelBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match self.as_mut().rx.poll_recv(cx) {
            std::task::Poll::Ready(Some(bytes)) => {
                std::task::Poll::Ready(Some(Ok(http_body::Frame::data(bytes))))
            }
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

fn box_text(text: String) -> BoxBody {
    Full::new(Bytes::from(text))
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// /sse-llm：真实 Anthropic SSE 形状（多行 event/data、CRLF、usage 计数），
/// 按奇数边界分片 + 延迟发送（TTFT/分片解析/保序验证）。
pub const SSE_LLM_PIECES: &[&str] = &[
    "event: message_start\r\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":25,\"output_tokens\":1,\"cache_creation_input_tokens\":10,\"cache_read_input_tokens\":4}}}\r\n",
    "\r\n",
    "data: {\"type\":\"content_block_start\",\"index\":0}\r\n\r\n",
    "event: content_block_delta\r\ndata: {\"type\":\"content_block_delta",
    "\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"he\"}}\r\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"llo\"}}\r\n\r\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":17}}\r\n\r\n",
    "data: [DONE]\r\n\r\n",
];

pub fn sse_llm_expected_bytes() -> Vec<u8> {
    SSE_LLM_PIECES.concat().into_bytes()
}

async fn origin_respond(
    seen: &SeenHeaders,
    sse_cancel_observed: &Arc<AtomicBool>,
    req: Request<Incoming>,
) -> http::Response<BoxBody> {
    let path = req.uri().path().to_string();
    {
        let mut guard = seen.lock().unwrap();
        for (name, value) in req.headers() {
            guard.push(format!("{name}: {}", value.to_str().unwrap_or("")));
        }
    }
    if path == "/sse" {
        let (tx, rx) = mpsc::channel::<Bytes>(8);
        tokio::spawn(async move {
            for chunk in ["chunk-1\n", "chunk-2\n", "chunk-3\n"] {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if tx.send(Bytes::from(chunk)).await.is_err() {
                    return;
                }
            }
        });
        return sse_response(ChannelBody { rx });
    }
    if path == "/sse-llm" {
        // 首 chunk 延迟（TTFT 断言），其余 30ms 间隔；分片固定奇数边界。
        let (tx, rx) = mpsc::channel::<Bytes>(1);
        tokio::spawn(async move {
            for (index, piece) in SSE_LLM_PIECES.iter().enumerate() {
                let delay = if index == 0 {
                    Duration::from_millis(200)
                } else {
                    Duration::from_millis(30)
                };
                tokio::time::sleep(delay).await;
                if tx.send(Bytes::from(*piece)).await.is_err() {
                    return;
                }
            }
        });
        return sse_response(ChannelBody { rx });
    }
    if path == "/sse-cancel" {
        // 持续流（客户端取消 → send 失败置位 observed 标记）。
        let (tx, rx) = mpsc::channel::<Bytes>(1);
        let observed = Arc::clone(sse_cancel_observed);
        tokio::spawn(async move {
            for i in 0..200u64 {
                let payload = format!("data: {{\"n\":{i}}}\n\n");
                if tx.send(Bytes::from(payload)).await.is_err() {
                    observed.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            observed.store(true, Ordering::SeqCst);
        });
        return sse_response(ChannelBody { rx });
    }
    let body = match req.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => Bytes::new(),
    };
    let label = if path == "/v1/messages" {
        "tls-origin-echo"
    } else {
        "origin-echo"
    };
    http::Response::builder()
        .status(StatusCode::OK)
        .body(box_text(format!(
            "{label}: path={path} body_len={}\n",
            body.len()
        )))
        .unwrap()
}

fn sse_response(body: ChannelBody) -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/event-stream")
        .body(body.map_err(|err| match err {}).boxed_unsync())
        .unwrap()
}

struct OriginService {
    seen: SeenHeaders,
    sse_cancel_observed: Arc<AtomicBool>,
}

impl Service<Request<Incoming>> for OriginService {
    type Response = BoxBody2;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let seen = Arc::clone(&self.seen);
        let observed = Arc::clone(&self.sse_cancel_observed);
        Box::pin(async move { Ok(origin_respond(&seen, &observed, req).await) })
    }
}

/// 与既有测试兼容的响应 body 别名。
type BoxBody2 = http::Response<BoxBody>;

fn spawn_origin_server(listener: TcpListener, seen: SeenHeaders, observed: Arc<AtomicBool>) {
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&seen);
            let observed = Arc::clone(&observed);
            tokio::spawn(async move {
                let service = OriginService {
                    seen,
                    sse_cancel_observed: observed,
                };
                let builder = hyper::server::conn::http1::Builder::new();
                let _ = builder
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
}

fn spawn_origin_tls_server(
    listener: TcpListener,
    ca_key: rcgen::KeyPair,
    ca_cert_der: &CertificateDer<'static>,
    seen: SeenHeaders,
    observed: Arc<AtomicBool>,
) {
    // origin 证书：SAN = localhost + 127.0.0.1，由测试 CA 签发。
    let origin_key = rcgen::KeyPair::generate().unwrap();
    let mut params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "qioqio-test-origin");
    let issuer = rcgen::Issuer::from_ca_cert_der(ca_cert_der, ca_key).expect("issuer from test ca");
    let cert = params.signed_by(&origin_key, &issuer).expect("origin cert");
    let key_der = origin_key.serialize_der();
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], private_key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let seen = Arc::clone(&seen);
            let observed = Arc::clone(&observed);
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = OriginService {
                    seen,
                    sse_cancel_observed: observed,
                };
                let builder = hyper::server::conn::http1::Builder::new();
                let _ = builder.serve_connection(TokioIo::new(tls), service).await;
            });
        }
    });
}

/// 测试 CA 材料（PEM 证书 + PEM 私钥），与 LeafCertAuthority::from_pem
/// 同一条加载路径。
fn generate_ca_material() -> (rcgen::KeyPair, String, String) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["QioQio Test CA".to_string()]).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "QioQio Test CA");
    let cert = params.self_signed(&ca_key).unwrap();
    let key_pem = ca_key.serialize_pem();
    (ca_key, cert.pem(), key_pem)
}

/// PEM 块 → DER（测试客户端根构建用）。
pub fn pem_block(pem: &str, label: &str) -> Vec<u8> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).expect("begin");
    let body = &pem[start + begin.len()..];
    let stop = body.find(&end).expect("end");
    let compact: String = body[..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        compact.as_bytes(),
    )
    .expect("pem base64")
}

// ---------------------------------------------------------------------
// WS echo origin（plain + TLS）
// ---------------------------------------------------------------------

async fn ws_echo_upgrade(log: &WsLog, req: Request<Incoming>) -> http::Response<BoxBody> {
    let client_key = match ws::validate_client_handshake(req.headers()) {
        Ok(key) => key,
        Err(err) => {
            return http::Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(box_text(format!("bad handshake: {err}")))
                .unwrap();
        }
    };
    let mut builder = http::Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
    for (name, value) in ws::server_handshake_headers(&client_key) {
        builder = builder.header(name, value);
    }
    let log = Arc::clone(log);
    let response = builder
        .body(
            Full::new(Bytes::new())
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .unwrap();
    tokio::spawn(async move {
        let mut req = req;
        let Ok(io) = hyper::upgrade::on(&mut req).await else {
            return;
        };
        ws_echo_loop(TokioIo::new(io), log).await;
    });
    response
}

/// RFC6455 端点行为：text/binary echo（分片重组后整条回）、ping→pong、
/// close 回执后结束、EOF 记录。
async fn ws_echo_loop<S>(mut io: S, log: WsLog)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut pending: Vec<u8> = Vec::new();
    let mut pending_opcode = None;
    loop {
        match ws::read_frame(&mut io, true, ws::MAX_FRAME_PAYLOAD).await {
            Ok(frame) => match frame.opcode {
                ws::Opcode::Ping => {
                    log.lock()
                        .unwrap()
                        .push(format!("ping:{}", frame.payload.len()));
                    let pong = ws::Frame::pong(&frame.payload);
                    if ws::write_frame(&mut io, &pong, false).await.is_err() {
                        break;
                    }
                }
                ws::Opcode::Pong => {
                    log.lock().unwrap().push("pong".to_string());
                }
                ws::Opcode::Close => {
                    let (code, _) = frame.close_parts();
                    log.lock().unwrap().push(format!(
                        "close:{}",
                        code.map(|c| c.to_string()).unwrap_or_default()
                    ));
                    let reply = ws::Frame::close(code.unwrap_or(ws::CLOSE_NORMAL), "");
                    let _ = ws::write_frame(&mut io, &reply, false).await;
                    break;
                }
                ws::Opcode::Text | ws::Opcode::Binary if frame.fin => {
                    log.lock().unwrap().push(format!(
                        "{:?}:{}",
                        frame.opcode,
                        String::from_utf8_lossy(&frame.payload)
                    ));
                    if ws::write_frame(&mut io, &frame, false).await.is_err() {
                        break;
                    }
                }
                ws::Opcode::Text | ws::Opcode::Binary => {
                    pending_opcode = Some(frame.opcode);
                    pending = frame.payload.to_vec();
                }
                ws::Opcode::Continuation => {
                    pending.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let opcode = pending_opcode.take().unwrap_or(ws::Opcode::Text);
                        log.lock().unwrap().push(format!(
                            "{:?}:{}",
                            opcode,
                            String::from_utf8_lossy(&pending)
                        ));
                        let echo = ws::Frame {
                            fin: true,
                            opcode,
                            payload: Bytes::from(std::mem::take(&mut pending)),
                        };
                        if ws::write_frame(&mut io, &echo, false).await.is_err() {
                            break;
                        }
                    }
                }
            },
            Err(ws::WsError::Eof) => {
                log.lock().unwrap().push("eof".to_string());
                break;
            }
            Err(ws::WsError::Protocol(code)) => {
                log.lock().unwrap().push(format!("protocol:{code}"));
                break;
            }
            Err(ws::WsError::Io(_)) => break,
        }
    }
    let _ = io.shutdown().await;
}

struct WsEchoService {
    log: WsLog,
}

impl Service<Request<Incoming>> for WsEchoService {
    type Response = http::Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let log = Arc::clone(&self.log);
        Box::pin(async move { Ok(ws_echo_upgrade(&log, req).await) })
    }
}

fn spawn_ws_echo_plain(listener: TcpListener, log: WsLog) {
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let service = WsEchoService { log };
                let builder = hyper::server::conn::http1::Builder::new();
                let _ = builder
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
}

fn spawn_ws_echo_tls(
    listener: TcpListener,
    ca_key: rcgen::KeyPair,
    ca_cert_der: &CertificateDer<'static>,
    log: WsLog,
) {
    let origin_key = rcgen::KeyPair::generate().unwrap();
    let mut params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "qioqio-test-ws-origin");
    let issuer = rcgen::Issuer::from_ca_cert_der(ca_cert_der, ca_key).expect("issuer");
    let cert = params.signed_by(&origin_key, &issuer).expect("origin cert");
    let key_der = origin_key.serialize_der();
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], private_key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = WsEchoService { log };
                let builder = hyper::server::conn::http1::Builder::new();
                let _ = builder
                    .serve_connection(TokioIo::new(tls), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
}

// ---------------------------------------------------------------------
// mock LLM provider origin（三协议；stream 与否按请求体）
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MockRequestRecord {
    pub path: String,
    pub host: Option<String>,
    pub authorization: Option<String>,
    pub x_api_key: Option<String>,
    pub anthropic_version: Option<String>,
    pub body: serde_json::Value,
    pub stream: bool,
}

#[derive(Clone)]
pub struct MockProvider {
    pub port: u16,
    requests: Arc<Mutex<Vec<MockRequestRecord>>>,
}

impl MockProvider {
    pub fn requests(&self) -> Vec<MockRequestRecord> {
        self.requests.lock().unwrap().clone()
    }

    pub fn hit_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

/// 启动 mock provider origin（plain HTTP）：按 path + body.stream 应答三
/// 协议（SSE/JSON），usage 数字固定便于断言；记录收到的请求元数据与
/// body（**测试设施**，非网关日志——网关侧绝不记录 body）。
pub async fn spawn_mock_provider() -> MockProvider {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests: Arc<Mutex<Vec<MockRequestRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let requests = Arc::clone(&shared);
            tokio::spawn(async move {
                let service = MockProviderService { requests };
                let builder = hyper::server::conn::http1::Builder::new();
                let _ = builder
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    MockProvider { port, requests }
}

struct MockProviderService {
    requests: Arc<Mutex<Vec<MockRequestRecord>>>,
}

impl Service<Request<Incoming>> for MockProviderService {
    type Response = http::Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let requests = Arc::clone(&self.requests);
        Box::pin(async move { Ok(mock_provider_respond(&requests, req).await) })
    }
}

async fn mock_provider_respond(
    requests: &Arc<Mutex<Vec<MockRequestRecord>>>,
    req: Request<Incoming>,
) -> http::Response<BoxBody> {
    let path = req.uri().path().to_string();
    let host = req
        .headers()
        .get(http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let authorization = req
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let x_api_key = req
        .headers()
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let anthropic_version = req
        .headers()
        .get("anthropic-version")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body_bytes = req
        .into_body()
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .unwrap_or_default();
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
    let stream = body
        .get("stream")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    requests.lock().unwrap().push(MockRequestRecord {
        path: path.clone(),
        host,
        authorization,
        x_api_key,
        anthropic_version,
        body: body.clone(),
        stream,
    });

    if !stream {
        let (response, usage) = match path.as_str() {
            "/v1/messages" => (
                serde_json::json!({
                    "id": "msg_mock",
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "mock reply"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 25, "output_tokens": 17,
                              "cache_creation_input_tokens": 10, "cache_read_input_tokens": 4}
                }),
                "anthropic",
            ),
            "/v1/responses" => (
                serde_json::json!({
                    "id": "resp_mock",
                    "object": "response",
                    "status": "completed",
                    "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18,
                              "input_tokens_details": {"cached_tokens": 3}}
                }),
                "responses",
            ),
            _ => (
                serde_json::json!({
                    "id": "chatcmpl_mock",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "mock reply"}}],
                    "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18,
                              "prompt_tokens_details": {"cached_tokens": 3}}
                }),
                "openai",
            ),
        };
        return http::Response::builder()
            .status(StatusCode::OK)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header("x-mock-provider", usage)
            .body(
                Full::new(Bytes::from(response.to_string()))
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            )
            .unwrap();
    }

    // 流式：按 path 产出对应协议的 SSE（含 usage 事件）。
    let script: Vec<String> = match path.as_str() {
        "/v1/messages" => vec![
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25,\"cache_creation_input_tokens\":10,\"cache_read_input_tokens\":4}}}\r\n\r\n".to_string(),
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\r\n\r\n".to_string(),
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":17}}\r\n\r\n".to_string(),
            "data: {\"type\":\"message_stop\"}\r\n\r\n".to_string(),
        ],
        "/v1/responses" => vec![
            "data: {\"type\":\"response.created\"}\r\n\r\n".to_string(),
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\r\n\r\n".to_string(),
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":7,\"total_tokens\":18,\"input_tokens_details\":{\"cached_tokens\":3}}}}\r\n\r\n".to_string(),
        ],
        _ => vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\r\n\r\n".to_string(),
            "data: {\"choices\":[{\"delta\":{\"content\":\"llo\"}}]}\r\n\r\n".to_string(),
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\r\n\r\n".to_string(),
            "data: [DONE]\r\n\r\n".to_string(),
        ],
    };
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    tokio::spawn(async move {
        for piece in script {
            if tx.send(Bytes::from(piece)).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    sse_response(ChannelBody { rx })
}

// ---------------------------------------------------------------------
// 假客户端
// ---------------------------------------------------------------------

/// 裸 HTTP/1.1 请求 → (status, body, headers)。
pub async fn raw_http(port: u16, request: &str) -> (u16, String, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw)).await;
    parse_http_response(&raw)
}

pub fn parse_http_response(raw: &[u8]) -> (u16, String, Vec<(String, String)>) {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    (status, body.to_string(), headers)
}

/// 经代理端口 CONNECT + TLS（rustls 测试客户端，信任测试 CA）发一个 GET。
/// `request_headers` 加在隧道内的 HTTP 请求上（用于伪造头剥离断言）。
pub async fn https_get_with_alpn(
    proxy_port: u16,
    host: &str,
    port: u16,
    path: &str,
    request_headers: &[(&str, &str)],
    ca_cert: &CertificateDer<'static>,
    alpn: &[u8],
) -> (u16, String) {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.clone()).unwrap();
    let mut client_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_config.alpn_protocols = vec![alpn.to_vec()];
    let connector = TlsConnector::from(Arc::new(client_config));

    // 1. CONNECT 隧道。
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
    let request = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let head = read_head(&mut stream).await;
    let (status, _, _) = parse_http_response(head.as_bytes());
    if status != 200 {
        return (status, head);
    }

    // 2. 隧道上的 TLS 握手（SNI=host）。
    let server_name = ServerName::try_from(host.to_string()).unwrap();
    let tls = connector.connect(server_name, stream).await.unwrap();
    let io = TokioIo::new(tls);

    // 3. HTTP 请求（h2 走 hyper h2 client；否则 h1）。
    if alpn == b"h2" {
        let (mut sender, connection) =
            hyper::client::conn::http2::Builder::new(TokioExecutor::new())
                .handshake(io)
                .await
                .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(format!("https://{host}:{port}{path}"));
        for (name, value) in request_headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(http_body_util::Empty::<Bytes>::new()).unwrap();
        let response = sender.send_request(request).await.expect("h2 request");
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("body").to_bytes();
        return (
            parts.status.as_u16(),
            String::from_utf8_lossy(&bytes).to_string(),
        );
    }
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("h1 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{host}:{port}{path}"));
    for (name, value) in request_headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(http_body_util::Empty::<Bytes>::new()).unwrap();
    let response = sender.send_request(request).await.expect("h1 request");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("body").to_bytes();
    (
        parts.status.as_u16(),
        String::from_utf8_lossy(&bytes).to_string(),
    )
}

/// HTTPS POST（隧道 + TLS + h1 client；LLM 请求体测试用）。
pub async fn https_post(
    proxy_port: u16,
    host: &str,
    port: u16,
    path: &str,
    request_headers: &[(&str, &str)],
    body: &serde_json::Value,
    ca_cert: &CertificateDer<'static>,
) -> (u16, Vec<u8>, Vec<(String, String)>) {
    let tls = tls_connect_via_proxy(proxy_port, host, port, ca_cert).await;
    let io = TokioIo::new(tls);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("h1 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("https://{host}:{port}{path}"))
        .header(http::header::CONTENT_TYPE, "application/json");
    for (name, value) in request_headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap();
    let response = sender.send_request(request).await.expect("post request");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("body").to_bytes();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    (parts.status.as_u16(), bytes.to_vec(), headers)
}

/// HTTPS POST 经指定 ALPN（h2 → hyper h2 client；否则 h1）。JSON body；
/// 响应读到底（SSE 读尽），返回 (status, body, headers)。
/// claude 实际 ALPN=h2：POST+SSE 经 MITM 的守卫用例走该入口。
#[allow(clippy::too_many_arguments)]
pub async fn https_post_with_alpn(
    proxy_port: u16,
    host: &str,
    port: u16,
    path: &str,
    request_headers: &[(&str, &str)],
    body: &serde_json::Value,
    ca_cert: &CertificateDer<'static>,
    alpn: &[u8],
) -> (u16, String, Vec<(String, String)>) {
    let tls = tls_connect_via_proxy_with_alpn(proxy_port, host, port, ca_cert, alpn).await;
    let io = TokioIo::new(tls);
    let request = post_request(host, port, path, request_headers, body);
    if alpn == b"h2" {
        let (mut sender, connection) =
            hyper::client::conn::http2::Builder::new(TokioExecutor::new())
                .handshake(io)
                .await
                .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let response = sender.send_request(request).await.expect("h2 request");
        let (parts, body) = response.into_parts();
        let headers = header_pairs(&parts.headers);
        let bytes = body.collect().await.expect("body").to_bytes();
        return (
            parts.status.as_u16(),
            String::from_utf8_lossy(&bytes).to_string(),
            headers,
        );
    }
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("h1 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender.send_request(request).await.expect("h1 request");
    let (parts, body) = response.into_parts();
    let headers = header_pairs(&parts.headers);
    let bytes = body.collect().await.expect("body").to_bytes();
    (
        parts.status.as_u16(),
        String::from_utf8_lossy(&bytes).to_string(),
        headers,
    )
}

/// POST 请求构造（JSON body；额外头加在 Content-Type 之后）。
fn post_request(
    host: &str,
    port: u16,
    path: &str,
    request_headers: &[(&str, &str)],
    body: &serde_json::Value,
) -> Request<Full<Bytes>> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("https://{host}:{port}{path}"))
        .header(http::header::CONTENT_TYPE, "application/json");
    for (name, value) in request_headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("static post request")
}

/// 响应头 → (name, value) 对（大小写保留原样）。
fn header_pairs(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// CONNECT + TLS 原始流（ALPN 显式指定；调用方自行收发握手与帧，
/// h2 流中断用例借它保住 sender/body 的中断时机）。
pub async fn tls_connect_via_proxy_with_alpn(
    proxy_port: u16,
    host: &str,
    port: u16,
    ca_cert: &CertificateDer<'static>,
    alpn: &[u8],
) -> TlsStream<TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.clone()).unwrap();
    let mut client_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_config.alpn_protocols = vec![alpn.to_vec()];
    let connector = TlsConnector::from(Arc::new(client_config));
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
    let request = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let head = read_head(&mut stream).await;
    let (status, _, _) = parse_http_response(head.as_bytes());
    assert_eq!(status, 200, "CONNECT must succeed: {head}");
    let server_name = ServerName::try_from(host.to_string()).unwrap();
    connector.connect(server_name, stream).await.unwrap()
}

/// CONNECT + TLS 原始流（WS 测试客户端用；ALPN 固定 http/1.1）。
pub async fn tls_connect_via_proxy(
    proxy_port: u16,
    host: &str,
    port: u16,
    ca_cert: &CertificateDer<'static>,
) -> TlsStream<TcpStream> {
    tls_connect_via_proxy_with_alpn(proxy_port, host, port, ca_cert, b"http/1.1").await
}

/// 明文 known endpoint：absolute-form 请求（frontend → MITM plain entry）。
pub async fn http_get_via_mitm(
    frontend_port: u16,
    known_host: &str,
    origin_port: u16,
    path: &str,
) -> (u16, String) {
    let (status, body, _) = raw_http(
        frontend_port,
        &format!(
            "GET http://{known_host}:{origin_port}{path} HTTP/1.1\r\nHost: {known_host}:{origin_port}\r\nX-Agent-Router-Token: spoofed\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    (status, body)
}

/// SSE 首 chunk 时序（证明不缓冲）。
pub async fn sse_first_chunk_timing(port: u16, url: &str) -> (u16, u128, u128) {
    let start = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET {url} HTTP/1.1\r\nHost: {url}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut chunk = [0u8; 1024];
    let mut first_chunk_at: Option<u128> = None;
    let mut status = 0;
    let deadline = Duration::from_secs(10);
    loop {
        match tokio::time::timeout(deadline, stream.read(&mut chunk)).await {
            Err(_) | Ok(Err(_)) | Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let text = String::from_utf8_lossy(&chunk[..n]).to_string();
                if status == 0 {
                    let head_part = text.split("\r\n").next().unwrap_or("");
                    status = head_part
                        .split(' ')
                        .nth(1)
                        .and_then(|code| code.parse().ok())
                        .unwrap_or(0);
                }
                if text.contains("chunk-") && first_chunk_at.is_none() {
                    first_chunk_at = Some(start.elapsed().as_millis());
                }
            }
        }
    }
    let total = start.elapsed().as_millis();
    (status, first_chunk_at.unwrap_or(total), total)
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .expect("head read timeout")
            .expect("head read");
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            data.truncate(pos + 4);
            break;
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

/// 直接连 host:port。
pub async fn connect_host(host: &str, port: u16) -> TcpStream {
    TcpStream::connect((host, port)).await.unwrap()
}

/// 已见请求头快照。
pub fn lock_seen(seen: &SeenHeaders) -> std::sync::MutexGuard<'_, Vec<String>> {
    seen.lock().unwrap()
}

/// 轮询等待某事件出现（服务端 emit 是异步的；直接 snapshot 有竞态）。
pub async fn wait_for_event(sink: &CaptureSink, event: &str, timeout: Duration) -> bool {
    wait_for_event_matching(sink, |name, _| name == event, timeout).await
}

pub async fn wait_for_event_matching(
    sink: &CaptureSink,
    matches: impl Fn(&str, &serde_json::Value) -> bool,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        for (name, fields) in sink.snapshot() {
            if matches(&name, &fields) {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 轮询等待 FlowRecorder 出现匹配记录。
pub async fn wait_for_flow(
    recorder: &FlowRecorder,
    matches: impl Fn(&qioqio_gateway::FlowRecord) -> bool,
    timeout: Duration,
) -> Option<qioqio_gateway::FlowRecord> {
    let deadline = Instant::now() + timeout;
    loop {
        for record in recorder.snapshot() {
            if matches(&record) {
                return Some(record);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// WS 测试客户端（TLS 隧道内完成 RFC6455 握手；帧收发用网关 codec）。
pub struct WsTestConn<S> {
    pub stream: S,
    pub response_head: String,
}

impl<T: AsyncRead + AsyncWrite + Unpin> WsTestConn<T> {
    /// 发送一帧（client 方向：masked）。
    pub async fn send(&mut self, frame: &ws::Frame) {
        ws::write_frame(&mut self.stream, frame, true)
            .await
            .expect("client frame write");
    }

    /// 读取一帧（server 方向：unmasked）。
    pub async fn recv(&mut self) -> ws::Frame {
        ws::read_frame(&mut self.stream, false, ws::MAX_FRAME_PAYLOAD)
            .await
            .expect("server frame read")
    }

    /// 带超时的读取（close/EOF 悬挂保护）。
    pub async fn recv_timeout(&mut self, timeout: Duration) -> Option<ws::Frame> {
        tokio::time::timeout(timeout, self.recv()).await.ok()
    }
}

/// 经 frontend CONNECT + TLS 的 WS 握手（RFC6455；101 + Accept 校验）。
pub async fn ws_connect_via_mitm(
    frontend_port: u16,
    host: &str,
    port: u16,
    path: &str,
    ca_cert: &CertificateDer<'static>,
) -> WsTestConn<TlsStream<TcpStream>> {
    let mut tls = tls_connect_via_proxy(frontend_port, host, port, ca_cert).await;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let head = read_tls_head(&mut tls).await;
    let (status, _, _) = parse_http_response(head.as_bytes());
    assert_eq!(status, 101, "WS upgrade must succeed: {head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
        "Sec-WebSocket-Accept must match RFC 6455 example: {head}"
    );
    WsTestConn {
        stream: tls,
        response_head: head,
    }
}

/// 明文 absolute-form WS 握手（frontend 直连 relay 路径）。
pub async fn ws_connect_plain(
    frontend_port: u16,
    host: &str,
    port: u16,
    path: &str,
) -> WsTestConn<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .unwrap();
    let request = format!(
        "GET http://{host}:{port}{path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let head = read_head(&mut stream).await;
    let (status, _, _) = parse_http_response(head.as_bytes());
    assert_eq!(status, 101, "plain WS upgrade must succeed: {head}");
    WsTestConn {
        stream,
        response_head: head,
    }
}

async fn read_tls_head(stream: &mut TlsStream<TcpStream>) -> String {
    let mut data = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .expect("ws head read timeout")
            .expect("ws head read");
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            data.truncate(pos + 4);
            break;
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

/// 显式引用，防裁剪噪声。
#[allow(unused)]
fn _assert_streams<S: AsyncRead + AsyncWrite + AsyncWriteExt + Unpin>(_s: &S) {}
#[allow(unused)]
fn _assert_async_io(_s: &mut TcpStream) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
}
