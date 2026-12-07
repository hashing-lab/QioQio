//! Phase C 集成测试：验证 Frontend CONNECT 被动 ClientHello 采集与生命周期（I01–I08）。
//!
//! 覆盖：
//! - I01 / I07: MITM 分支 `CONNECT` 后经 `ClientHelloTapStream` 采集 JA3/JA4，同一 HTTP/2
//!   连接上的多条并发/串行请求共用一致 `ingress_tls`，不同连接（如 h2 vs http/1.1）互不串扰；
//! - I02: raw passthrough `CONNECT` 隧道在不解密内容前提下捕获 `frontend_connect_passthrough`；
//! - I03: 跨多次 TCP read 与多条 TLS Record 分片的 ClientHello 与单包完全一致；
//! - I06: 明文 HTTP 标 `not_tls`，截断握手标 `incomplete`，有界缓存正确淘汰不泄漏内存；
//! - I08: 序列化落库 JSON 不含原始 ClientHello 字节、私钥或会话密钥。

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use qioqio_capture::tls_fingerprint::{non_tls_info, parse_handshake_client_hello};
use qioqio_contract::IngressMode;
use qioqio_gateway::config::{
    BodyCapture, DevMode, GatewayConfig, Limits, Timeouts, UploadConfig, UpstreamRoute,
};
use qioqio_gateway::events::NoopSink;
use qioqio_gateway::fingerprint::{ClientHelloTapStream, ConnectionFingerprintStore};
use qioqio_gateway::flow::{FlowKind, FlowRecorder, FlowSink};
use qioqio_gateway::forward::full_body;
use qioqio_gateway::frontend::{FrontendDeps, FrontendServer};
use qioqio_gateway::identity::FixedIdentityResolver;
use qioqio_gateway::mitm::{MitmDeps, MitmServer};
use qioqio_gateway::policy::PolicyPlane;
use qioqio_gateway::tls::{LeafCertAuthority, UpstreamTls};
use qioqio_gateway::upstream::UpstreamConnector;
use qioqio_policy::{AppIdentity, BypassConfig, EndpointRegistry, OrderedRuleStore};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

type TestBoxBody =
    http_body_util::combinators::UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

async fn start_plain_http_origin() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let svc = PlainSvc;
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), svc)
                    .await;
            });
        }
    });
    (addr, handle)
}

#[derive(Clone)]
struct PlainSvc;

impl Service<Request<Incoming>> for PlainSvc {
    type Response = Response<TestBoxBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        Box::pin(async move {
            let path = req.uri().path().to_string();
            let body = req
                .into_body()
                .collect()
                .await
                .map(http_body_util::Collected::to_bytes)
                .unwrap_or_default();
            let reply = format!(r#"{{"path":"{}","echo_len":{}}}"#, path, body.len());
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(full_body(reply))
                .unwrap())
        })
    }
}

async fn start_gateway_pair(
    known_ports: Vec<u16>,
    use_https_origin: bool,
) -> (
    u16,
    Arc<LeafCertAuthority>,
    Arc<FlowRecorder>,
    Arc<ConnectionFingerprintStore>,
    qioqio_gateway::FrontendHandle,
    qioqio_gateway::MitmHandle,
) {
    let protocols = if use_https_origin {
        vec!["https"]
    } else {
        vec!["http"]
    };
    let endpoints_json = serde_json::json!({
        "version": 1,
        "endpoints": [{
            "id": "ep-fp-test",
            "provider": "fp-test",
            "hosts": ["localhost"],
            "ports": known_ports,
            "protocols": protocols,
            "adapter": "anthropic_messages",
            "routes": [{
                "path": "/v1/messages",
                "methods": ["POST", "GET"],
                "protocols": ["https"]
            }],
            "enabled": true
        }]
    });
    let registry = EndpointRegistry::from_document_str(&endpoints_json.to_string()).unwrap();
    let plane = Arc::new(PolicyPlane::new(
        BypassConfig::empty(),
        OrderedRuleStore::new(),
        registry,
    ));
    let ca = Arc::new(LeafCertAuthority::generate().unwrap());
    let recorder = Arc::new(FlowRecorder::new());
    let fingerprints = Arc::new(ConnectionFingerprintStore::default());

    let mut cfg = GatewayConfig {
        frontend_port: 0,
        mitm_port: 0,
        reserved_ports: vec![],
        upstream: UpstreamRoute::Direct,
        internal_token: "fp-test-token".to_string(),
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
        sink: Arc::new(NoopSink),
        ca: Arc::clone(&ca),
        upstream: Arc::new(UpstreamConnector::new(
            UpstreamRoute::Direct,
            Duration::from_secs(5),
        )),
        upstream_tls: Arc::new(UpstreamTls::new(&[]).unwrap()),
        llm: None,
        flow: Some(Arc::clone(&recorder) as Arc<dyn FlowSink>),
        babeltele: None,
        egress: None,
        fingerprints: Some(Arc::clone(&fingerprints)),
        middleware: None,
        hooks: None,
        capability_bridge: None,
    });
    let mitm = MitmServer::bind(Arc::new(cfg.clone()), mitm_deps)
        .await
        .unwrap();
    cfg.mitm_port = mitm.port();

    let frontend_deps = Arc::new(FrontendDeps {
        policy: Arc::clone(&plane),
        sink: Arc::new(NoopSink),
        resolver: Arc::new(FixedIdentityResolver::new(AppIdentity::default())),
        flow: Some(Arc::clone(&recorder) as Arc<dyn FlowSink>),
        fingerprints: Some(Arc::clone(&fingerprints)),
    });
    let frontend = FrontendServer::bind(Arc::new(cfg), frontend_deps)
        .await
        .unwrap();
    let port = frontend.port();
    (port, ca, recorder, fingerprints, frontend, mitm)
}

async fn connect_via_frontend_tunnel(
    frontend_port: u16,
    target_host: &str,
    target_port: u16,
) -> TcpStream {
    let mut tcp = TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .unwrap();
    let req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\n\r\n"
    );
    tcp.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 512];
    loop {
        let n = tcp.read(&mut tmp).await.unwrap();
        assert!(n > 0, "frontend closed CONNECT before 200");
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    tcp
}

fn tls_client_connector(ca: &LeafCertAuthority, alpn: Vec<&[u8]>) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.ca_cert_der().clone()).unwrap();
    let mut cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.into_iter().map(<[u8]>::to_vec).collect();
    TlsConnector::from(Arc::new(cfg))
}

#[tokio::test]
async fn ingress_mitm_h2_multiplex_shares_client_hello_and_avoids_bleed() {
    let (origin_addr, origin_task) = start_plain_http_origin().await;
    let (frontend_port, ca, recorder, fingerprints, frontend, mitm) =
        start_gateway_pair(vec![origin_addr.port()], false).await;

    // 1. Client A: single CONNECT TLS connection with ALPN ["h2"], sends 3 HTTP/2 requests
    let tcp_a = connect_via_frontend_tunnel(frontend_port, "localhost", origin_addr.port()).await;
    let tls_a = tls_client_connector(&ca, vec![b"h2"])
        .connect("localhost".try_into().unwrap(), tcp_a)
        .await
        .unwrap();

    let (mut sender_h2, conn_h2) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls_a))
            .await
            .unwrap();
    let h2_driver = tokio::spawn(async move {
        let _ = conn_h2.await;
    });

    for idx in 0..3 {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/messages")
            .header("host", format!("localhost:{}", origin_addr.port()))
            .body(full_body(format!(r#"{{"stream_idx":{idx}}}"#)))
            .unwrap();
        let resp = sender_h2.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("/v1/messages"), "{text}");
    }
    drop(sender_h2);
    let _ = h2_driver.await;

    // 2. Client B: separate CONNECT TLS connection with ALPN ["http/1.1"], sends 1 H1 request
    let tcp_b = connect_via_frontend_tunnel(frontend_port, "localhost", origin_addr.port()).await;
    let tls_b = tls_client_connector(&ca, vec![b"http/1.1"])
        .connect("localhost".try_into().unwrap(), tcp_b)
        .await
        .unwrap();
    let (mut sender_h1, conn_h1) = hyper::client::conn::http1::handshake(TokioIo::new(tls_b))
        .await
        .unwrap();
    let h1_driver = tokio::spawn(async move {
        let _ = conn_h1.await;
    });
    let req_b = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("host", format!("localhost:{}", origin_addr.port()))
        .body(full_body(r#"{"h1":true}"#))
        .unwrap();
    let resp_b = sender_h1.send_request(req_b).await.unwrap();
    assert_eq!(resp_b.status(), StatusCode::OK);
    let _ = resp_b.into_body().collect().await.unwrap();
    drop(sender_h1);
    let _ = h1_driver.await;

    // 3. Wait for all 4 FlowRecords
    let mut records = Vec::new();
    for _ in 0..40 {
        records = recorder.snapshot();
        if records.len() >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(records.len(), 4, "expected 3 h2 + 1 h1 flows");

    let h2_flows: Vec<_> = records
        .iter()
        .filter(|r| r.ingress_tls.as_ref().and_then(|t| t.alpn.as_deref()) == Some("h2"))
        .collect();
    let h1_flows: Vec<_> = records
        .iter()
        .filter(|r| r.ingress_tls.as_ref().and_then(|t| t.alpn.as_deref()) == Some("http/1.1"))
        .collect();
    assert_eq!(
        h2_flows.len(),
        3,
        "all 3 multiplexed HTTP/2 streams must carry h2 fingerprint"
    );
    assert_eq!(h1_flows.len(), 1);

    let first_fp = h2_flows[0].ingress_tls.as_ref().unwrap();
    assert_eq!(first_fp.capture_status, "captured");
    assert_eq!(first_fp.capture_point, "frontend_connect_mitm");
    assert_eq!(first_fp.transport.as_deref(), Some("tcp"));
    assert_eq!(first_fp.sni_present, Some(true));
    assert_eq!(first_fp.ja3.as_deref().unwrap().len(), 32);
    assert!(first_fp.ja4.as_deref().unwrap().starts_with("t13d"));
    for f in &h2_flows[1..] {
        assert_eq!(f.connection_id, h2_flows[0].connection_id);
        assert_eq!(f.ingress_tls.as_ref(), Some(first_fp));
    }
    let h1_fp = h1_flows[0].ingress_tls.as_ref().unwrap();
    assert_ne!(h1_flows[0].connection_id, h2_flows[0].connection_id);
    assert_ne!(h1_fp.ja4, first_fp.ja4);
    assert!(h1_fp.ja4.as_deref().unwrap().starts_with("t13d"));

    // Verify bounded store & zero raw secret/packet persistence (I08)
    assert_eq!(fingerprints.len(), 2);
    let serialized = serde_json::to_string(&records).unwrap();
    for forbidden in ["clientHello", "rawBytes", "PRIVATE KEY", "sessionTicket"] {
        assert!(!serialized.contains(forbidden), "{serialized}");
    }

    origin_task.abort();
    frontend.shutdown();
    mitm.shutdown();
}

#[tokio::test]
async fn ingress_raw_passthrough_collects_client_hello_without_decrypting() {
    // Unknown host/port behind TLS echo server -> Frontend takes raw passthrough branch
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_params = LeafCertAuthority::new_ca_params().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf_params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    leaf_params.is_ca = rcgen::IsCa::ExplicitNoCa;
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let mut tls_srv_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone()], key)
        .unwrap();
    tls_srv_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    let echo_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo_cfg = Arc::new(tls_srv_cfg);
    let echo_task = tokio::spawn(async move {
        if let Ok((tcp, _)) = echo_listener.accept().await
            && let Ok(mut tls) = TlsAcceptor::from(echo_cfg).accept(tcp).await
        {
            let mut buf = [0u8; 64];
            if let Ok(n) = tls.read(&mut buf).await
                && n > 0
            {
                let _ = tls.write_all(&buf[..n]).await;
                let _ = tls.shutdown().await;
            }
        }
    });

    let (_frontend_port, _ca, recorder, _fingerprints, frontend, mitm) =
        start_gateway_pair(vec![echo_addr.port().saturating_add(1)], true).await;
    let frontend_port = frontend.port();

    let tcp = connect_via_frontend_tunnel(frontend_port, "localhost", echo_addr.port()).await;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let mut client_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let mut tls = TlsConnector::from(Arc::new(client_cfg))
        .connect("localhost".try_into().unwrap(), tcp)
        .await
        .unwrap();
    tls.write_all(b"opaque-passthrough-secret").await.unwrap();
    let mut reply = vec![0u8; 64];
    let n = tls.read(&mut reply).await.unwrap();
    assert_eq!(&reply[..n], b"opaque-passthrough-secret");
    drop(tls);

    let mut records = Vec::new();
    for _ in 0..40 {
        records = recorder.snapshot();
        if !records.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].kind, FlowKind::Tunnel);
    assert!(records[0].request_body.is_none());
    assert!(records[0].response_body.is_none());
    let fp = records[0]
        .ingress_tls
        .as_ref()
        .expect("raw passthrough tunnel must record passive ClientHello metadata");
    assert_eq!(fp.capture_status, "captured");
    assert_eq!(fp.capture_point, "frontend_connect_passthrough");
    assert_eq!(fp.alpn.as_deref(), Some("http/1.1"));
    assert!(fp.ja4.as_deref().unwrap().starts_with("t13d"));

    echo_task.abort();
    frontend.shutdown();
    mitm.shutdown();
}

#[tokio::test]
async fn ingress_fragmented_client_hello_plain_http_not_tls_incomplete_and_bounded_store() {
    // 1. Plaintext HTTP proxy request -> not_tls
    let (origin_addr, origin_task) = start_plain_http_origin().await;
    let (frontend_port, _ca, recorder, _fingerprints, frontend, mitm) =
        start_gateway_pair(vec![origin_addr.port()], false).await;

    let mut plain_tcp = TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .unwrap();
    let plain_req = format!(
        "POST http://localhost:{}/v1/messages HTTP/1.1\r\nHost: localhost:{}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        origin_addr.port(),
        origin_addr.port()
    );
    plain_tcp.write_all(plain_req.as_bytes()).await.unwrap();
    let mut resp_bytes = Vec::new();
    plain_tcp.read_to_end(&mut resp_bytes).await.unwrap();
    assert!(String::from_utf8_lossy(&resp_bytes).contains("200 OK"));

    // 2. Truncated CONNECT TLS tunnel -> incomplete
    let dummy_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dummy_port = dummy_listener.local_addr().unwrap().port();
    let dummy_task = tokio::spawn(async move {
        if let Ok((mut s, _)) = dummy_listener.accept().await {
            let mut sink = Vec::new();
            let _ = s.read_to_end(&mut sink).await;
        }
    });
    let mut partial_tcp = connect_via_frontend_tunnel(frontend_port, "localhost", dummy_port).await;
    partial_tcp
        .write_all(&[0x16, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00])
        .await
        .unwrap();
    let _ = partial_tcp.shutdown().await;
    drop(partial_tcp);
    let _ = dummy_task.await;

    let mut records = Vec::new();
    for _ in 0..40 {
        records = recorder.snapshot();
        if records.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let http_flow = records
        .iter()
        .find(|r| r.kind == FlowKind::Http)
        .expect("plaintext http flow");
    let http_fp = http_flow.ingress_tls.as_ref().expect("not_tls metadata");
    assert_eq!(http_fp.capture_status, "not_tls");
    assert_eq!(http_fp.capture_point, "frontend_http");
    assert!(http_fp.ja3.is_none());
    assert!(http_fp.ja4.is_none());

    let tunnel_flow = records
        .iter()
        .find(|r| r.kind == FlowKind::Tunnel)
        .expect("incomplete tunnel flow");
    let tunnel_fp = tunnel_flow
        .ingress_tls
        .as_ref()
        .expect("incomplete metadata");
    assert_eq!(tunnel_fp.capture_status, "incomplete");
    assert!(tunnel_fp.ja4.is_none());

    // 3. Fragmented ClientHello across 2 TLS records + 7-byte TCP chunks in ClientHelloTapStream matches canonical parse
    let mut body = Vec::new();
    body.extend_from_slice(&0x0303u16.to_be_bytes());
    body.extend_from_slice(&[0x11u8; 32]);
    body.push(0);
    body.extend_from_slice(&4u16.to_be_bytes());
    body.extend_from_slice(&0x1301u16.to_be_bytes());
    body.extend_from_slice(&0x1302u16.to_be_bytes());
    body.extend_from_slice(&[1, 0]);
    let mut exts = Vec::new();
    exts.extend_from_slice(&0x002bu16.to_be_bytes());
    exts.extend_from_slice(&3u16.to_be_bytes());
    exts.extend_from_slice(&[2, 0x03, 0x04]);
    exts.extend_from_slice(&0x0010u16.to_be_bytes());
    exts.extend_from_slice(&5u16.to_be_bytes());
    exts.extend_from_slice(&3u16.to_be_bytes());
    exts.extend_from_slice(&[2, b'h', b'2']);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    let mut ch = vec![
        0x01,
        ((body.len() >> 16) & 0xff) as u8,
        ((body.len() >> 8) & 0xff) as u8,
        (body.len() & 0xff) as u8,
    ];
    ch.extend_from_slice(&body);
    let expected = parse_handshake_client_hello(&ch, false, "frontend_connect_mitm", 0);

    let mid = ch.len() / 2;
    let mut multi_rec = Vec::new();
    multi_rec.extend_from_slice(&[0x16, 0x03, 0x01]);
    multi_rec.extend_from_slice(&(mid as u16).to_be_bytes());
    multi_rec.extend_from_slice(&ch[..mid]);
    multi_rec.extend_from_slice(&[0x16, 0x03, 0x01]);
    multi_rec.extend_from_slice(&((ch.len() - mid) as u16).to_be_bytes());
    multi_rec.extend_from_slice(&ch[mid..]);

    let (client_end, mut server_end) = tokio::io::duplex(2048);
    let store = Arc::new(ConnectionFingerprintStore::new(3));
    let mut tap = ClientHelloTapStream::new(
        client_end,
        "frag-conn".to_string(),
        "frontend_connect_mitm",
        Some(Arc::clone(&store)),
    );
    let writer = tokio::spawn(async move {
        for piece in multi_rec.chunks(7) {
            server_end.write_all(piece).await.unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let _ = server_end.shutdown().await;
    });
    let mut drained = Vec::new();
    tap.read_to_end(&mut drained).await.unwrap();
    writer.await.unwrap();
    let got = store.get("frag-conn").expect("tap stored fragmented fp");
    assert_eq!(got.ja3, expected.ja3);
    assert_eq!(got.ja4, expected.ja4);

    // 4. Bounded FIFO eviction test
    for i in 0..5 {
        store.insert(format!("c-{i}"), non_tls_info("frontend_http", i as u64));
    }
    assert_eq!(store.len(), 3);
    assert!(store.get("frag-conn").is_none());
    assert!(store.get("c-0").is_none());
    assert!(store.get("c-2").is_some());
    assert!(store.get("c-4").is_some());

    origin_task.abort();
    frontend.shutdown();
    mitm.shutdown();
}
