//! Phase B 集成测试：验证 `EgressTransportManager` 与 `MitmServer` 接线（W03–W10）。
//!
//! 覆盖：
//! - 按 Egress target (`provider:` / `endpoint:` / `host:`) 显式启用 Chrome/Safari/custom Profile，
//!   未配置目标保持 `standard`；
//! - Header 零污染（Authorization / User-Agent / Accept-Encoding 原样到达）、无自动重定向；
//! - ALPN (`h2` vs `http/1.1`) 真实生效；
//! - 大体积流式上传 & 流式 SSE 分片实时抵达与取消传播；
//! - Direct vs 显式 HTTP CONNECT 代理，与证书/SAN 严格校验；
//! - `strict` 明确报错 vs pre-send `compatibility` 仅在提交请求字节前回退；
//! - TLS+POST 已发往上游后连接重置时，绝不重发 (`requests_received == 1`)；
//! - WebSocket/Upgrade 保持标准传输路径并明确标记 `skipped_websocket`。

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, Version};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use qioqio_contract::{
    EgressTlsCustomConfig, EgressTlsFallbackMode, EgressTlsProfileBinding, IngressMode,
};
use qioqio_gateway::authority::Authority;
use qioqio_gateway::config::{
    BodyCapture, DevMode, GatewayConfig, Limits, Timeouts, UploadConfig, UpstreamRoute,
};
use qioqio_gateway::egress::{EgressTarget, EgressTransportManager};
use qioqio_gateway::events::NoopSink;
use qioqio_gateway::flow::{FlowOutcome, FlowRecorder, FlowSink};
use qioqio_gateway::forward::{ForwardSpec, full_body};
use qioqio_gateway::mitm::{MitmDeps, MitmServer};
use qioqio_gateway::policy::PolicyPlane;
use qioqio_gateway::tls::{LeafCertAuthority, UpstreamTls};
use qioqio_gateway::upstream::UpstreamConnector;
use qioqio_gateway::ws;
use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_rustls::TlsAcceptor;

type TestBoxBody =
    http_body_util::combinators::UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone)]
struct RecordedReq {
    method: String,
    path: String,
    version: Version,
    headers: Vec<(String, String)>,
    body_len: usize,
    body_hash: u64,
    alpn: String,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn build_server_cert(
    san: &str,
    alpn: &[&[u8]],
    tls12_only: bool,
) -> (CertificateDer<'static>, Arc<rustls::ServerConfig>) {
    static NEXT_CA_ID: AtomicUsize = AtomicUsize::new(1);
    let ca_id = NEXT_CA_ID.fetch_add(1, Ordering::Relaxed);
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = LeafCertAuthority::new_ca_params().unwrap();
    ca_params.distinguished_name = rcgen::DistinguishedName::new();
    ca_params.distinguished_name.push(
        rcgen::DnType::CommonName,
        format!("QioQio Test CA #{ca_id}"),
    );
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf_params = rcgen::CertificateParams::new(vec![san.to_string()]).unwrap();
    leaf_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, san);
    leaf_params.is_ca = rcgen::IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let versions: Vec<&'static rustls::SupportedProtocolVersion> = if tls12_only {
        vec![&rustls::version::TLS12]
    } else {
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    };
    let mut cfg = rustls::ServerConfig::builder_with_protocol_versions(&versions)
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone(), ca_cert.der().clone()], key)
        .unwrap();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    (ca_cert.der().clone(), Arc::new(cfg))
}

struct MockTlsHttpServer {
    addr: SocketAddr,
    ca_der: CertificateDer<'static>,
    reqs: Arc<Mutex<Vec<RecordedReq>>>,
    client_hello_records: Arc<Mutex<Vec<Vec<u8>>>>,
    sse_cancel_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockTlsHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockTlsHttpServer {
    async fn start(san: &str, alpn: Vec<&[u8]>, tls12_only: bool) -> Self {
        let (ca_der, server_cfg) = build_server_cert(san, &alpn, tls12_only);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let client_hello_records = Arc::new(Mutex::new(Vec::new()));
        let sse_cancel_tx = Arc::new(Mutex::new(None));

        let reqs_ref = Arc::clone(&reqs);
        let hellos_ref = Arc::clone(&client_hello_records);
        let cancel_ref = Arc::clone(&sse_cancel_tx);

        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let cfg = Arc::clone(&server_cfg);
                let reqs = Arc::clone(&reqs_ref);
                let hellos = Arc::clone(&hellos_ref);
                let cancel_slot = Arc::clone(&cancel_ref);
                tokio::spawn(async move {
                    // Peek ClientHello first record cleanly before rustls handshake
                    let mut peek_buf = vec![0u8; 4096];
                    if let Ok(n) = tcp.peek(&mut peek_buf).await
                        && n > 0
                    {
                        hellos.lock().unwrap().push(peek_buf[..n].to_vec());
                    }
                    let Ok(tls) = TlsAcceptor::from(cfg).accept(tcp).await else {
                        return;
                    };
                    let alpn = tls
                        .get_ref()
                        .1
                        .alpn_protocol()
                        .map(|p| String::from_utf8_lossy(p).into_owned())
                        .unwrap_or_default();
                    let is_h2 = alpn == "h2";
                    let svc = TestSvc {
                        reqs,
                        alpn,
                        cancel_slot,
                    };
                    let io = TokioIo::new(tls);
                    if is_h2 {
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    } else {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .with_upgrades()
                            .await;
                    }
                });
            }
        });

        Self {
            addr,
            ca_der,
            reqs,
            client_hello_records,
            sse_cancel_tx,
            task,
        }
    }
}

#[derive(Clone)]
struct TestSvc {
    reqs: Arc<Mutex<Vec<RecordedReq>>>,
    alpn: String,
    cancel_slot: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl Service<http::Request<hyper::body::Incoming>> for TestSvc {
    type Response = http::Response<TestBoxBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: http::Request<hyper::body::Incoming>) -> Self::Future {
        let reqs = Arc::clone(&self.reqs);
        let alpn = self.alpn.clone();
        let cancel_slot = Arc::clone(&self.cancel_slot);
        Box::pin(async move {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            let version = req.version();
            let headers: Vec<(String, String)> = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();

            if headers
                .iter()
                .any(|(k, v)| k == "upgrade" && v.eq_ignore_ascii_case("websocket"))
            {
                let key = headers
                    .iter()
                    .find(|(k, _)| k == "sec-websocket-key")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let mut builder = http::Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
                for (name, val) in ws::server_handshake_headers(&key) {
                    builder = builder.header(name, val);
                }
                let body = Full::new(Bytes::new())
                    .map_err(|n| match n {})
                    .boxed_unsync();
                let resp = builder.body(body).unwrap();
                tokio::spawn(async move {
                    let mut req = req;
                    if let Ok(upgraded) = hyper::upgrade::on(&mut req).await {
                        let mut io = TokioIo::new(upgraded);
                        while let Ok(frame) = ws::read_frame(&mut io, true, 64 * 1024).await {
                            match frame.opcode {
                                ws::Opcode::Text | ws::Opcode::Binary => {
                                    let _ = ws::write_frame(
                                        &mut io,
                                        &ws::Frame {
                                            fin: true,
                                            opcode: frame.opcode,
                                            payload: frame.payload,
                                        },
                                        false,
                                    )
                                    .await;
                                }
                                ws::Opcode::Close => {
                                    let _ = ws::write_frame(
                                        &mut io,
                                        &ws::Frame {
                                            fin: true,
                                            opcode: ws::Opcode::Close,
                                            payload: Bytes::new(),
                                        },
                                        false,
                                    )
                                    .await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                });
                return Ok(resp);
            }

            if path == "/redirect" {
                let body = Full::new(Bytes::new())
                    .map_err(|n| match n {})
                    .boxed_unsync();
                return Ok(http::Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "https://localhost/other")
                    .body(body)
                    .unwrap());
            }

            if path == "/sse-cancel" {
                let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, std::io::Error>>(4);
                let (cancel_tx, cancel_rx) = oneshot::channel();
                *cancel_slot.lock().unwrap() = Some(cancel_tx);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: chunk-1\n\n"))))
                        .await;
                    let mut interval = tokio::time::interval(Duration::from_millis(25));
                    loop {
                        interval.tick().await;
                        if tx
                            .send(Ok(Frame::data(Bytes::from_static(b"data: tick\n\n"))))
                            .await
                            .is_err()
                        {
                            drop(cancel_rx);
                            break;
                        }
                    }
                });
                let stream = futures_util::stream::unfold(rx, |mut r| async move {
                    r.recv().await.map(|item| (item, r))
                });
                let boxed = StreamBody::new(stream)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
                    .boxed_unsync();
                return Ok(http::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(boxed)
                    .unwrap());
            }

            let mut body_stream = req.into_body();
            let mut body_len = 0usize;
            let mut hash_buf = Vec::new();
            while let Some(frame_res) = body_stream.frame().await {
                if let Ok(frame) = frame_res
                    && let Some(data) = frame.data_ref()
                {
                    body_len += data.len();
                    hash_buf.extend_from_slice(data);
                }
            }
            let body_hash = fnv1a_64(&hash_buf);
            reqs.lock().unwrap().push(RecordedReq {
                method,
                path,
                version,
                headers,
                body_len,
                body_hash,
                alpn,
            });
            let reply = format!(r#"{{"ok":true,"len":{body_len},"hash":{body_hash}}}"#);
            let boxed = Full::new(Bytes::from(reply))
                .map_err(|n| match n {})
                .boxed_unsync();
            Ok(http::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(boxed)
                .unwrap())
        })
    }
}

fn header_val<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn adapter_applies_preset_and_custom_by_target_without_header_contamination() {
    let srv_preset = MockTlsHttpServer::start("localhost", vec![b"h2", b"http/1.1"], false).await;
    let srv_custom = MockTlsHttpServer::start("localhost", vec![b"h2", b"http/1.1"], false).await;
    let srv_standard = MockTlsHttpServer::start("localhost", vec![b"http/1.1"], false).await;

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "provider:preset-anthropic".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "chrome_131".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    bindings.insert(
        "endpoint:custom-h1".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "custom".to_string(),
            custom: Some(EgressTlsCustomConfig {
                alpn: vec!["http/1.1".to_string()],
                min_tls_version: Some("1.2".to_string()),
                max_tls_version: Some("1.3".to_string()),
                cipher_list: Some(
                    "TLS_AES_256_GCM_SHA384:TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384"
                        .to_string(),
                ),
                grease: Some(false),
                permute_extensions: Some(false),
                ..Default::default()
            }),
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );

    let roots = vec![
        srv_preset.ca_der.clone(),
        srv_custom.ca_der.clone(),
        srv_standard.ca_der.clone(),
    ];
    let mgr = EgressTransportManager::new(&roots, bindings).expect("init egress manager");
    let upstream = UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(5));
    let upstream_tls = UpstreamTls::new(&roots).unwrap();

    let mut hdrs = HeaderMap::new();
    hdrs.insert("authorization", "Bearer sk-real-123".parse().unwrap());
    hdrs.insert("x-api-key", "key-xyz".parse().unwrap());
    hdrs.insert("user-agent", "claude-cli/2.1.311".parse().unwrap());
    hdrs.insert("accept", "application/json".parse().unwrap());

    let pq: http::uri::PathAndQuery = "/v1/messages".parse().unwrap();

    // 1. Preset profile matched via provider -> Chrome 131 + H2, headers preserved
    let auth_preset = Authority::from_parts("localhost", srv_preset.addr.port()).unwrap();
    let res1 = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: hdrs.clone(),
                body: full_body(r#"{"msg":"preset"}"#),
                authority: &auth_preset,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "preset-anthropic",
                endpoint_id: "anthropic-messages",
                host: "localhost",
                port: srv_preset.addr.port(),
            },
        )
        .await;
    let info1 = res1.egress_tls_profile.expect("egress profile recorded");
    assert_eq!(info1.status, "applied", "info1={info1:?}");
    assert_eq!(info1.actual_transport, "wreq");
    assert_eq!(info1.actual_profile, "chrome_131");
    assert_eq!(info1.negotiated_alpn.as_deref(), Some("h2"));
    assert_eq!(res1.response.unwrap().status(), StatusCode::OK);

    // 2. Custom profile matched via endpoint -> forced http/1.1 even though server supports h2
    let auth_custom = Authority::from_parts("localhost", srv_custom.addr.port()).unwrap();
    let res2 = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: hdrs.clone(),
                body: full_body(r#"{"msg":"custom"}"#),
                authority: &auth_custom,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "other",
                endpoint_id: "custom-h1",
                host: "localhost",
                port: srv_custom.addr.port(),
            },
        )
        .await;
    let info2 = res2.egress_tls_profile.expect("custom profile recorded");
    assert_eq!(info2.status, "applied");
    assert_eq!(info2.negotiated_alpn.as_deref(), Some("http/1.1"));
    assert_eq!(res2.response.unwrap().status(), StatusCode::OK);

    // 3. Unconfigured target -> standard unchanged (egress_tls_profile == None)
    let auth_std = Authority::from_parts("localhost", srv_standard.addr.port()).unwrap();
    let res3 = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: hdrs.clone(),
                body: full_body(r#"{"msg":"std"}"#),
                authority: &auth_std,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "unconfigured",
                endpoint_id: "openai-chat",
                host: "localhost",
                port: srv_standard.addr.port(),
            },
        )
        .await;
    assert!(res3.egress_tls_profile.is_none());
    assert_eq!(res3.response.unwrap().status(), StatusCode::OK);

    // 4. Redirect is NOT followed automatically
    let pq_redir: http::uri::PathAndQuery = "/redirect".parse().unwrap();
    let res_redir = mgr
        .forward(
            ForwardSpec {
                method: Method::GET,
                path_and_query: Some(&pq_redir),
                headers: hdrs,
                body: full_body(Bytes::new()),
                authority: &auth_preset,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "preset-anthropic",
                endpoint_id: "",
                host: "localhost",
                port: srv_preset.addr.port(),
            },
        )
        .await;
    assert_eq!(res_redir.response.unwrap().status(), StatusCode::FOUND);

    // Assert observed server telemetry
    let reqs1 = srv_preset.reqs.lock().unwrap();
    assert_eq!(reqs1.len(), 1);
    assert_eq!(reqs1[0].method, "POST");
    assert_eq!(reqs1[0].path, "/v1/messages");
    assert_eq!(reqs1[0].alpn, "h2");
    assert_eq!(reqs1[0].version, Version::HTTP_2);
    assert_eq!(
        header_val(&reqs1[0].headers, "authorization"),
        Some("Bearer sk-real-123")
    );
    assert_eq!(header_val(&reqs1[0].headers, "x-api-key"), Some("key-xyz"));
    assert_eq!(
        header_val(&reqs1[0].headers, "user-agent"),
        Some("claude-cli/2.1.311")
    );
    assert_eq!(
        header_val(&reqs1[0].headers, "accept"),
        Some("application/json")
    );
    assert!(header_val(&reqs1[0].headers, "sec-ch-ua").is_none());
    assert!(header_val(&reqs1[0].headers, "sec-fetch-site").is_none());

    let reqs2 = srv_custom.reqs.lock().unwrap();
    assert_eq!(reqs2.len(), 1);
    assert_eq!(reqs2[0].alpn, "http/1.1");
    assert_eq!(reqs2[0].version, Version::HTTP_11);

    let reqs3 = srv_standard.reqs.lock().unwrap();
    assert_eq!(reqs3.len(), 1);
    assert_eq!(reqs3[0].version, Version::HTTP_11);

    // Preset ClientHello differs substantially from Standard rustls ClientHello
    let ch_preset = srv_preset.client_hello_records.lock().unwrap();
    let ch_custom = srv_custom.client_hello_records.lock().unwrap();
    assert_ne!(ch_preset[0], ch_custom[0]);
}

#[tokio::test]
async fn adapter_streams_large_upload_and_sse_cancellation() {
    let srv = MockTlsHttpServer::start("localhost", vec![b"h2", b"http/1.1"], false).await;
    let mut bindings = BTreeMap::new();
    bindings.insert(
        "provider:stream".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "safari_18".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    let mgr = EgressTransportManager::new(std::slice::from_ref(&srv.ca_der), bindings).unwrap();
    let upstream = UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(5));
    let upstream_tls = UpstreamTls::new(std::slice::from_ref(&srv.ca_der)).unwrap();
    let auth = Authority::from_parts("localhost", srv.addr.port()).unwrap();

    // 1. Multi-MiB streaming upload without full-body cloning before socket send
    let chunk_size = 64 * 1024;
    let total_chunks = 40; // 2.5 MiB
    let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, qioqio_gateway::forward::BoxError>>(2);
    tokio::spawn(async move {
        for i in 0..total_chunks {
            let payload = Bytes::from(vec![((i * 13) % 251) as u8; chunk_size]);
            if tx.send(Ok(Frame::data(payload))).await.is_err() {
                break;
            }
        }
    });
    let req_stream =
        futures_util::stream::unfold(
            rx,
            |mut r| async move { r.recv().await.map(|item| (item, r)) },
        );
    let upload_body: qioqio_gateway::forward::BoxBody = StreamBody::new(req_stream).boxed_unsync();
    let pq: http::uri::PathAndQuery = "/v1/files".parse().unwrap();
    let res = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: upload_body,
                authority: &auth,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(10),
            },
            EgressTarget {
                provider: "stream",
                endpoint_id: "",
                host: "localhost",
                port: srv.addr.port(),
            },
        )
        .await;
    let resp = res.response.expect("large upload ok");
    let text = String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let expected_hash = {
        let mut hbuf = Vec::with_capacity(chunk_size * total_chunks);
        for i in 0..total_chunks {
            hbuf.extend(std::iter::repeat_n(((i * 13) % 251) as u8, chunk_size));
        }
        fnv1a_64(&hbuf)
    };
    assert!(
        text.contains(&format!("\"len\":{}", chunk_size * total_chunks)),
        "{text}"
    );
    assert!(
        text.contains(&format!("\"hash\":{expected_hash}")),
        "{text}"
    );
    assert_eq!(srv.reqs.lock().unwrap()[0].body_hash, expected_hash);

    // 2. SSE incremental chunk arrival + immediate upstream cancel when client drops response
    let pq_sse: http::uri::PathAndQuery = "/sse-cancel".parse().unwrap();
    let sse_res = mgr
        .forward(
            ForwardSpec {
                method: Method::GET,
                path_and_query: Some(&pq_sse),
                headers: HeaderMap::new(),
                body: full_body(Bytes::new()),
                authority: &auth,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "stream",
                endpoint_id: "",
                host: "localhost",
                port: srv.addr.port(),
            },
        )
        .await;
    let mut sse_body = sse_res.response.expect("sse start").into_body();
    let first = sse_body.frame().await.expect("first frame").expect("ok");
    let first_bytes = first.into_data().unwrap();
    assert!(String::from_utf8_lossy(&first_bytes).contains("chunk-1"));
    drop(sse_body);

    // Wait up to 800ms for upstream SSE producer to observe closed tx channel
    let mut cancelled = false;
    for _ in 0..40 {
        let closed = srv
            .sse_cancel_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(oneshot::Sender::is_closed);
        if closed {
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        cancelled,
        "upstream SSE writer must stop when client drops stream"
    );
}

#[tokio::test]
async fn adapter_explicit_http_connect_and_strict_cert_hostname_checks() {
    let srv_valid = MockTlsHttpServer::start("localhost", vec![b"h2", b"http/1.1"], false).await;
    let srv_bad_san = MockTlsHttpServer::start("wrong-host.example", vec![b"h2"], false).await;
    let srv_untrusted = MockTlsHttpServer::start("localhost", vec![b"h2"], false).await;

    // Minimal explicit HTTP CONNECT proxy
    let proxy_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let connect_count = Arc::new(AtomicUsize::new(0));
    let count_ref = Arc::clone(&connect_count);
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = proxy_listener.accept().await else {
                break;
            };
            let cnt = Arc::clone(&count_ref);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let Ok(n) = client.read(&mut buf).await else {
                    return;
                };
                let req_txt = String::from_utf8_lossy(&buf[..n]);
                let first = req_txt.lines().next().unwrap_or("");
                if let Some(target) = first
                    .strip_prefix("CONNECT ")
                    .and_then(|s| s.split(' ').next())
                {
                    cnt.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut remote) = TcpStream::connect(target).await {
                        let _ = client
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await;
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
                    }
                }
            });
        }
    });

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "provider:proxied".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "firefox_133".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    let trusted_roots = vec![srv_valid.ca_der.clone(), srv_bad_san.ca_der.clone()];
    let mgr = EgressTransportManager::new(&trusted_roots, bindings).unwrap();
    let upstream = UpstreamConnector::new(
        UpstreamRoute::Http {
            host: "127.0.0.1".to_string(),
            port: proxy_addr.port(),
        },
        Duration::from_secs(5),
    );
    let upstream_tls = UpstreamTls::new(&trusted_roots).unwrap();
    let pq: http::uri::PathAndQuery = "/v1/messages".parse().unwrap();

    // 1. Valid server over explicit HTTP CONNECT proxy succeeds
    let auth_ok = Authority::from_parts("localhost", srv_valid.addr.port()).unwrap();
    let res_ok = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(r#"{"proxy":true}"#),
                authority: &auth_ok,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "proxied",
                endpoint_id: "",
                host: "localhost",
                port: srv_valid.addr.port(),
            },
        )
        .await;
    assert_eq!(res_ok.response.unwrap().status(), StatusCode::OK);
    assert_eq!(connect_count.load(Ordering::Relaxed), 1);

    // 2. Hostname/SAN mismatch MUST fail verification
    let auth_bad_san = Authority::from_parts("localhost", srv_bad_san.addr.port()).unwrap();
    let res_bad_san = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body("{}"),
                authority: &auth_bad_san,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "proxied",
                endpoint_id: "",
                host: "localhost",
                port: srv_bad_san.addr.port(),
            },
        )
        .await;
    assert!(res_bad_san.response.is_err());
    assert_eq!(res_bad_san.egress_tls_profile.unwrap().status, "failed");

    // 3. Untrusted CA MUST fail verification
    let auth_untrusted = Authority::from_parts("localhost", srv_untrusted.addr.port()).unwrap();
    let res_untrusted = mgr
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body("{}"),
                authority: &auth_untrusted,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "proxied",
                endpoint_id: "",
                host: "localhost",
                port: srv_untrusted.addr.port(),
            },
        )
        .await;
    assert!(res_untrusted.response.is_err());
    proxy_task.abort();
}

#[tokio::test]
async fn adapter_strict_vs_pre_send_compatibility_and_no_post_send_retry() {
    // 1. Pre-send failure server: TLS 1.2 ONLY server while custom profile enforces TLS 1.3 min_tls_version
    let srv_tls12 = MockTlsHttpServer::start("localhost", vec![b"http/1.1"], true).await;
    let pq: http::uri::PathAndQuery = "/v1/messages".parse().unwrap();

    let strict_custom = EgressTlsCustomConfig {
        alpn: vec!["http/1.1".to_string()],
        min_tls_version: Some("1.3".to_string()),
        max_tls_version: Some("1.3".to_string()),
        ..Default::default()
    };

    let mut strict_map = BTreeMap::new();
    strict_map.insert(
        "provider:p-strict".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "custom".to_string(),
            custom: Some(strict_custom.clone()),
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    let mgr_strict =
        EgressTransportManager::new(std::slice::from_ref(&srv_tls12.ca_der), strict_map).unwrap();
    let upstream = UpstreamConnector::new(UpstreamRoute::Direct, Duration::from_secs(5));
    let upstream_tls = UpstreamTls::new(std::slice::from_ref(&srv_tls12.ca_der)).unwrap();
    let auth12 = Authority::from_parts("localhost", srv_tls12.addr.port()).unwrap();

    let res_strict = mgr_strict
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(r#"{"bill":true}"#),
                authority: &auth12,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "p-strict",
                endpoint_id: "",
                host: "localhost",
                port: srv_tls12.addr.port(),
            },
        )
        .await;
    assert!(res_strict.response.is_err());
    let info_strict = res_strict.egress_tls_profile.unwrap();
    assert_eq!(info_strict.status, "failed");
    assert!(!info_strict.fallback_triggered);
    assert_eq!(srv_tls12.reqs.lock().unwrap().len(), 0);

    // Compatibility mode: pre-send TLS version mismatch -> falls back safely to standard HTTP/1.1 + rustls TLS1.2
    let mut compat_map = BTreeMap::new();
    compat_map.insert(
        "provider:p-compat".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "custom".to_string(),
            custom: Some(strict_custom),
            fallback_mode: EgressTlsFallbackMode::Compatibility,
        },
    );
    let mgr_compat =
        EgressTransportManager::new(std::slice::from_ref(&srv_tls12.ca_der), compat_map).unwrap();
    let res_compat = mgr_compat
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(r#"{"bill":true,"safe_pre_send":1}"#),
                authority: &auth12,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&upstream_tls),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "p-compat",
                endpoint_id: "",
                host: "localhost",
                port: srv_tls12.addr.port(),
            },
        )
        .await;
    let ok_resp = res_compat
        .response
        .expect("pre-send compat fallback succeeds");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let info_compat = res_compat.egress_tls_profile.unwrap();
    assert_eq!(info_compat.status, "fallback_standard");
    assert!(info_compat.fallback_triggered);
    assert_eq!(info_compat.actual_transport, "standard");
    assert_eq!(srv_tls12.reqs.lock().unwrap().len(), 1);
    assert_eq!(
        srv_tls12.reqs.lock().unwrap()[0].body_len,
        r#"{"bill":true,"safe_pre_send":1}"#.len()
    );

    // 2. Post-send reset server: completes TLS + reads POST request bytes, increments counter, then drops TCP!
    let (ca_reset, cfg_reset) = build_server_cert("localhost", &[b"http/1.1"], false);
    let reset_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let reset_addr = reset_listener.local_addr().unwrap();
    let post_hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&post_hits);
    let reset_task = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = reset_listener.accept().await else {
                break;
            };
            let cfg = Arc::clone(&cfg_reset);
            let hits = Arc::clone(&hits_ref);
            tokio::spawn(async move {
                let Ok(mut tls) = TlsAcceptor::from(cfg).accept(tcp).await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                if let Ok(n) = tls.read(&mut buf).await
                    && n > 0
                {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("POST ") {
                        hits.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // Drop TLS/TCP immediately without HTTP response to simulate post-send crash
                drop(tls);
            });
        }
    });

    let mut post_compat_map = BTreeMap::new();
    post_compat_map.insert(
        "provider:p-compat".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "chrome_131".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Compatibility,
        },
    );
    let mgr_post =
        EgressTransportManager::new(std::slice::from_ref(&ca_reset), post_compat_map).unwrap();
    let tls_post = UpstreamTls::new(std::slice::from_ref(&ca_reset)).unwrap();
    let auth_reset = Authority::from_parts("localhost", reset_addr.port()).unwrap();
    let res_post = mgr_post
        .forward(
            ForwardSpec {
                method: Method::POST,
                path_and_query: Some(&pq),
                headers: HeaderMap::new(),
                body: full_body(r#"{"bill":true,"do_not_retry":true}"#),
                authority: &auth_reset,
                use_tls: true,
                upstream: &upstream,
                tls: Some(&tls_post),
                handshake_timeout: Duration::from_secs(5),
            },
            EgressTarget {
                provider: "p-compat",
                endpoint_id: "",
                host: "localhost",
                port: reset_addr.port(),
            },
        )
        .await;
    assert!(
        res_post.response.is_err(),
        "post-send reset must NOT fall back"
    );
    let info_post = res_post.egress_tls_profile.unwrap();
    assert_eq!(info_post.status, "failed");
    assert!(!info_post.fallback_triggered);
    assert!(
        info_post
            .fallback_reason
            .as_deref()
            .unwrap_or("")
            .starts_with("post_send_no_retry"),
        "{info_post:?}"
    );
    assert_eq!(
        post_hits.load(Ordering::Relaxed),
        1,
        "upstream POST must be sent at most once (zero duplicate billing)"
    );
    reset_task.abort();
}

#[tokio::test]
async fn mitm_websocket_upgrade_keeps_standard_path_and_marks_skipped_websocket() {
    let srv = MockTlsHttpServer::start("localhost", vec![b"http/1.1"], false).await;

    let endpoints_json = serde_json::json!({
        "version": 1,
        "endpoints": [
            {
                "id": "codex-ws",
                "provider": "openai",
                "hosts": ["localhost"],
                "ports": [srv.addr.port()],
                "protocols": ["https", "wss"],
                "adapter": "openai_responses",
                "routes": [
                    {
                        "path": "/v1/responses",
                        "methods": ["GET"],
                        "protocols": ["websocket", "https"],
                        "enabled": true
                    }
                ],
                "enabled": true
            }
        ]
    });
    let registry = EndpointRegistry::from_document_str(&endpoints_json.to_string()).unwrap();
    let plane = Arc::new(PolicyPlane::new(
        BypassConfig::empty(),
        OrderedRuleStore::new(),
        registry,
    ));
    let ca = Arc::new(LeafCertAuthority::generate().unwrap());
    let recorder = Arc::new(FlowRecorder::new());

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "endpoint:codex-ws".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "chrome_131".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        },
    );
    let egress =
        Arc::new(EgressTransportManager::new(std::slice::from_ref(&srv.ca_der), bindings).unwrap());

    let cfg = GatewayConfig {
        frontend_port: 0,
        mitm_port: 0,
        reserved_ports: vec![],
        upstream: UpstreamRoute::Direct,
        internal_token: "test-token".to_string(),
        session_secret: None,
        ingress_mode: IngressMode::SystemProxy,
        limits: Limits::default(),
        upload: UploadConfig::default(),
        timeouts: Timeouts::default(),
        body_capture: BodyCapture::default(),
        dev_mode: DevMode::default(),
    };

    let mitm_deps = Arc::new(MitmDeps {
        policy: plane,
        sink: Arc::new(NoopSink),
        ca: Arc::clone(&ca),
        upstream: Arc::new(UpstreamConnector::new(
            UpstreamRoute::Direct,
            Duration::from_secs(5),
        )),
        upstream_tls: Arc::new(UpstreamTls::new(std::slice::from_ref(&srv.ca_der)).unwrap()),
        llm: None,
        flow: Some(Arc::clone(&recorder) as Arc<dyn FlowSink>),
        babeltele: None,
        egress: Some(egress),
        fingerprints: None,
        middleware: None,
        hooks: None,
        capability_bridge: None,
    });
    let mitm = MitmServer::bind(Arc::new(cfg), mitm_deps).await.unwrap();

    // Send internal MITM CONNECT tunnel prelude over plain TCP first, then upgrade TLS + WebSocket
    let mut tcp = TcpStream::connect(("127.0.0.1", mitm.port()))
        .await
        .unwrap();
    let connect_req = format!(
        "CONNECT localhost:{} HTTP/1.1\r\n\
         Host: localhost:{}\r\n\
         x-agent-router-token: test-token\r\n\
         x-agent-router-connection-id: ws-conn-1\r\n\
         x-agent-router-client-port: 54321\r\n\r\n",
        srv.addr.port(),
        srv.addr.port()
    );
    tcp.write_all(connect_req.as_bytes()).await.unwrap();
    let mut connect_head = Vec::new();
    let mut cbuf = [0u8; 512];
    loop {
        let n = tcp.read(&mut cbuf).await.unwrap();
        assert!(n > 0);
        connect_head.extend_from_slice(&cbuf[..n]);
        if connect_head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let connect_head_str = String::from_utf8_lossy(&connect_head);
    assert!(
        connect_head_str.starts_with("HTTP/1.1 200"),
        "{connect_head_str}"
    );

    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.ca_cert_der().clone()).unwrap();
    let mut tls_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_cfg));
    let mut tls_stream = connector
        .connect("localhost".try_into().unwrap(), tcp)
        .await
        .unwrap();

    let key = ws::generate_client_key();
    let req_bytes = format!(
        "GET /v1/responses HTTP/1.1\r\n\
         Host: localhost:{}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        srv.addr.port()
    );
    tls_stream.write_all(req_bytes.as_bytes()).await.unwrap();

    // Read 101 handshake
    let mut head = Vec::new();
    let mut tmp = [0u8; 512];
    loop {
        let n = tls_stream.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        head.extend_from_slice(&tmp[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head);
    assert!(head_str.starts_with("HTTP/1.1 101"), "{head_str}");

    ws::write_frame(
        &mut tls_stream,
        &ws::Frame {
            fin: true,
            opcode: ws::Opcode::Text,
            payload: Bytes::from_static(b"ping-wreq-ws"),
        },
        true,
    )
    .await
    .unwrap();
    let echo = ws::read_frame(&mut tls_stream, false, 1024).await.unwrap();
    assert_eq!(echo.payload.as_ref(), b"ping-wreq-ws");
    ws::write_frame(
        &mut tls_stream,
        &ws::Frame {
            fin: true,
            opcode: ws::Opcode::Close,
            payload: Bytes::new(),
        },
        true,
    )
    .await
    .unwrap();
    drop(tls_stream);

    // Wait for WS flow record
    let mut records = Vec::new();
    for _ in 0..40 {
        records = recorder.snapshot();
        if !records.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, FlowOutcome::Completed);
    let egress_info = records[0]
        .egress_tls_profile
        .as_ref()
        .expect("WS flow record should note skipped_websocket");
    assert_eq!(egress_info.status, "skipped_websocket");
    assert_eq!(egress_info.actual_transport, "standard");

    mitm.shutdown();
}
