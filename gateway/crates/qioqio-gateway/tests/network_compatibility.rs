//! Stage 08 网络兼容性、QUIC 安全透传、SOCKS5/HTTP 上游故障分类、TLS 真实握手与 Pinning 诊断测试。

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use qioqio_capture::{
    QuicVersion, build_sample_quic_tls_client_hello, seal_quic_initial_packet_fixture,
    tls_fingerprint::ClientHelloAssembler,
};
use qioqio_contract::{
    EgressTlsCustomConfig, EgressTlsFallbackMode, EgressTlsProfileBinding, IngressMode,
    IngressTlsInfo,
};
use qioqio_gateway::{
    Authority, EgressTarget, EgressTransportManager, EventSink, FlowRecorder, FlowSink,
    FrontendDeps, FrontendServer, GatewayConfig, Limits, MitmDeps, MitmServer, PolicyPlane,
    QuicObserverRegistry, QuicPassthroughRelay, Timeouts, UnknownIdentityResolver, UploadConfig,
    UpstreamFailureKind, UpstreamRoute,
    authority::is_loopback_host,
    forward::ForwardSpec,
    forward::full_body,
    tls::{LeafCertAuthority, UpstreamTls},
    upstream::UpstreamConnector,
};
use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use tokio_rustls::TlsAcceptor;

#[derive(Debug, Default)]
struct CollectingSink {
    events: Mutex<Vec<(String, Value)>>,
}

impl EventSink for CollectingSink {
    fn emit(&self, kind: &str, payload: Value) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push((kind.to_string(), payload));
        }
    }
}

impl CollectingSink {
    fn snapshot(&self) -> Vec<(String, Value)> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

#[tokio::test]
async fn stage08_quic_udp_passthrough_relay_extracts_v1_v2_and_classifies_failures() {
    // 本地真实 UDP 上游回显服务器（模拟 QUIC 服务端）
    let echo_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let echo_addr = echo_sock.local_addr().unwrap();
    let echo_clone = Arc::clone(&echo_sock);
    let echo_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok((n, peer)) = echo_clone.recv_from(&mut buf).await {
            let _ = echo_clone.send_to(&buf[..n], peer).await;
        }
    });

    let registry = Arc::new(QuicObserverRegistry::new());
    let relay = QuicPassthroughRelay::bind(
        "127.0.0.1:0".parse().unwrap(),
        echo_addr,
        Arc::clone(&registry),
    )
    .await
    .unwrap();
    let relay_addr = relay.local_addr();

    let cap = registry.capability();
    assert!(cap.live_capture_active);
    assert_eq!(cap.fingerprint_status.as_deref(), Some("supported_live"));
    assert_eq!(
        cap.mitm_status.as_deref(),
        Some("passthrough_only_http3_mitm_unsupported")
    );

    let dcid = hex_decode("8394c8f03e515708");
    let ch = build_sample_quic_tls_client_hello("api.anthropic.com", "h3");

    // 1. 乱序分片 RFC 9001 QUIC v1 Initial -> 字节级原样透传 + 成功恢复 JA4 q13d*
    let split = ch.len() / 2;
    let pkt_p2 =
        seal_quic_initial_packet_fixture(QuicVersion::V1, &dcid, 1, &[(split, &ch[split..])], 600);
    let pkt_p1 =
        seal_quic_initial_packet_fixture(QuicVersion::V1, &dcid, 0, &[(0, &ch[..split])], 600);

    let c1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c1.connect(relay_addr).await.unwrap();
    let mut rbuf = vec![0u8; 4096];

    c1.send(&pkt_p2).await.unwrap();
    let n2 = tokio::time::timeout(Duration::from_secs(2), c1.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        &rbuf[..n2],
        pkt_p2.as_slice(),
        "first datagram passed verbatim"
    );

    c1.send(&pkt_p1).await.unwrap();
    let n1 = tokio::time::timeout(Duration::from_secs(2), c1.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        &rbuf[..n1],
        pkt_p1.as_slice(),
        "second datagram passed verbatim"
    );

    // 2. RFC 9369 QUIC v2 Initial -> 同等 JA4 q* 且 passthrough_only
    let pkt_v2 = seal_quic_initial_packet_fixture(QuicVersion::V2, &dcid, 0, &[(0, &ch)], 1200);
    let c2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c2.connect(relay_addr).await.unwrap();
    c2.send(&pkt_v2).await.unwrap();
    let nv2 = tokio::time::timeout(Duration::from_secs(2), c2.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[..nv2], pkt_v2.as_slice());

    // 3. 不支持的 QUIC 版本（0xff00001d）
    let mut unsup = vec![0xc0, 0xff, 0x00, 0x00, 0x1d, 0x08];
    unsup.extend_from_slice(&[0u8; 32]);
    let c3 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c3.connect(relay_addr).await.unwrap();
    c3.send(&unsup).await.unwrap();
    let n3 = tokio::time::timeout(Duration::from_secs(2), c3.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&rbuf[..n3], unsup.as_slice());

    // 4. Short Header (1-RTT, insufficient key material) & 篡改 Initial AEAD
    let short_hdr = [0x40, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let c4 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c4.connect(relay_addr).await.unwrap();
    c4.send(&short_hdr).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), c4.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();

    let mut bad_aead = pkt_v2.clone();
    let last = bad_aead.len() - 1;
    bad_aead[last] ^= 0xff;
    let c5 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    c5.connect(relay_addr).await.unwrap();
    c5.send(&bad_aead).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), c5.recv(&mut rbuf))
        .await
        .unwrap()
        .unwrap();

    // 等待异步统计汇总完成
    let mut snap = registry.snapshot();
    for _ in 0..30 {
        snap = registry.snapshot();
        if snap.packets_captured >= 2
            && snap.unsupported_versions >= 1
            && snap.insufficient_key_material >= 1
            && snap.parse_failures >= 1
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(snap.packets_forwarded >= 6, "all UDP packets forwarded");
    assert_eq!(snap.packets_captured, 2, "both v1 fragmented & v2 captured");
    assert_eq!(snap.unsupported_versions, 1);
    assert_eq!(snap.insufficient_key_material, 1);
    assert_eq!(snap.parse_failures, 1);

    let captured_recs: Vec<_> = snap
        .recent_observations
        .iter()
        .filter(|r| r.fingerprint_status == "captured")
        .collect();
    assert_eq!(captured_recs.len(), 2);
    for rec in &captured_recs {
        assert_eq!(rec.mitm_status, "passthrough_only");
        assert!(rec.ja4.as_deref().is_some_and(|s| s.starts_with("q13d")));
        assert_eq!(rec.alpn.as_deref(), Some("h3"));
    }

    relay.shutdown();
    echo_task.abort();
}

#[tokio::test]
async fn stage08_upstream_socks5_http_failures_and_ipv6_loop_guard() {
    // 1. 目标回显 TCP 服务
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    let target_task = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = target_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf).await
                    && n > 0
                {
                    let _ = s.write_all(&buf[..n]).await;
                }
            });
        }
    });

    // 2. 本地 RFC 1928/1929 SOCKS5 代理（支持用户名/密码认证，模拟拒绝码）
    let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_port = socks_listener.local_addr().unwrap().port();
    let socks_task = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = socks_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut hdr = [0u8; 2];
                if s.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x05 {
                    return;
                }
                let mut methods = vec![0u8; usize::from(hdr[1])];
                if s.read_exact(&mut methods).await.is_err() {
                    return;
                }
                if methods.contains(&0x02) {
                    let _ = s.write_all(&[0x05, 0x02]).await;
                    let mut u_hdr = [0u8; 2];
                    if s.read_exact(&mut u_hdr).await.is_err() {
                        return;
                    }
                    let mut user = vec![0u8; usize::from(u_hdr[1])];
                    let _ = s.read_exact(&mut user).await;
                    let mut plen = [0u8; 1];
                    let _ = s.read_exact(&mut plen).await;
                    let mut pass = vec![0u8; usize::from(plen[0])];
                    let _ = s.read_exact(&mut pass).await;
                    if user != b"qio" || pass != b"secret" {
                        let _ = s.write_all(&[0x01, 0x01]).await;
                        return;
                    }
                    let _ = s.write_all(&[0x01, 0x00]).await;
                } else {
                    let _ = s.write_all(&[0x05, 0x00]).await;
                }

                // Wait for CONNECT request (if probe closes immediately, exit cleanly)
                let mut req = [0u8; 4];
                if s.read_exact(&mut req).await.is_err() {
                    return;
                }
                let (dest_host, dest_port) = match req[3] {
                    0x01 => {
                        let mut b = [0u8; 6];
                        if s.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        let ip = std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3]);
                        (ip.to_string(), u16::from_be_bytes([b[4], b[5]]))
                    }
                    0x03 => {
                        let mut l = [0u8; 1];
                        let _ = s.read_exact(&mut l).await;
                        let mut dom = vec![0u8; usize::from(l[0])];
                        let _ = s.read_exact(&mut dom).await;
                        let mut p = [0u8; 2];
                        let _ = s.read_exact(&mut p).await;
                        (
                            String::from_utf8_lossy(&dom).to_string(),
                            u16::from_be_bytes(p),
                        )
                    }
                    _ => return,
                };
                if dest_host == "refused.internal" {
                    let _ = s
                        .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await;
                    return;
                }
                if let Ok(mut up) = TcpStream::connect((dest_host.as_str(), dest_port)).await {
                    let _ = s
                        .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                        .await;
                    let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
                }
            });
        }
    });

    // SOCKS5 凭据隐藏展示 + 正确凭据隧道打通
    let route_ok =
        UpstreamRoute::parse_probe_str(&format!("socks5://qio:secret@127.0.0.1:{socks_port}"))
            .unwrap();
    assert_eq!(
        route_ok.display(),
        format!("socks5://127.0.0.1:{socks_port}")
    );
    let conn_ok = UpstreamConnector::new(route_ok, Duration::from_secs(3)).with_epoch(7);
    assert_eq!(conn_ok.epoch(), 7);
    let diag_ok = conn_ok.probe(&[18080, 18081]).await;
    assert!(diag_ok.ok, "{diag_ok:?}");

    let mut tunnel = conn_ok
        .tcp_stream("127.0.0.1", target_addr.port())
        .await
        .unwrap();
    tunnel.write_all(b"hello-socks5").await.unwrap();
    let mut echoed = [0u8; 16];
    let n = tunnel.read(&mut echoed).await.unwrap();
    assert_eq!(&echoed[..n], b"hello-socks5");

    // SOCKS5 认证失败 -> AuthFailed
    let conn_bad_auth = UpstreamConnector::new(
        UpstreamRoute::Socks5 {
            host: "127.0.0.1".into(),
            port: socks_port,
            username: Some("qio".into()),
            password: Some("wrong".into()),
        },
        Duration::from_secs(3),
    );
    let err_auth = conn_bad_auth
        .tcp_stream("127.0.0.1", target_addr.port())
        .await
        .unwrap_err();
    assert_eq!(
        UpstreamConnector::classify_error(&err_auth),
        UpstreamFailureKind::AuthFailed
    );
    let diag_auth = conn_bad_auth.probe(&[18080]).await;
    assert!(!diag_auth.ok);
    assert_eq!(diag_auth.failure_kind.as_deref(), Some("auth_failed"));

    // SOCKS5 握手被拒 -> SocksHandshakeFailed
    let err_socks = conn_ok
        .tcp_stream("refused.internal", 443)
        .await
        .unwrap_err();
    assert_eq!(
        UpstreamConnector::classify_error(&err_socks),
        UpstreamFailureKind::SocksHandshakeFailed
    );

    // HTTP CONNECT 407 -> AuthFailed
    let http_407_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_407_port = http_407_listener.local_addr().unwrap().port();
    let http_407_task = tokio::spawn(async move {
        if let Ok((mut s, _)) = http_407_listener.accept().await {
            let mut b = [0u8; 512];
            let _ = s.read(&mut b).await;
            let _ = s
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\n\r\n")
                .await;
        }
    });
    let conn_407 = UpstreamConnector::new(
        UpstreamRoute::Http {
            host: "127.0.0.1".into(),
            port: http_407_port,
        },
        Duration::from_secs(3),
    );
    let err_407 = conn_407.tcp_stream("example.com", 443).await.unwrap_err();
    assert_eq!(
        UpstreamConnector::classify_error(&err_407),
        UpstreamFailureKind::AuthFailed
    );

    // DNS 失败与 ProxyLoop 校验与 IPv6 loopback 检查
    let direct_conn = UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(2));
    let dns_err = direct_conn
        .tcp_stream("nonexistent.qioqio.invalid", 443)
        .await
        .unwrap_err();
    assert_eq!(
        UpstreamConnector::classify_error(&dns_err),
        UpstreamFailureKind::DnsFailed
    );

    let loop_diag = UpstreamConnector::new(
        UpstreamRoute::Socks5 {
            host: "::1".into(),
            port: 18080,
            username: None,
            password: None,
        },
        Duration::from_secs(1),
    )
    .probe(&[18080, 18081])
    .await;
    assert!(!loop_diag.ok);
    assert_eq!(loop_diag.failure_kind.as_deref(), Some("proxy_loop"));
    assert_eq!(loop_diag.target, "socks5://[::1]:18080");

    assert!(is_loopback_host("[::1]"));
    let v6_auth = Authority::parse("[::1]:8443", 443).unwrap();
    assert_eq!(v6_auth.authority_value(), "[::1]:8443");

    let cfg_loop = GatewayConfig {
        frontend_port: 18080,
        mitm_port: 18081,
        reserved_ports: vec![18082],
        upstream: UpstreamRoute::Socks5 {
            host: "127.0.0.1".into(),
            port: 18080,
            username: None,
            password: None,
        },
        internal_token: "tok".into(),
        session_secret: None,
        ingress_mode: IngressMode::SystemProxy,
        limits: Limits::default(),
        upload: UploadConfig::default(),
        timeouts: Timeouts::default(),
        body_capture: Default::default(),
        dev_mode: Default::default(),
    };
    let violations = cfg_loop.validate().unwrap_err();
    assert!(violations.iter().any(|v| v.code == "upstream_conflict"));

    socks_task.abort();
    target_task.abort();
    http_407_task.abort();
}

fn build_test_cert(
    san: &str,
    alpn: &[&[u8]],
    tls12_only: bool,
) -> (CertificateDer<'static>, Arc<rustls::ServerConfig>) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_params = LeafCertAuthority::new_ca_params().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf_params = rcgen::CertificateParams::new(vec![san.to_string()]).unwrap();
    leaf_params.is_ca = rcgen::IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let versions = if tls12_only {
        vec![&rustls::version::TLS12]
    } else {
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    };
    let mut cfg = rustls::ServerConfig::builder_with_protocol_versions(&versions)
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone(), ca_cert.der().clone()], key)
        .unwrap();
    cfg.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    (ca_cert.der().clone(), Arc::new(cfg))
}

#[derive(Clone)]
struct SimpleOkSvc;

impl Service<http::Request<hyper::body::Incoming>> for SimpleOkSvc {
    type Response =
        http::Response<http_body_util::combinators::UnsyncBoxBody<Bytes, std::convert::Infallible>>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn call(&self, _req: http::Request<hyper::body::Incoming>) -> Self::Future {
        Box::pin(async move {
            Ok(http::Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"ok")).boxed_unsync())
                .unwrap())
        })
    }
}

async fn start_wire_inspect_tls_server(
    alpn: Vec<&[u8]>,
    tls12_only: bool,
) -> (
    SocketAddr,
    CertificateDer<'static>,
    Arc<Mutex<Vec<IngressTlsInfo>>>,
    tokio::task::JoinHandle<()>,
) {
    let (ca_der, cfg) = build_test_cert("localhost", &alpn, tls12_only);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hellos = Arc::new(Mutex::new(Vec::new()));
    let hellos_ref = Arc::clone(&hellos);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let cfg = Arc::clone(&cfg);
            let hellos = Arc::clone(&hellos_ref);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                if let Ok(n) = tcp.peek(&mut buf).await
                    && n > 0
                {
                    let mut asm = ClientHelloAssembler::new();
                    if let Some(info) = asm.push(&buf[..n], "wire_inspect", 1) {
                        hellos.lock().unwrap().push(info);
                    }
                }
                let Ok(tls) = TlsAcceptor::from(cfg).accept(tcp).await else {
                    return;
                };
                let alpn = tls.get_ref().1.alpn_protocol().map(|b| b.to_vec());
                let io = TokioIo::new(tls);
                if alpn.as_deref() == Some(b"h2") {
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(io, SimpleOkSvc)
                    .await;
                } else {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, SimpleOkSvc)
                        .await;
                }
            });
        }
    });
    (addr, ca_der, hellos, handle)
}

#[tokio::test]
async fn stage08_tls_wire_impersonation_observed_ingress_and_pinning_passthrough() {
    // 1. 真实 TLS 服务端嗅探 Wire ClientHello 行为差异（不仅仅是 JA4 哈希）
    let (addr, ca_der, hellos, srv_task) =
        start_wire_inspect_tls_server(vec![b"h2", b"http/1.1"], false).await;

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "provider:chrome".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "chrome_136".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    bindings.insert(
        "provider:firefox".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "firefox_136".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    bindings.insert(
        "provider:custom12".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "custom".to_string(),
            custom: Some(EgressTlsCustomConfig {
                alpn: vec!["http/1.1".to_string()],
                min_tls_version: Some("1.2".to_string()),
                max_tls_version: Some("1.2".to_string()),
                cipher_list: Some(
                    "ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES128-GCM-SHA256".to_string(),
                ),
                grease: Some(false),
                permute_extensions: Some(false),
                ..Default::default()
            }),
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    bindings.insert(
        "provider:observed".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "observed_ingress".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Compatibility,
        },
    );

    let mgr = EgressTransportManager::new(std::slice::from_ref(&ca_der), bindings).unwrap();
    let upstream = UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(5));
    let tls = UpstreamTls::new(std::slice::from_ref(&ca_der)).unwrap();
    let auth = Authority::from_parts("localhost", addr.port()).unwrap();
    let pq: http::uri::PathAndQuery = "/v1/messages".parse().unwrap();

    for prov in ["chrome", "firefox", "custom12"] {
        let res = mgr
            .forward_with_ingress(
                ForwardSpec {
                    method: Method::POST,
                    path_and_query: Some(&pq),
                    headers: HeaderMap::new(),
                    body: full_body("{}"),
                    authority: &auth,
                    use_tls: true,
                    upstream: &upstream,
                    tls: Some(&tls),
                    handshake_timeout: Duration::from_secs(5),
                },
                EgressTarget {
                    provider: prov,
                    endpoint_id: "",
                    host: "localhost",
                    port: addr.port(),
                },
                None,
            )
            .await;
        assert!(res.response.unwrap().status().is_success(), "{prov}");
    }

    // `observed_ingress` 在有客户端入站观测与无入站观测时分别触发映射与安全回退 standard
    let observed_client = IngressTlsInfo {
        ja3: Some("deadbeef".into()),
        ja3_raw: None,
        ja4: Some("t13d1516h2_8daaf6152771_e5627efa2ab1".into()),
        tls_version: Some("1.3".into()),
        alpn: Some("h2".into()),
        sni_present: Some(true),
        transport: Some("tcp".into()),
        capture_status: "captured".into(),
        capture_point: "frontend_connect_mitm".into(),
        observed_at: Some(1),
        parser_version: None,
    };
    let res_obs_hit = mgr
        .forward_with_ingress(
            ForwardSpec {
                method: Method::GET,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(""),
                authority: &auth,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "observed",
                endpoint_id: "",
                host: "localhost",
                port: addr.port(),
            },
            Some(&observed_client),
        )
        .await;
    let info_obs_hit = res_obs_hit.egress_tls_profile.unwrap();
    assert_eq!(info_obs_hit.configured_profile, "observed_ingress");
    assert_eq!(info_obs_hit.actual_profile, "chrome_136");

    let res_obs_miss = mgr
        .forward_with_ingress(
            ForwardSpec {
                method: Method::GET,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(""),
                authority: &auth,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "observed",
                endpoint_id: "",
                host: "localhost",
                port: addr.port(),
            },
            None,
        )
        .await;
    let info_obs_miss = res_obs_miss.egress_tls_profile.unwrap();
    assert!(info_obs_miss.fallback_triggered);
    assert_eq!(info_obs_miss.actual_profile, "standard");

    let captured_hellos = hellos.lock().unwrap().clone();
    assert_eq!(captured_hellos.len(), 5);
    assert_ne!(
        captured_hellos[0].ja4, captured_hellos[1].ja4,
        "chrome_136 and firefox_136 produce distinct wire JA4s"
    );
    assert_ne!(
        captured_hellos[0].ja3_raw, captured_hellos[1].ja3_raw,
        "ciphers/extensions/ordering differ materially on the wire"
    );
    assert_eq!(captured_hellos[2].alpn.as_deref(), Some("http/1.1"));
    assert_eq!(captured_hellos[2].tls_version.as_deref(), Some("TLS 1.2"));

    // 2. TLS Pinning / 客户端拒绝未信任 MITM CA 时绝不绕过 Pinning，发出显式诊断事件
    let sink = Arc::new(CollectingSink::default());
    let ca = Arc::new(LeafCertAuthority::generate().unwrap());
    let flow_rec = Arc::new(FlowRecorder::new());
    let policy = Arc::new(PolicyPlane::new(
        BypassConfig::builtin(),
        OrderedRuleStore::new(),
        EndpointRegistry::builtin(),
    ));
    let mitm = MitmServer::bind(
        Arc::new(GatewayConfig {
            frontend_port: 0,
            mitm_port: 0,
            reserved_ports: vec![],
            upstream: UpstreamRoute::Direct,
            internal_token: "mitm-tok".into(),
            session_secret: None,
            ingress_mode: IngressMode::SystemProxy,
            limits: Limits::default(),
            upload: UploadConfig::default(),
            timeouts: Timeouts::default(),
            body_capture: Default::default(),
            dev_mode: Default::default(),
        }),
        Arc::new(MitmDeps {
            policy: Arc::clone(&policy),
            sink: Arc::clone(&sink) as Arc<dyn EventSink>,
            ca,
            upstream: Arc::new(
                UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(3)).with_epoch(3),
            ),
            upstream_tls: Arc::new(UpstreamTls::new(&[]).unwrap()),
            llm: None,
            flow: Some(Arc::clone(&flow_rec) as Arc<dyn FlowSink>),
            babeltele: None,
            egress: None,
            fingerprints: None,
            middleware: None,
            hooks: None,
            capability_bridge: None,
        }),
    )
    .await
    .unwrap();

    // 开启一个 Frontend 来验证 MITM token 隧道 + 客户端拒信 CA（empty RootCertStore 模拟 TLS Pinning 拒绝）
    let mut frontend_cfg = GatewayConfig {
        frontend_port: 0,
        mitm_port: mitm.port(),
        reserved_ports: vec![],
        upstream: UpstreamRoute::Direct,
        internal_token: "mitm-tok".into(),
        session_secret: None,
        ingress_mode: IngressMode::SystemProxy,
        limits: Limits::default(),
        upload: UploadConfig::default(),
        timeouts: Timeouts::default(),
        body_capture: Default::default(),
        dev_mode: Default::default(),
    };
    frontend_cfg.mitm_port = mitm.port();
    let frontend = FrontendServer::bind(
        Arc::new(frontend_cfg),
        Arc::new(FrontendDeps {
            policy,
            sink: Arc::clone(&sink) as Arc<dyn EventSink>,
            resolver: Arc::new(UnknownIdentityResolver),
            flow: Some(Arc::clone(&flow_rec) as Arc<dyn FlowSink>),
            fingerprints: None,
        }),
    )
    .await
    .unwrap();

    let mut proxy_tcp = TcpStream::connect(("127.0.0.1", frontend.port()))
        .await
        .unwrap();
    proxy_tcp
        .write_all(b"CONNECT api.anthropic.com:443 HTTP/1.1\r\nHost: api.anthropic.com:443\r\n\r\n")
        .await
        .unwrap();
    let mut resp_buf = [0u8; 512];
    let n = proxy_tcp.read(&mut resp_buf).await.unwrap();
    assert!(String::from_utf8_lossy(&resp_buf[..n]).starts_with("HTTP/1.1 200"));

    // 客户端持有空 RootCertStore（模拟证书固定应用拒绝 QioQio 本地 CA）
    let pinned_client_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(pinned_client_cfg));
    let handshake_res = connector
        .connect("api.anthropic.com".try_into().unwrap(), proxy_tcp)
        .await;
    assert!(
        handshake_res.is_err(),
        "pinned client must fail TLS handshake cleanly"
    );

    let mut tls_failed_event = None;
    for _ in 0..30 {
        tls_failed_event = sink
            .snapshot()
            .into_iter()
            .find(|(k, _)| k == "mitm_tls_failed")
            .map(|(_, v)| v);
        if tls_failed_event.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let evt = tls_failed_event.expect("mitm_tls_failed must be emitted");
    assert_eq!(evt["host"], "api.anthropic.com");
    assert_eq!(evt["classification"], "client_rejected_ca_or_pinned");
    assert_eq!(
        evt["suggested_action"],
        "safe_passthrough_never_bypass_pinning"
    );

    frontend.shutdown();
    mitm.shutdown();
    srv_task.abort();
}
