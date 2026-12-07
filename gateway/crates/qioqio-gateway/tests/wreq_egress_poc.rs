//! Phase A 独立 PoC：验证 wreq 0.16.4 在 QioQio workspace（macOS ARM64 + rustls/ring 共存）
//! 下的 TLS ClientHello、ALPN（h2/h1）、HTTP/2 SETTINGS、证书校验、Header 零污染、
//! 流式 SSE 与取消、direct / HTTP CONNECT 代理及禁止隐式系统代理与重定向行为。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, StatusCode, Version};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use qioqio_gateway::tls::LeafCertAuthority;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_rustls::TlsAcceptor;
use wreq::http2::{Http2Options, PseudoId, PseudoOrder, SettingId, SettingsOrder};
use wreq::tls::trust::CertStore;
use wreq::tls::{AlpnProtocol, TlsOptions, TlsVersion};
use wreq::{Client, Method, Proxy};
use wreq_util::{Emulation, Platform, Profile};

#[derive(Debug, Clone)]
struct ParsedClientHello {
    legacy_version: u16,
    ciphers: Vec<u16>,
    extensions: Vec<(u16, Vec<u8>)>,
    alpn: Vec<String>,
    sni: Option<String>,
    supported_versions: Vec<u16>,
    supported_groups: Vec<u16>,
    signature_algorithms: Vec<u16>,
}

impl ParsedClientHello {
    fn has_grease_cipher(&self) -> bool {
        self.ciphers.iter().copied().any(is_grease)
    }

    fn has_grease_extension(&self) -> bool {
        self.extensions.iter().any(|(ext, _)| is_grease(*ext))
    }

    fn non_grease_extension_ids(&self) -> Vec<u16> {
        self.extensions
            .iter()
            .map(|(ext, _)| *ext)
            .filter(|ext| !is_grease(*ext))
            .collect()
    }
}

fn is_grease(val: u16) -> bool {
    let [hi, lo] = val.to_be_bytes();
    hi == lo && (hi & 0x0f) == 0x0a
}

fn read_u8(slice: &mut &[u8]) -> Option<u8> {
    let (&b, rest) = slice.split_first()?;
    *slice = rest;
    Some(b)
}

fn read_u16(slice: &mut &[u8]) -> Option<u16> {
    let (bytes, rest) = slice.split_first_chunk::<2>()?;
    *slice = rest;
    Some(u16::from_be_bytes(*bytes))
}

fn read_u24(slice: &mut &[u8]) -> Option<usize> {
    let (&[a, b, c], rest) = slice.split_first_chunk::<3>()?;
    *slice = rest;
    Some(u32::from_be_bytes([0, a, b, c]) as usize)
}

fn read_bytes<'a>(slice: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, tail) = slice.split_at_checked(len)?;
    *slice = tail;
    Some(head)
}

fn read_vec<'a>(slice: &mut &'a [u8], len_bytes: usize) -> Option<&'a [u8]> {
    let len = match len_bytes {
        1 => usize::from(read_u8(slice)?),
        2 => usize::from(read_u16(slice)?),
        _ => return None,
    };
    read_bytes(slice, len)
}

fn parse_client_hello_record(buf: &[u8]) -> Option<ParsedClientHello> {
    let mut handshake_payload = Vec::new();
    let mut cursor = buf;
    while cursor.len() >= 5 {
        let content_type = read_u8(&mut cursor)?;
        let _record_ver = read_u16(&mut cursor)?;
        let rec_len = usize::from(read_u16(&mut cursor)?);
        if content_type != 0x16 {
            return None;
        }
        let rec_bytes = read_bytes(&mut cursor, rec_len)?;
        handshake_payload.extend_from_slice(rec_bytes);
        if handshake_payload.len() >= 4 {
            let msg_len = u32::from_be_bytes([
                0,
                handshake_payload[1],
                handshake_payload[2],
                handshake_payload[3],
            ]) as usize;
            if handshake_payload.len() >= 4 + msg_len {
                break;
            }
        }
    }
    let mut msg = handshake_payload.as_slice();
    if read_u8(&mut msg)? != 0x01 {
        return None;
    }
    let msg_len = read_u24(&mut msg)?;
    let mut body = read_bytes(&mut msg, msg_len)?;

    let legacy_version = read_u16(&mut body)?;
    let _random = read_bytes(&mut body, 32)?;
    let _session_id = read_vec(&mut body, 1)?;
    let cipher_bytes = read_vec(&mut body, 2)?;
    if cipher_bytes.len() % 2 != 0 {
        return None;
    }
    let ciphers: Vec<u16> = cipher_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    let _compression = read_vec(&mut body, 1)?;

    let mut extensions = Vec::new();
    let mut alpn = Vec::new();
    let mut sni = None;
    let mut supported_versions = Vec::new();
    let mut supported_groups = Vec::new();
    let mut signature_algorithms = Vec::new();

    if !body.is_empty() {
        let mut ext_slice = read_vec(&mut body, 2)?;
        while !ext_slice.is_empty() {
            let ext_type = read_u16(&mut ext_slice)?;
            let payload = read_vec(&mut ext_slice, 2)?;
            match ext_type {
                0x0000 => {
                    let mut p = payload;
                    if let Some(mut list) = read_vec(&mut p, 2) {
                        while !list.is_empty() {
                            if let (Some(kind), Some(name)) =
                                (read_u8(&mut list), read_vec(&mut list, 2))
                                && kind == 0
                            {
                                sni = Some(String::from_utf8_lossy(name).into_owned());
                            }
                        }
                    }
                }
                0x0010 => {
                    let mut p = payload;
                    if let Some(mut list) = read_vec(&mut p, 2) {
                        while !list.is_empty() {
                            if let Some(proto) = read_vec(&mut list, 1) {
                                alpn.push(String::from_utf8_lossy(proto).into_owned());
                            }
                        }
                    }
                }
                0x002b => {
                    let mut p = payload;
                    if let Some(list) = read_vec(&mut p, 1) {
                        for c in list.as_chunks::<2>().0 {
                            supported_versions.push(u16::from_be_bytes(*c));
                        }
                    }
                }
                0x000a => {
                    let mut p = payload;
                    if let Some(list) = read_vec(&mut p, 2) {
                        for c in list.as_chunks::<2>().0 {
                            supported_groups.push(u16::from_be_bytes(*c));
                        }
                    }
                }
                0x000d => {
                    let mut p = payload;
                    if let Some(list) = read_vec(&mut p, 2) {
                        for c in list.as_chunks::<2>().0 {
                            signature_algorithms.push(u16::from_be_bytes(*c));
                        }
                    }
                }
                _ => {}
            }
            extensions.push((ext_type, payload.to_vec()));
        }
    }

    Some(ParsedClientHello {
        legacy_version,
        ciphers,
        extensions,
        alpn,
        sni,
        supported_versions,
        supported_groups,
        signature_algorithms,
    })
}

fn parse_h2_initial_settings(buf: &[u8]) -> Option<Vec<(u16, u32)>> {
    const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    let rest = buf.strip_prefix(PREFACE)?;
    if rest.len() < 9 {
        return None;
    }
    let len = u32::from_be_bytes([0, rest[0], rest[1], rest[2]]) as usize;
    let frame_type = rest[3];
    let frame_flags = rest[4];
    if frame_type != 0x04 || (frame_flags & 0x01) != 0 {
        return None;
    }
    let payload = rest.get(9..9 + len)?;
    if payload.len() % 6 != 0 {
        return None;
    }
    let mut settings = Vec::with_capacity(payload.len() / 6);
    for chunk in payload.as_chunks::<6>().0 {
        let id = u16::from_be_bytes([chunk[0], chunk[1]]);
        let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
        settings.push((id, val));
    }
    Some(settings)
}

struct TapStream<S> {
    inner: S,
    captured: Arc<Mutex<Vec<u8>>>,
    max_capture: usize,
}

impl<S> TapStream<S> {
    fn new(inner: S, max_capture: usize) -> (Self, Arc<Mutex<Vec<u8>>>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                inner,
                captured: Arc::clone(&captured),
                max_capture,
            },
            captured,
        )
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for TapStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let res = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            let new_bytes = &buf.filled()[before..];
            if !new_bytes.is_empty()
                && let Ok(mut guard) = this.captured.lock()
                && guard.len() < this.max_capture
            {
                let remain = this.max_capture - guard.len();
                let take = remain.min(new_bytes.len());
                guard.extend_from_slice(&new_bytes[..take]);
            }
        }
        res
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for TapStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[derive(Debug, Clone)]
struct ObservedConnection {
    client_hello: ParsedClientHello,
    negotiated_alpn: String,
    h2_settings: Option<Vec<(u16, u32)>>,
}

#[derive(Debug, Clone)]
struct ObservedRequest {
    method: String,
    path: String,
    version: Version,
    headers: Vec<(String, String)>,
    body: Bytes,
}

type PocBoxBody = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;

fn boxed_full(data: impl Into<Bytes>) -> PocBoxBody {
    Full::new(data.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

type SseGate = (oneshot::Sender<()>, oneshot::Receiver<()>);

struct PocServer {
    addr: SocketAddr,
    ca_der: CertificateDer<'static>,
    connections: Arc<Mutex<Vec<ObservedConnection>>>,
    requests: Arc<Mutex<Vec<ObservedRequest>>>,
    sse_gates: Arc<Mutex<VecDeque<SseGate>>>,
    sse_cancel_signal: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PocServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn fixed_san_server_config(
    alpn_protocols: &[&[u8]],
    san_host: &str,
) -> (CertificateDer<'static>, Arc<rustls::ServerConfig>) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_params = LeafCertAuthority::new_ca_params().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf_params = rcgen::CertificateParams::new(vec![san_host.to_string()]).unwrap();
    leaf_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, san_host);
    leaf_params.is_ca = rcgen::IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let mut cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone(), ca_cert.der().clone()], key)
        .unwrap();
    cfg.alpn_protocols = alpn_protocols.iter().map(|p| p.to_vec()).collect();
    (ca_cert.der().clone(), Arc::new(cfg))
}

impl PocServer {
    async fn start(alpn_protocols: Vec<&[u8]>, fixed_san_host: Option<&str>) -> Self {
        let (ca_der, server_cfg) = if let Some(san) = fixed_san_host {
            fixed_san_server_config(&alpn_protocols, san)
        } else {
            let ca = Arc::new(LeafCertAuthority::generate().expect("generate test CA"));
            let mut server_cfg = (*Arc::clone(&ca).server_config().expect("server config")).clone();
            server_cfg.alpn_protocols = alpn_protocols.into_iter().map(<[u8]>::to_vec).collect();
            (ca.ca_cert_der().clone(), Arc::new(server_cfg))
        };

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind poc server");
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sse_gates: Arc<Mutex<VecDeque<SseGate>>> = Arc::new(Mutex::new(VecDeque::new()));
        let sse_cancel_signal = Arc::new(Mutex::new(None));

        let conns_ref = Arc::clone(&connections);
        let reqs_ref = Arc::clone(&requests);
        let gates_ref = Arc::clone(&sse_gates);
        let cancel_ref = Arc::clone(&sse_cancel_signal);

        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let cfg = Arc::clone(&server_cfg);
                let conns = Arc::clone(&conns_ref);
                let reqs = Arc::clone(&reqs_ref);
                let gates = Arc::clone(&gates_ref);
                let cancel_slot = Arc::clone(&cancel_ref);

                tokio::spawn(async move {
                    let (tapped_tcp, hello_bytes) = TapStream::new(sock, 16 * 1024);
                    let acceptor = TlsAcceptor::from(cfg);
                    let Ok(tls_stream) = acceptor.accept(tapped_tcp).await else {
                        return;
                    };
                    let alpn = tls_stream
                        .get_ref()
                        .1
                        .alpn_protocol()
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .unwrap_or_default();
                    let raw_hello = hello_bytes.lock().unwrap().clone();
                    let parsed_hello = parse_client_hello_record(&raw_hello);

                    let (tapped_app, app_bytes) = TapStream::new(tls_stream, 2048);
                    let service = PocHttpService {
                        requests: Arc::clone(&reqs),
                        sse_gates: Arc::clone(&gates),
                        sse_cancel_signal: Arc::clone(&cancel_slot),
                    };

                    if alpn == "h2" {
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(tapped_app), service)
                            .await;
                    } else {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(tapped_app), service)
                            .await;
                    }

                    if let Some(client_hello) = parsed_hello {
                        let raw_app = app_bytes.lock().unwrap().clone();
                        let h2_settings = if alpn == "h2" {
                            parse_h2_initial_settings(&raw_app)
                        } else {
                            None
                        };
                        conns.lock().unwrap().push(ObservedConnection {
                            client_hello,
                            negotiated_alpn: alpn,
                            h2_settings,
                        });
                    }
                });
            }
        });

        Self {
            addr,
            ca_der,
            connections,
            requests,
            sse_gates,
            sse_cancel_signal,
            task,
        }
    }

    fn cert_store(&self) -> CertStore {
        CertStore::from_der_certs([self.ca_der.as_ref()]).expect("cert store")
    }
}

#[derive(Clone)]
struct PocHttpService {
    requests: Arc<Mutex<Vec<ObservedRequest>>>,
    sse_gates: Arc<Mutex<VecDeque<SseGate>>>,
    sse_cancel_signal: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl Service<http::Request<hyper::body::Incoming>> for PocHttpService {
    type Response = http::Response<PocBoxBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: http::Request<hyper::body::Incoming>) -> Self::Future {
        let requests = Arc::clone(&self.requests);
        let sse_gates = Arc::clone(&self.sse_gates);
        let sse_cancel_signal = Arc::clone(&self.sse_cancel_signal);

        Box::pin(async move {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            let version = req.version();
            let headers = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                .collect();
            let body = req
                .into_body()
                .collect()
                .await
                .map(http_body_util::Collected::to_bytes)
                .unwrap_or_default();

            requests.lock().unwrap().push(ObservedRequest {
                method,
                path: path.clone(),
                version,
                headers,
                body: body.clone(),
            });

            if path == "/redirect" {
                return Ok(http::Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "/redirected-target")
                    .body(boxed_full("redirect"))
                    .unwrap());
            }

            if path == "/redirected-target" {
                return Ok(http::Response::builder()
                    .status(StatusCode::OK)
                    .body(boxed_full("should-not-hit"))
                    .unwrap());
            }

            if path == "/sse-gated" {
                let gate = sse_gates.lock().unwrap().pop_front();
                let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, std::io::Error>>(4);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: chunk-1\n\n"))))
                        .await;
                    if let Some((chunk1_sent_tx, release_chunk2_rx)) = gate {
                        let _ = chunk1_sent_tx.send(());
                        let _ = release_chunk2_rx.await;
                    }
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: chunk-2\n\n"))))
                        .await;
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: [DONE]\n\n"))))
                        .await;
                });
                let stream = tokio_stream_from_mpsc(rx);
                return Ok(http::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(StreamBody::new(stream).boxed_unsync())
                    .unwrap());
            }

            if path == "/sse-cancel" {
                let cancel_tx = sse_cancel_signal.lock().unwrap().take();
                let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, std::io::Error>>(2);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: first\n\n"))))
                        .await;
                    // Wait until client drops the response stream -> tx.closed() resolves cleanly.
                    tokio::select! {
                        _ = tx.closed() => {
                            if let Some(done) = cancel_tx {
                                let _ = done.send(());
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                });
                let stream = tokio_stream_from_mpsc(rx);
                return Ok(http::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(StreamBody::new(stream).boxed_unsync())
                    .unwrap());
            }

            Ok(http::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(boxed_full(format!(
                    r#"{{"ok":true,"echo_len":{}}}"#,
                    body.len()
                )))
                .unwrap())
        })
    }
}

fn tokio_stream_from_mpsc(
    mut rx: mpsc::Receiver<Result<Frame<Bytes>, std::io::Error>>,
) -> impl futures_util::Stream<Item = Result<Frame<Bytes>, std::io::Error>> + Send + 'static {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

fn strip_browser_headers_emulation(profile: Profile) -> wreq::Emulation {
    let emu = Emulation::builder()
        .profile(profile)
        .platform(Platform::MacOS)
        .http2(true)
        .headers(false)
        .build();
    let raw = wreq::IntoEmulation::into_emulation(emu);
    assert!(
        raw.headers.is_empty(),
        "headers(false) must not inject browser HTTP headers"
    );
    let mut builder = wreq::Emulation::builder();
    if let Some(tls) = raw.tls_options {
        builder = builder.tls_options(tls);
    }
    if let Some(h1) = raw.http1_options {
        builder = builder.http1_options(h1);
    }
    if let Some(h2) = raw.http2_options {
        builder = builder.http2_options(h2);
    }
    builder.build("poc-stripped-browser".into())
}

fn custom_qioqio_emulation() -> wreq::Emulation {
    let tls = TlsOptions::builder()
        .alpn_protocols([AlpnProtocol::HTTP2, AlpnProtocol::HTTP1])
        .min_tls_version(TlsVersion::TLS_1_2)
        .max_tls_version(TlsVersion::TLS_1_3)
        .grease_enabled(false)
        .permute_extensions(false)
        .curves_list("X25519:P-256")
        .cipher_list("TLS_AES_256_GCM_SHA384:TLS_AES_128_GCM_SHA256:TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384")
        .preserve_tls13_cipher_list(true)
        .sigalgs_list("ecdsa_secp256r1_sha256:rsa_pss_rsae_sha256")
        .build();

    let h2 = Http2Options::builder()
        .header_table_size(16_384)
        .enable_push(false)
        .max_concurrent_streams(128)
        .initial_window_size(1_048_576)
        .initial_connection_window_size(2_097_152)
        .headers_pseudo_order(
            PseudoOrder::builder()
                .extend([
                    PseudoId::Method,
                    PseudoId::Path,
                    PseudoId::Scheme,
                    PseudoId::Authority,
                ])
                .build(),
        )
        .settings_order(
            SettingsOrder::builder()
                .extend([
                    SettingId::HeaderTableSize,
                    SettingId::EnablePush,
                    SettingId::MaxConcurrentStreams,
                    SettingId::InitialWindowSize,
                ])
                .build(),
        )
        .build();

    wreq::Emulation::builder()
        .tls_options(tls)
        .http2_options(h2)
        .build("poc-custom".into())
}

#[tokio::test]
async fn poc_preset_vs_custom_tls_h2_settings_and_header_purity() {
    let server = PocServer::start(vec![b"h2", b"http/1.1"], None).await;

    let browser_client = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(server.cert_store())
        .no_proxy()
        .redirect(wreq::redirect::Policy::none())
        .referer(false)
        .retry(wreq::retry::Policy::never())
        .pool_max_idle_per_host(0)
        .build()
        .expect("build browser tls client");

    let custom_client = Client::builder()
        .emulation(custom_qioqio_emulation())
        .tls_cert_store(server.cert_store())
        .no_proxy()
        .redirect(wreq::redirect::Policy::none())
        .referer(false)
        .retry(wreq::retry::Policy::never())
        .pool_max_idle_per_host(0)
        .build()
        .expect("build custom tls client");

    let url = format!("https://localhost:{}/v1/messages", server.addr.port());
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer sk-ant-test-123".parse().unwrap());
    headers.insert("x-api-key", "api-key-xyz".parse().unwrap());
    headers.insert("anthropic-version", "2023-06-01".parse().unwrap());
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert("accept-encoding", "gzip".parse().unwrap());
    headers.insert("user-agent", "claude-cli/2.1.311".parse().unwrap());

    let resp_a = browser_client
        .request(Method::POST, &url)
        .headers(headers.clone())
        .body(r#"{"model":"claude","stream":false}"#)
        .send()
        .await
        .expect("browser client request");
    assert_eq!(resp_a.status(), StatusCode::OK);
    assert_eq!(resp_a.version(), Version::HTTP_2);
    let body_a = resp_a.text().await.unwrap();
    assert!(body_a.contains("\"ok\":true"), "{body_a}");

    let resp_b = custom_client
        .request(Method::POST, &url)
        .headers(headers)
        .body(r#"{"model":"claude","stream":false}"#)
        .send()
        .await
        .expect("custom client request");
    assert_eq!(resp_b.status(), StatusCode::OK);
    assert_eq!(resp_b.version(), Version::HTTP_2);
    let _ = resp_b.bytes().await.unwrap();

    drop(browser_client);
    drop(custom_client);

    // Wait deterministically for both HTTP/2 connections to flush teardown stats.
    for _ in 0..40 {
        if server.connections.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let conns = server.connections.lock().unwrap().clone();
    assert_eq!(conns.len(), 2, "expected 2 fresh TLS+H2 connections");
    assert_eq!(conns[0].negotiated_alpn, "h2");
    assert_eq!(conns[1].negotiated_alpn, "h2");

    // 真实 ClientHello 字段对照（不止 JA4 Hash）：
    assert!(conns[0].client_hello.has_grease_cipher());
    assert!(conns[0].client_hello.has_grease_extension());
    assert!(!conns[1].client_hello.has_grease_cipher());
    assert!(!conns[1].client_hello.has_grease_extension());
    assert_eq!(conns[0].client_hello.legacy_version, 0x0303);
    assert_eq!(conns[1].client_hello.legacy_version, 0x0303);
    assert_eq!(conns[0].client_hello.sni.as_deref(), Some("localhost"));
    assert_eq!(conns[0].client_hello.alpn, vec!["h2", "http/1.1"]);
    assert_eq!(conns[1].client_hello.alpn, vec!["h2", "http/1.1"]);
    assert_ne!(
        conns[0].client_hello.ciphers, conns[1].client_hello.ciphers,
        "cipher suites must differ between Chrome136 and custom profile"
    );
    assert_ne!(
        conns[0].client_hello.non_grease_extension_ids(),
        conns[1].client_hello.non_grease_extension_ids(),
        "extension list must differ between Chrome136 and custom profile"
    );
    assert_eq!(
        conns[1].client_hello.supported_versions,
        vec![0x0304, 0x0303]
    );
    assert_eq!(
        conns[1].client_hello.supported_groups,
        vec![0x001d, 0x0017],
        "custom curves X25519:P-256 expected"
    );
    assert_eq!(
        conns[1].client_hello.signature_algorithms,
        vec![0x0403, 0x0804],
        "custom sigalgs ecdsa_secp256r1_sha256:rsa_pss_rsae_sha256 expected"
    );
    assert_ne!(
        conns[0].client_hello.supported_groups,
        conns[1].client_hello.supported_groups
    );
    assert_ne!(
        conns[0].client_hello.signature_algorithms,
        conns[1].client_hello.signature_algorithms
    );

    // 真实 HTTP/2 SETTINGS 帧对比：
    let h2_a = conns[0]
        .h2_settings
        .as_ref()
        .expect("Chrome136 H2 SETTINGS captured");
    let h2_b = conns[1]
        .h2_settings
        .as_ref()
        .expect("Custom H2 SETTINGS captured");
    assert_ne!(h2_a, h2_b, "H2 SETTINGS must reflect configured profile");
    assert!(
        h2_a.contains(&(4, 6_291_456)),
        "Chrome136 initial window size expected: {h2_a:?}"
    );
    assert!(
        h2_b.contains(&(1, 16_384)) && h2_b.contains(&(3, 128)) && h2_b.contains(&(4, 1_048_576)),
        "Custom H2 SETTINGS mismatch: {h2_b:?}"
    );

    // Header 零污染断言：
    let reqs = server.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    for req in reqs {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/messages");
        assert_eq!(
            req.body.as_ref(),
            br#"{"model":"claude","stream":false}"#.as_slice()
        );
        assert_eq!(req.version, Version::HTTP_2);
        let map: std::collections::HashMap<String, String> = req.headers.into_iter().collect();
        assert_eq!(
            map.get("authorization").map(String::as_str),
            Some("Bearer sk-ant-test-123")
        );
        assert_eq!(
            map.get("x-api-key").map(String::as_str),
            Some("api-key-xyz")
        );
        assert_eq!(
            map.get("anthropic-version").map(String::as_str),
            Some("2023-06-01")
        );
        assert_eq!(
            map.get("content-type").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(map.get("accept-encoding").map(String::as_str), Some("gzip"));
        assert_eq!(
            map.get("user-agent").map(String::as_str),
            Some("claude-cli/2.1.311")
        );
        assert!(!map.contains_key("sec-ch-ua"), "leaked browser sec-ch-ua");
        assert!(
            !map.contains_key("sec-fetch-site"),
            "leaked browser sec-fetch-site"
        );
        assert!(
            !map.contains_key("accept-language"),
            "leaked browser accept-language"
        );
    }
}

#[tokio::test]
async fn poc_http1_fallback_and_cert_hostname_verification() {
    let h1_server = PocServer::start(vec![b"http/1.1"], None).await;

    // 1) ALPN 仅 http/1.1 时自动回退到 HTTP/1.1。
    let client = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(h1_server.cert_store())
        .no_proxy()
        .redirect(wreq::redirect::Policy::none())
        .retry(wreq::retry::Policy::never())
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();

    let url = format!("https://localhost:{}/v1/messages", h1_server.addr.port());
    let resp = client.post(&url).body("hello").send().await.unwrap();
    assert_eq!(resp.version(), Version::HTTP_11);
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await.unwrap();
    drop(client);

    for _ in 0..40 {
        if !h1_server.connections.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let conns = h1_server.connections.lock().unwrap().clone();
    assert_eq!(conns[0].negotiated_alpn, "http/1.1");

    // 2) 未受信任 CA 必须拒绝握手。
    let other_ca = LeafCertAuthority::generate().unwrap();
    let other_store = CertStore::from_der_certs([other_ca.ca_cert_der().as_ref()]).unwrap();
    let strict_untrusted = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(other_store)
        .no_proxy()
        .retry(wreq::retry::Policy::never())
        .build()
        .unwrap();
    assert!(
        strict_untrusted.get(&url).send().await.is_err(),
        "untrusted CA must fail certificate verification"
    );

    // 3) Hostname SAN 不匹配（证书签给 wrong.example.test，请求 https://localhost）必须拒绝。
    let bad_san_server = PocServer::start(vec![b"h2"], Some("wrong.example.test")).await;
    let client_bad_san = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(bad_san_server.cert_store())
        .no_proxy()
        .retry(wreq::retry::Policy::never())
        .build()
        .unwrap();
    let wrong_host_url = format!("https://localhost:{}/test", bad_san_server.addr.port());
    assert!(
        client_bad_san.get(&wrong_host_url).send().await.is_err(),
        "SAN hostname mismatch must fail verification"
    );
}

#[tokio::test]
async fn poc_sse_incremental_chunks_and_client_cancel() {
    let server = PocServer::start(vec![b"h2", b"http/1.1"], None).await;
    let (chunk1_sent_tx, chunk1_sent_rx) = oneshot::channel();
    let (release_chunk2_tx, release_chunk2_rx) = oneshot::channel();
    server
        .sse_gates
        .lock()
        .unwrap()
        .push_back((chunk1_sent_tx, release_chunk2_rx));

    let client = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(server.cert_store())
        .no_proxy()
        .redirect(wreq::redirect::Policy::none())
        .retry(wreq::retry::Policy::never())
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();

    // Case 1: chunk 1 必须在 chunk 2 释放前就已经到达客户端（无全流缓冲）。
    let url = format!("https://localhost:{}/sse-gated", server.addr.port());
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut stream = resp.bytes_stream();

    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("chunk 1 must arrive promptly without waiting for stream end")
        .expect("stream item")
        .expect("valid bytes");
    assert_eq!(first, Bytes::from_static(b"data: chunk-1\n\n"));
    let _ = chunk1_sent_rx.await;

    // 释放 chunk 2 与 [DONE]。
    let _ = release_chunk2_tx.send(());
    let mut rest = Vec::new();
    while let Some(item) = stream.next().await {
        rest.extend_from_slice(&item.unwrap());
    }
    assert_eq!(rest, b"data: chunk-2\n\ndata: [DONE]\n\n");

    // Case 2: 客户端消费首个分块后 drop response stream，上游应在短时间内感知取消。
    let (cancel_tx, cancel_rx) = oneshot::channel();
    *server.sse_cancel_signal.lock().unwrap() = Some(cancel_tx);
    let cancel_url = format!("https://localhost:{}/sse-cancel", server.addr.port());
    let resp2 = client.get(&cancel_url).send().await.unwrap();
    let mut stream2 = resp2.bytes_stream();
    let first2 = tokio::time::timeout(Duration::from_secs(2), stream2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first2, Bytes::from_static(b"data: first\n\n"));
    drop(stream2);

    tokio::time::timeout(Duration::from_secs(2), cancel_rx)
        .await
        .expect("upstream SSE writer must observe client cancellation")
        .unwrap();
}

#[tokio::test]
async fn poc_explicit_http_connect_and_no_redirect() {
    let origin = PocServer::start(vec![b"h2", b"http/1.1"], None).await;

    // 启动最小本地 HTTP CONNECT 代理。
    let proxy_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let connect_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let lines_ref = Arc::clone(&connect_lines);

    let proxy_task = tokio::spawn(async move {
        let Ok((mut client_sock, _)) = proxy_listener.accept().await else {
            return;
        };
        let mut head = Vec::new();
        let mut tmp = [0u8; 512];
        loop {
            let n = client_sock.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            head.extend_from_slice(&tmp[..n]);
            if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let first_line = String::from_utf8_lossy(&head[..pos])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let target = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                lines_ref.lock().unwrap().push(first_line);
                let mut upstream_sock = TcpStream::connect(&target).await.unwrap();
                client_sock
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
                if pos + 4 < head.len() {
                    upstream_sock.write_all(&head[pos + 4..]).await.unwrap();
                }
                let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream_sock).await;
                return;
            }
        }
    });

    let proxy = Proxy::all(format!("http://{proxy_addr}")).unwrap();
    let proxied_client = Client::builder()
        .emulation(strip_browser_headers_emulation(Profile::Chrome136))
        .tls_cert_store(origin.cert_store())
        .proxy(proxy)
        .redirect(wreq::redirect::Policy::none())
        .referer(false)
        .retry(wreq::retry::Policy::never())
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();

    let url = format!("https://localhost:{}/redirect", origin.addr.port());
    let resp = proxied_client.get(&url).send().await.unwrap();
    // 禁止自动跟随 302。
    assert_eq!(resp.status(), StatusCode::FOUND);
    let _ = resp.bytes().await.unwrap();

    proxy_task.abort();
    let lines = connect_lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with(&format!("CONNECT localhost:{} ", origin.addr.port())),
        "expected CONNECT tunnel to origin: {:?}",
        lines
    );
    let reqs = origin.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "redirect target must never be requested");
}
