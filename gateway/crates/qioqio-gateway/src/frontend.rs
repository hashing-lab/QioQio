//! Frontend：系统代理入口（默认 127.0.0.1:18080，端口从配置读取）。
//!
//! archive `router/frontend.py` 语义迁移：
//! - absolute-form HTTP/1.1 代理（origin-form 会被显式 400，防误用）；
//! - HTTPS CONNECT：pre-TLS 经 [`PolicyPlane`] 判定 —— gateway 决策 →
//!   携内部 token 链到内部 MITM（MITM 不可达 → 502 fail-closed）；
//!   bypass/passthrough → raw tunnel（直连或经显式上游 CONNECT）；
//! - 防代理环：loopback 目标命中任何 QioQio 服务端口 → 403 + 事件；
//! - 会话凭据（Console Launch）错误 → 407；
//! - 双向 relay 背压/半关闭 + 字节计数（`connection.closed` 事件）。

use base64::Engine as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use qioqio_contract::ports::BIND_HOST;
use qioqio_policy::AppIdentity;
use serde_json::json;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    time::timeout,
};

use crate::{
    authority::Authority,
    body::{LimitBody, is_body_limit_error},
    config::GatewayConfig,
    error::{GatewayError, Result},
    events::{EventSink, new_connection_id},
    fingerprint::{ClientHelloTapStream, ConnectionFingerprintStore, record_plain_http_not_tls},
    flow::{FlowKind, FlowOutcome, FlowRecord, FlowSink},
    forward::{BoxBody, ForwardError, box_incoming_limited, forward_request},
    headers::{sanitize_request_headers, sanitize_response_headers},
    identity::IdentityResolver,
    policy::{MitmAppPayload, PolicyPlane},
    relay::relay_bidirectional,
    upstream::{UpstreamConnector, read_http_head},
    ws,
};

const MAX_UPGRADE_HEAD_BYTES: usize = 16 * 1024;

const SUPPORTED_METHODS: &[Method] = &[
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

/// Frontend 依赖（daemon 装配；测试注入 fake）。
pub struct FrontendDeps {
    pub policy: Arc<PolicyPlane>,
    pub sink: Arc<dyn EventSink>,
    pub resolver: Arc<dyn IdentityResolver>,
    /// metadata-only Flow 记录出口（pre-TLS raw CONNECT 隧道落 `tunnel` 行；
    /// 与 MITM 共用同一 [`FlowSink`]）。None = 不采集。
    pub flow: Option<Arc<dyn FlowSink>>,
    /// 入站 ClientHello 被动指纹存储（None = 不采集）。
    pub fingerprints: Option<Arc<ConnectionFingerprintStore>>,
}

/// 已绑定的 Frontend 监听。
pub struct FrontendHandle {
    local_addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl FrontendHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    /// 停止 accept 循环并终止在途连接任务（daemon 停机路径负责恢复代理后再调）。
    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub struct FrontendServer;

impl FrontendServer {
    /// 校验配置并绑定监听。
    ///
    /// # Errors
    /// 配置校验失败（返回全部 [`PortViolation`]）或 bind 失败。
    pub async fn bind(
        config: Arc<GatewayConfig>,
        deps: Arc<FrontendDeps>,
    ) -> Result<FrontendHandle> {
        let upstream = Arc::new(
            UpstreamConnector::new(config.upstream.clone(), config.timeouts.upstream_connect)
                .with_connect_retries(config.limits.upstream_connect_retries),
        );
        Self::bind_with_upstream(config, deps, upstream).await
    }

    /// 校验配置并复用显式构造的 [`UpstreamConnector`]（含上游 Epoch 快照）绑定监听。
    ///
    /// # Errors
    /// 配置校验失败（返回全部 [`PortViolation`]）或 bind 失败。
    pub async fn bind_with_upstream(
        config: Arc<GatewayConfig>,
        deps: Arc<FrontendDeps>,
        upstream: Arc<UpstreamConnector>,
    ) -> Result<FrontendHandle> {
        if let Err(violations) = config.validate() {
            return Err(GatewayError::Config(violations));
        }
        let listener = TcpListener::bind((BIND_HOST, config.frontend_port)).await?;
        let local_addr = listener.local_addr()?;
        // 端口 0（临时端口，测试用）时把实际解析出的端口写回服务配置，
        // 防代理环判定必须看到真实监听端口。
        let mut service_config = (*config).clone();
        service_config.frontend_port = local_addr.port();
        let service_config = Arc::new(service_config);
        let sink = Arc::clone(&deps.sink);
        sink.emit(
            "ready",
            json!({
                "role": "frontend",
                "listen": local_addr.to_string(),
                "mitm_port": config.mitm_port,
                "upstream": config.upstream.display(),
                "token_configured": !config.internal_token.is_empty(),
            }),
        );
        let request_semaphore = (service_config.limits.max_concurrent_requests > 0).then(|| {
            Arc::new(tokio::sync::Semaphore::new(
                service_config.limits.max_concurrent_requests,
            ))
        });
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept().await else {
                    break;
                };
                if !is_loopback_ip(peer.ip()) {
                    // 只服务 loopback 客户端（archive：非 127./::1 → 403）。
                    let _ =
                        send_plain_error(stream, StatusCode::FORBIDDEN, "loopback clients only")
                            .await;
                    continue;
                }
                let service = FrontendService {
                    config: Arc::clone(&service_config),
                    deps: Arc::clone(&deps),
                    upstream: Arc::clone(&upstream),
                    peer_port: peer.port(),
                    connection_id: new_connection_id(),
                    cached_identity: Arc::new(std::sync::OnceLock::new()),
                    request_semaphore: request_semaphore.clone(),
                };
                tokio::spawn(async move {
                    serve_connection(stream, service).await;
                });
            }
        });
        Ok(FrontendHandle { local_addr, task })
    }
}

async fn serve_connection(stream: TcpStream, service: FrontendService) {
    let connection_id = service.connection_id.clone();
    let sink = Arc::clone(&service.deps.sink);
    let head_timeout = service.config.timeouts.head;
    sink.emit(
        "connection.open",
        json!({"connection_id": connection_id, "peer_port": service.peer_port, "role": "frontend"}),
    );
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(hyper_util::rt::TokioTimer::new());
    builder.header_read_timeout(Some(head_timeout));
    let reason = match builder
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await
    {
        Ok(()) => "done",
        Err(err) if err.is_parse() => "malformed_request",
        Err(_) => "closed",
    };
    sink.emit(
        "connection.closed",
        json!({"connection_id": connection_id, "reason": reason}),
    );
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    ip.is_loopback()
}

pub(crate) async fn send_plain_error(
    mut stream: TcpStream,
    status: StatusCode,
    message: &str,
) -> std::io::Result<()> {
    let body = format!("qioqio-gateway: {message}\n");
    let head = format!(
        "HTTP/1.1 {status} Error\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

struct FrontendService {
    config: Arc<GatewayConfig>,
    deps: Arc<FrontendDeps>,
    upstream: Arc<UpstreamConnector>,
    peer_port: u16,
    connection_id: String,
    cached_identity: Arc<std::sync::OnceLock<AppIdentity>>,
    request_semaphore: Option<Arc<tokio::sync::Semaphore>>,
}

fn text_response(status: StatusCode, message: &str, close: bool) -> http::Response<BoxBody> {
    let mut builder = http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8");
    if close {
        builder = builder.header(http::header::CONNECTION, "close");
    }
    builder
        .body(crate::forward::full_body(format!(
            "qioqio-gateway: {message}\n"
        )))
        .unwrap_or_else(|_| {
            http::Response::builder()
                .status(status)
                .body(crate::forward::full_body(Bytes::new()))
                .expect("static response builds")
        })
}

impl FrontendService {
    /// 每条 TCP 连接最多执行一次端口进程归因，Keep-Alive 后续请求直接复用。
    fn resolve_identity(&self) -> AppIdentity {
        self.cached_identity
            .get_or_init(|| self.deps.resolver.identify(self.peer_port))
            .clone()
    }

    async fn acquire_concurrency_permit(
        &self,
    ) -> std::result::Result<Option<tokio::sync::SemaphorePermit<'_>>, ()> {
        let Some(sem) = &self.request_semaphore else {
            return Ok(None);
        };
        sem.acquire().await.map(Some).map_err(|_| ())
    }

    async fn handle(&self, req: Request<Incoming>) -> http::Response<BoxBody> {
        if req.method() == Method::CONNECT {
            return self.handle_connect(req).await;
        }
        if SUPPORTED_METHODS.contains(req.method()) {
            return self.handle_http(req).await;
        }
        text_response(StatusCode::METHOD_NOT_ALLOWED, "unsupported method", true)
    }

    /// 防代理环：loopback 目标 + 任何 QioQio 服务端口（archive
    /// `is_forbidden_local_target`）。
    fn is_forbidden_local_target(&self, authority: &Authority) -> bool {
        crate::authority::is_loopback_host(authority.host())
            && self
                .config
                .local_service_ports()
                .contains(&authority.port())
    }

    fn session_auth_status(&self, headers: &HeaderMap) -> SessionAuth {
        let Some(secret) = &self.config.session_secret else {
            return SessionAuth::Unconfigured;
        };
        let Some(value) = headers.get(http::header::PROXY_AUTHORIZATION) else {
            return SessionAuth::Absent;
        };
        let Some(text) = value.to_str().ok() else {
            return SessionAuth::Invalid;
        };
        let (scheme, rest) = text.split_once(' ').unwrap_or((text, ""));
        match scheme.to_ascii_lowercase().as_str() {
            "basic" => {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(rest.trim())
                    .ok()
                    .and_then(|raw| String::from_utf8(raw).ok());
                let candidate = decoded
                    .as_deref()
                    .and_then(|decoded| decoded.split_once(':'))
                    .map(|(_, password)| password)
                    .unwrap_or("");
                if crate::secret::constant_time_eq(candidate, secret) {
                    SessionAuth::Verified
                } else {
                    SessionAuth::Invalid
                }
            }
            "bearer" => {
                if crate::secret::constant_time_eq(rest.trim(), secret) {
                    SessionAuth::Verified
                } else {
                    SessionAuth::Invalid
                }
            }
            _ => SessionAuth::Invalid,
        }
    }

    fn emit_decision(
        &self,
        phase: &str,
        decision: &qioqio_contract::PolicyDecision,
        identity: &AppIdentity,
        authority: &Authority,
        extra: serde_json::Value,
    ) {
        let legacy = decision.legacy_view();
        self.deps.sink.emit(
            "decision",
            json!({
                "connection_id": self.connection_id,
                "phase": phase,
                "decision": legacy.action,
                "canonical_decision": decision.decision,
                "reason": legacy.reason,
                "host": authority.host(),
                "port": authority.port(),
                "endpoint_id": decision.endpoint_id,
                "request_modified": decision.request_modified,
                "app": identity.name,
                "pid": identity.pid,
                "launch_session_id": identity.launch_session_id,
                "source": identity.source,
                "confidence": identity.confidence,
                "detail": legacy.detail,
                "extra": extra,
            }),
        );
    }

    // -- CONNECT -------------------------------------------------------

    async fn handle_connect(&self, req: Request<Incoming>) -> http::Response<BoxBody> {
        let Ok(_permit) = self.acquire_concurrency_permit().await else {
            return text_response(StatusCode::SERVICE_UNAVAILABLE, "gateway busy", true);
        };
        let authority = match req.uri().authority() {
            Some(auth) => {
                let port = auth.port_u16().unwrap_or(443);
                Authority::from_parts(auth.host(), port)
            }
            None => Err(crate::authority::AuthorityError::EmptyHost),
        };
        let authority = match authority {
            Ok(authority) => authority,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_REQUEST,
                    &format!("bad CONNECT authority: {err}"),
                    true,
                );
            }
        };

        if self.is_forbidden_local_target(&authority) {
            self.deps.sink.emit(
                "proxy_loop_blocked",
                json!({
                    "connection_id": self.connection_id,
                    "host": authority.host(),
                    "port": authority.port(),
                }),
            );
            return text_response(StatusCode::FORBIDDEN, "proxy loop target refused", true);
        }

        if matches!(
            self.session_auth_status(req.headers()),
            SessionAuth::Invalid
        ) {
            self.deps.sink.emit(
                "session_auth_rejected",
                json!({
                    "connection_id": self.connection_id,
                    "host": authority.host(),
                    "port": authority.port(),
                }),
            );
            return text_response(
                StatusCode::PROXY_AUTHENTICATION_REQUIRED,
                "invalid session credential",
                true,
            );
        }

        let identity = self.resolve_identity();
        let endpoints = self.deps.policy.endpoints();
        let endpoint_rule = endpoints.host_match(authority.host(), authority.port());
        let endpoint_id = endpoint_rule
            .map(|rule| rule.id.clone())
            .unwrap_or_default();
        let decision = self.deps.policy.pre_tls_decision(
            &identity,
            authority.host(),
            authority.port(),
            self.config.ingress_mode,
        );
        self.emit_decision("pre_tls", &decision, &identity, &authority, json!({}));

        if decision.to_gateway() {
            let payload = MitmAppPayload::from_identity(&identity, &endpoint_id);
            let mitm_stream = match self.chain_to_mitm(&authority, &payload).await {
                Ok(stream) => stream,
                Err(err) => {
                    return text_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("mitm backend unavailable: {err}"),
                        true,
                    );
                }
            };
            let response = established_response();
            let connection_id = self.connection_id.clone();
            let sink = Arc::clone(&self.deps.sink);
            let fingerprints = self.deps.fingerprints.clone();
            tokio::spawn(async move {
                let mut req = req;
                match hyper::upgrade::on(&mut req).await {
                    Ok(upgraded) => {
                        let tap_io = ClientHelloTapStream::new(
                            TokioIo::new(upgraded),
                            connection_id.clone(),
                            "frontend_connect_mitm",
                            fingerprints,
                        );
                        let (to_mitm, to_client) = relay_bidirectional(tap_io, mitm_stream).await;
                        sink.emit(
                            "connection.closed",
                            json!({
                                "connection_id": connection_id,
                                "reason": "mitm_relay_done",
                                "bytes_to_upstream": to_mitm,
                                "bytes_to_client": to_client,
                            }),
                        );
                    }
                    Err(_err) => {
                        sink.emit(
                            "connection.closed",
                            json!({"connection_id": connection_id, "reason": "upgrade_failed"}),
                        );
                    }
                }
            });
            return response;
        }

        let upstream_stream = match self
            .upstream
            .tcp_stream(authority.host(), authority.port())
            .await
        {
            Ok(stream) => stream,
            Err(err) => {
                if let Some(flow) = &self.deps.flow {
                    let meta = TunnelMeta::new(&decision, &identity, &authority, &self.upstream);
                    flow.record(meta.flow_record(
                        &self.connection_id,
                        0,
                        0,
                        0,
                        StatusCode::BAD_GATEWAY.as_u16(),
                        FlowOutcome::UpstreamError,
                        &format!("upstream unavailable: {err}"),
                    ));
                }
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream unavailable: {err}"),
                    true,
                );
            }
        };
        let connection_id = self.connection_id.clone();
        let sink = Arc::clone(&self.deps.sink);
        let flow = self.deps.flow.clone();
        let fingerprints = self.deps.fingerprints.clone();
        // pre-TLS 决策与身份在 spawn 前固化为纯元数据（隧道行保留可观测 ClientHello 元数据，绝不解密 HTTP）。
        let meta = TunnelMeta::new(&decision, &identity, &authority, &self.upstream);
        tokio::spawn(async move {
            let mut req = req;
            match hyper::upgrade::on(&mut req).await {
                Ok(upgraded) => {
                    let started = std::time::Instant::now();
                    let tap_io = ClientHelloTapStream::new(
                        TokioIo::new(upgraded),
                        connection_id.clone(),
                        "frontend_connect_passthrough",
                        fingerprints.clone(),
                    );
                    let (to_upstream, to_client) =
                        relay_bidirectional(tap_io, upstream_stream).await;
                    let duration_ms = started.elapsed().as_millis() as u64;
                    sink.emit(
                        "connection.closed",
                        json!({
                            "connection_id": connection_id,
                            "reason": "raw_relay_done",
                            "bytes_to_upstream": to_upstream,
                            "bytes_to_client": to_client,
                        }),
                    );
                    if let Some(flow) = flow {
                        let mut record = meta.flow_record(
                            &connection_id,
                            to_upstream,
                            to_client,
                            duration_ms,
                            200,
                            FlowOutcome::Completed,
                            "",
                        );
                        record.ingress_tls =
                            fingerprints.as_ref().and_then(|s| s.get(&connection_id));
                        flow.record(record);
                    }
                }
                Err(_err) => {
                    sink.emit(
                        "connection.closed",
                        json!({"connection_id": connection_id, "reason": "upgrade_failed"}),
                    );
                    if let Some(flow) = flow {
                        flow.record(meta.flow_record(
                            &connection_id,
                            0,
                            0,
                            0,
                            200,
                            FlowOutcome::ClientCancelled,
                            "upgrade_failed",
                        ));
                    }
                }
            }
        });
        established_response()
    }

    /// 连接内部 MITM：CONNECT + 内部 token + 身份 payload（archive
    /// `_mitm_tunnel`）。MITM 不可达/拒绝 → 502 fail-closed。
    async fn chain_to_mitm(
        &self,
        authority: &Authority,
        payload: &MitmAppPayload,
    ) -> Result<TcpStream> {
        let mut stream = timeout(
            self.config.timeouts.mitm_handshake,
            TcpStream::connect((BIND_HOST, self.config.mitm_port)),
        )
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(GatewayError::from)?;
        let request = format!(
            "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\nX-Agent-Router-Token: {}\r\nX-Agent-Router-App: {}\r\nX-Agent-Router-Client-Port: {}\r\nX-Agent-Router-Connection-Id: {}\r\n\r\n",
            self.config.internal_token,
            payload.encode(),
            self.peer_port,
            self.connection_id,
        );
        tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes())
            .await
            .map_err(GatewayError::from)?;
        let (status_line, extra) = read_http_head(&mut stream, 16 * 1024).await?;
        if !extra.is_empty() {
            return Err(GatewayError::Mitm(
                "mitm backend sent data before tunnel established".to_string(),
            ));
        }
        let code = status_line
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        if code != 200 {
            return Err(GatewayError::Mitm(format!(
                "mitm backend refused: {status_line}"
            )));
        }
        Ok(stream)
    }

    // -- plain HTTP（absolute-form）-------------------------------------

    async fn handle_http(&self, req: Request<Incoming>) -> http::Response<BoxBody> {
        let Ok(_permit) = self.acquire_concurrency_permit().await else {
            return text_response(StatusCode::SERVICE_UNAVAILABLE, "gateway busy", true);
        };
        let uri = req.uri().clone();
        if uri.scheme_str() != Some("http") {
            return text_response(
                StatusCode::BAD_REQUEST,
                "expected absolute-form HTTP proxy request",
                true,
            );
        }
        let authority = match uri.host() {
            Some(host) => Authority::from_parts(host, uri.port_u16().unwrap_or(80)),
            None => Err(crate::authority::AuthorityError::EmptyHost),
        };
        let authority = match authority {
            Ok(authority) => authority,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_REQUEST,
                    &format!("bad request target: {err}"),
                    true,
                );
            }
        };

        if self.is_forbidden_local_target(&authority) {
            self.deps.sink.emit(
                "proxy_loop_blocked",
                json!({
                    "connection_id": self.connection_id,
                    "host": authority.host(),
                    "port": authority.port(),
                    "method": req.method().as_str(),
                }),
            );
            return text_response(StatusCode::FORBIDDEN, "proxy loop target refused", true);
        }

        if matches!(
            self.session_auth_status(req.headers()),
            SessionAuth::Invalid
        ) {
            self.deps.sink.emit(
                "session_auth_rejected",
                json!({
                    "connection_id": self.connection_id,
                    "host": authority.host(),
                    "port": authority.port(),
                    "method": req.method().as_str(),
                }),
            );
            return text_response(
                StatusCode::PROXY_AUTHENTICATION_REQUIRED,
                "invalid session credential",
                true,
            );
        }

        let identity = self.resolve_identity();
        let path = uri.path().to_string();
        let websocket = req
            .headers()
            .get(http::header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false);
        let decision = self.deps.policy.request_decision(
            &identity,
            authority.host(),
            authority.port(),
            req.method().as_str(),
            &path,
            websocket,
            self.config.ingress_mode,
        );
        self.emit_decision(
            "request",
            &decision,
            &identity,
            &authority,
            // request 阶段决策事件带 method（真机复核：事后无法判别 GET/POST）。
            json!({"websocket": websocket, "path": path, "method": req.method().as_str()}),
        );

        if websocket {
            // 明文 WS：adapter 能力表声明 websocket 的 endpoint 与未知
            // endpoint（passthrough）→ RFC6455 帧级 relay；其余 adapter 显式
            // 501（绝不退化成普通 HTTP）。
            let endpoint_match = self.deps.policy.endpoints().match_request(
                authority.host(),
                authority.port(),
                req.method().as_str(),
                &path,
                true,
            );
            let ws_capable = endpoint_match
                .as_ref()
                .and_then(qioqio_policy::EndpointMatch::capability)
                .map(|capability| capability.websocket)
                .unwrap_or(false);
            if endpoint_match.is_some() && !ws_capable {
                self.deps.sink.emit(
                    "websocket_not_supported",
                    json!({
                        "connection_id": self.connection_id,
                        "host": authority.host(),
                        "port": authority.port(),
                        "adapter": endpoint_match.as_ref().map(|m| m.adapter.as_str()),
                    }),
                );
                return text_response(
                    StatusCode::NOT_IMPLEMENTED,
                    "websocket is not supported by this endpoint adapter",
                    true,
                );
            }
            return self.handle_websocket_relay(req, &authority, &path).await;
        }

        let path_and_query = uri.path_and_query().cloned();
        if decision.to_gateway() {
            record_plain_http_not_tls(self.deps.fingerprints.as_ref(), &self.connection_id);
            return self
                .forward_to_mitm(req, &authority, &identity, &decision, &path_and_query)
                .await;
        }
        let spec = crate::forward::ForwardSpec {
            method: req.method().clone(),
            path_and_query: path_and_query.as_ref(),
            headers: req.headers().clone(),
            body: box_incoming_limited(req.into_body(), self.config.limits.max_request_body_bytes),
            authority: &authority,
            use_tls: false,
            upstream: &self.upstream,
            tls: None,
            handshake_timeout: self.config.timeouts.mitm_handshake,
        };
        match forward_request(spec).await {
            Ok(response) => response,
            Err(err) => self.forward_error_event(err),
        }
    }

    /// 明文 WS relay：校验客户端握手 → 先对 origin 完成客户端握手（101
    /// 校验，失败 502 fail-closed）→ 向客户端回 101 → 帧级透明 relay。
    /// WS 帧不进 MITM（无改写语义；决策已在本层完成）。
    async fn handle_websocket_relay(
        &self,
        req: Request<Incoming>,
        authority: &Authority,
        path: &str,
    ) -> http::Response<BoxBody> {
        let client_key = match ws::validate_client_handshake(req.headers()) {
            Ok(key) => key,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_REQUEST,
                    &format!("bad websocket handshake: {err}"),
                    true,
                );
            }
        };
        let upstream_stream = match self
            .upstream
            .tcp_stream(authority.host(), authority.port())
            .await
        {
            Ok(stream) => stream,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream unavailable: {err}"),
                    true,
                );
            }
        };
        let mut upstream_stream = upstream_stream;
        let mut extra = req.headers().clone();
        sanitize_request_headers(&mut extra);
        let upstream_key = ws::generate_client_key();
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        let handshake = ws::client_handshake_with_key(
            &authority.authority_value(),
            &path_and_query,
            &extra,
            &upstream_key,
        );
        if let Err(err) =
            tokio::io::AsyncWriteExt::write_all(&mut upstream_stream, &handshake).await
        {
            return text_response(
                StatusCode::BAD_GATEWAY,
                &format!("upstream handshake write failed: {err}"),
                true,
            );
        }
        let (status, response_headers, extra_bytes) =
            match ws::read_upgrade_head(&mut upstream_stream, MAX_UPGRADE_HEAD_BYTES).await {
                Ok(head) => head,
                Err(err) => {
                    return text_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("upstream upgrade failed: {err}"),
                        true,
                    );
                }
            };
        if !extra_bytes.is_empty() {
            return text_response(
                StatusCode::BAD_GATEWAY,
                "upstream sent data before upgrade completed",
                true,
            );
        }
        if let Err(err) = ws::validate_upstream_handshake(status, &response_headers, &upstream_key)
        {
            return text_response(
                StatusCode::BAD_GATEWAY,
                &format!("upstream websocket refused: {err}"),
                true,
            );
        }

        // 向客户端回 101（Accept 按客户端 key；从不协商扩展）。
        let mut builder = http::Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
        for (name, value) in ws::server_handshake_headers(&client_key) {
            builder = builder.header(name, value);
        }
        let response = builder
            .body(crate::forward::full_body(Bytes::new()))
            .unwrap_or_else(|_| unreachable_response());

        let connection_id = self.connection_id.clone();
        let sink = Arc::clone(&self.deps.sink);
        let host = authority.host().to_string();
        let port = authority.port();
        let ws_path = path.to_string();
        tokio::spawn(async move {
            let mut req = req;
            match hyper::upgrade::on(&mut req).await {
                Ok(client_io) => {
                    let result =
                        ws::relay_ws_frames(TokioIo::new(client_io), upstream_stream).await;
                    sink.emit(
                        "connection.closed",
                        json!({
                            "connection_id": connection_id,
                            "reason": "raw_relay_done",
                            "bytes_to_upstream": result.client_to_upstream,
                            "bytes_to_client": result.upstream_to_client,
                            "ws_outcome": format!("{:?}", result.outcome),
                            "host": host,
                            "port": port,
                            "path": ws_path,
                        }),
                    );
                }
                Err(_err) => {
                    sink.emit(
                        "connection.closed",
                        json!({"connection_id": connection_id, "reason": "upgrade_failed"}),
                    );
                }
            }
        });
        response
    }

    /// 已知 endpoint 的明文 HTTP → 内部 MITM（origin-form +
    /// `X-Agent-Router-Forward-Host`；token 门禁在 MITM 侧复验）。
    async fn forward_to_mitm(
        &self,
        req: Request<Incoming>,
        authority: &Authority,
        identity: &AppIdentity,
        decision: &qioqio_contract::PolicyDecision,
        path_and_query: &Option<http::uri::PathAndQuery>,
    ) -> http::Response<BoxBody> {
        let payload =
            MitmAppPayload::from_identity(identity, decision.endpoint_id.as_deref().unwrap_or(""));
        let stream = match timeout(
            self.config.timeouts.mitm_handshake,
            TcpStream::connect((BIND_HOST, self.config.mitm_port)),
        )
        .await
        .map_err(|_| GatewayError::Timeout)
        .and_then(|result| result.map_err(GatewayError::from))
        {
            Ok(stream) => stream,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("mitm backend unavailable: {err}"),
                    true,
                );
            }
        };

        let mut headers = req.headers().clone();
        sanitize_request_headers(&mut headers);
        let internal = [
            (
                "x-agent-router-token",
                HeaderValue::from_str(&self.config.internal_token),
            ),
            (
                "x-agent-router-app",
                HeaderValue::from_str(&payload.encode()),
            ),
            (
                "x-agent-router-client-port",
                HeaderValue::from_str(&self.peer_port.to_string()),
            ),
            (
                "x-agent-router-connection-id",
                HeaderValue::from_str(&self.connection_id),
            ),
            (
                "x-agent-router-forward-host",
                HeaderValue::from_str(&authority.authority_value()),
            ),
        ];
        for (name, value) in internal {
            match value {
                Ok(value) => {
                    headers.insert(
                        http::HeaderName::from_bytes(name.as_bytes()).expect("static header name"),
                        value,
                    );
                }
                Err(_) => {
                    return text_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal metadata header encoding failed",
                        true,
                    );
                }
            }
        }

        let uri = match path_and_query {
            Some(pq) => http::Uri::builder().path_and_query(pq.clone()).build(),
            None => http::Uri::builder().path_and_query("/").build(),
        };
        let uri = match uri {
            Ok(uri) => uri,
            Err(err) => {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string(), true);
            }
        };

        let request = http::Request::builder()
            .method(req.method().clone())
            .uri(uri)
            .body(LimitBody::new(
                req.into_body(),
                self.config.limits.max_request_body_bytes,
            ));
        let mut request = match request {
            Ok(request) => request,
            Err(err) => {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string(), true);
            }
        };
        *request.headers_mut() = headers;

        let io = TokioIo::new(stream);
        let forwarded = match hyper::client::conn::http1::handshake(io).await {
            Ok((mut sender, connection)) => {
                tokio::spawn(async move {
                    if connection.await.is_err() {
                        // 连接级失败由 send_request 错误路径显式返回。
                    }
                });
                sender.send_request(request).await
            }
            Err(err) => Err(err),
        };
        match forwarded {
            Ok(response) => {
                let (parts, body) = response.into_parts();
                let mut out = http::Response::builder()
                    .status(parts.status)
                    .version(parts.version)
                    .body(
                        body.map_err(|err| Box::new(err) as crate::forward::BoxError)
                            .boxed_unsync(),
                    )
                    .unwrap_or_else(|_| unreachable_response());
                // 上游响应头保真复制，再剥 hop-by-hop/内部头。
                *out.headers_mut() = parts.headers;
                sanitize_response_headers(out.headers_mut());
                out
            }
            Err(err) => {
                let forward_error = if is_body_limit_error(&err) {
                    ForwardError::TooLarge
                } else {
                    ForwardError::Protocol(Box::new(err))
                };
                self.forward_error_event(forward_error)
            }
        }
    }

    fn forward_error_event(&self, err: ForwardError) -> http::Response<BoxBody> {
        self.deps.sink.emit(
            "upstream_error",
            json!({
                "connection_id": self.connection_id,
                "status": err.status().as_u16(),
                "detail": err.detail(),
            }),
        );
        text_response(err.status(), &err.detail(), true)
    }
}

/// pre-TLS 隧道行元数据（CONNECT authority + 决策词 + 身份；纯元数据，
/// 绝不携带 TLS 内部内容——ARCH §10）。
struct TunnelMeta {
    decision: String,
    reason: String,
    endpoint_id: String,
    selected_rule_id: String,
    rule_name: String,
    trace: Vec<qioqio_contract::TraceStep>,
    app: String,
    session_id: String,
    identity_source: qioqio_contract::AttributionSource,
    identity_confidence: qioqio_contract::AttributionConfidence,
    identity_key: String,
    client_pid: Option<u32>,
    host: String,
    port: u16,
    upstream_path: String,
    upstream_epoch: u64,
}

impl TunnelMeta {
    fn new(
        decision: &qioqio_contract::PolicyDecision,
        identity: &AppIdentity,
        authority: &Authority,
        upstream: &UpstreamConnector,
    ) -> Self {
        Self {
            decision: decision.decision.clone(),
            reason: decision.reason.clone(),
            endpoint_id: decision.endpoint_id.clone().unwrap_or_default(),
            selected_rule_id: decision.selected_rule_id.clone().unwrap_or_default(),
            rule_name: decision.rule_name.clone().unwrap_or_default(),
            trace: decision.trace.clone(),
            app: identity.name.clone(),
            session_id: identity.launch_session_id.clone(),
            identity_source: identity.source,
            identity_confidence: identity.confidence,
            identity_key: crate::flow::identity_key_for_flow(identity),
            client_pid: identity.pid,
            host: authority.host().to_string(),
            port: authority.port(),
            upstream_path: upstream.route().display(),
            upstream_epoch: upstream.epoch(),
        }
    }

    /// 隧道 FlowRecord（kind=tunnel、method=CONNECT、path 空串——无 HTTP 语义）。
    #[allow(clippy::too_many_arguments)] // 与 mitm::record_flow 同形
    fn flow_record(
        &self,
        connection_id: &str,
        bytes_to_upstream: u64,
        bytes_to_client: u64,
        duration_ms: u64,
        status: u16,
        outcome: FlowOutcome,
        detail: &str,
    ) -> FlowRecord {
        FlowRecord {
            connection_id: connection_id.to_string(),
            listener: "frontend",
            kind: FlowKind::Tunnel,
            endpoint_id: self.endpoint_id.clone(),
            decision: self.decision.clone(),
            reason: self.reason.clone(),
            selected_rule_id: self.selected_rule_id.clone(),
            rule_name: self.rule_name.clone(),
            trace: self.trace.clone(),
            method: "CONNECT".to_string(),
            host: self.host.clone(),
            port: self.port,
            app: self.app.clone(),
            session_id: self.session_id.clone(),
            identity_source: self.identity_source,
            identity_confidence: self.identity_confidence,
            identity_key: self.identity_key.clone(),
            client_pid: self.client_pid,
            bytes_to_upstream,
            bytes_to_client,
            duration_ms,
            status,
            outcome,
            detail: detail.to_string(),
            upstream_path: Some(self.upstream_path.clone()),
            upstream_epoch: Some(self.upstream_epoch),
            ..FlowRecord::default()
        }
    }
}

fn established_response() -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::OK)
        .header(
            http::HeaderName::from_static("proxy-agent"),
            "qioqio-gateway-frontend",
        )
        .body(crate::forward::full_body(Bytes::new()))
        .expect("static CONNECT 200 response")
}

fn unreachable_response() -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(crate::forward::full_body(Bytes::new()))
        .expect("static response")
}

enum SessionAuth {
    Unconfigured,
    Verified,
    Absent,
    Invalid,
}

impl Service<Request<Incoming>> for FrontendService {
    type Response = http::Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Self::Response, Self::Error>>
                + Send,
        >,
    >;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let this = FrontendService {
            config: Arc::clone(&self.config),
            deps: Arc::clone(&self.deps),
            upstream: Arc::clone(&self.upstream),
            peer_port: self.peer_port,
            connection_id: self.connection_id.clone(),
            cached_identity: Arc::clone(&self.cached_identity),
            request_semaphore: self.request_semaphore.clone(),
        };
        Box::pin(async move { Ok(this.handle(req).await) })
    }
}
