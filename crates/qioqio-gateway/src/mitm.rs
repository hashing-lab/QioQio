//! 内部 MITM 监听（默认 127.0.0.1:18081，端口从配置读取；UI 只读）。
//!
//! archive `addons/llm_interceptor.py` 的 http_connect token 门禁语义迁移：
//! - **只接受携带内部 token 的 Frontend 链路**：`X-Agent-Router-Token`
//!   常量时间比较，缺失/错误 → 403（CONNECT 与明文入口都校验，plan §5.6）；
//! - CONNECT：200 后对隧道做 TLS 服务端握手（[`LeafCertAuthority`] 按 SNI
//!   现签 leaf，SAN=host）；ALPN 协商 `h2` → hyper h2 服务，`http/1.1`/
//!   无 ALPN → hyper h1 服务；
//! - TLS 终止后逐请求做 request 阶段策略决策（唯一 PolicyEvaluator）并
//!   转发 origin（上游 TLS 强制系统 CA + hostname 校验）；
//! - **LLM Gateway 接线**：已知 endpoint 的 JSON 请求解析 original_model →
//!   决策带模型；`route` → 提交前解析 provider（base_url/模型改写/
//!   Authorization 注入/fallback 一次性）；`keep` → 原样转发；响应侧 tap
//!   采集 TTFT/字节数/usage 并经 [`FlowSink`] 落 metadata-only FlowRecord；
//! - **WebSocket**：adapter 能力表声明 websocket 的 endpoint（Codex 原生
//!   wss）→ RFC6455 帧级透明 relay（[`ws::relay_ws_frames`]）；不支持的
//!   adapter 显式 501 + 事件（绝不退化成普通 HTTP）；
//! - 明文入口（Frontend 转发的已知 endpoint HTTP）走
//!   `X-Agent-Router-Forward-Host` 指定 origin，同样的 token 门禁。
//!
//! 失败路径显式：origin 连接失败 → 502；body 超限 → 413；WS 不支持 → 501。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use qioqio_contract::ports::BIND_HOST;
use qioqio_policy::AppIdentity;
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::client::TlsStream;

use crate::{
    authority::Authority,
    config::GatewayConfig,
    error::{GatewayError, Result},
    events::{EventSink, new_connection_id},
    flow::{FlowOutcome, FlowRecord, FlowSink},
    forward::{BoxBody, ForwardError, collect_bounded, forward_request},
    headers::{sanitize_request_headers, sanitize_response_headers},
    llm::{LlmGateway, RouteOutcome, adapter_kind_for},
    policy::{MitmAppPayload, PolicyPlane},
    tap::{TapConfig, tap_response},
    tls::{ALPN_HTTP2, LeafCertAuthority, UpstreamTls, tls_acceptor},
    upstream::UpstreamConnector,
    ws,
};

const FORWARD_HOST_HEADER: &str = "x-agent-router-forward-host";
const MAX_UPGRADE_HEAD_BYTES: usize = 16 * 1024;

/// MITM 依赖（daemon 装配）。`llm`/`flow` 缺省（None）时保持既有 keep
/// 语义直通（无 usage/FlowRecord 采集）。
pub struct MitmDeps {
    pub policy: Arc<PolicyPlane>,
    pub sink: Arc<dyn EventSink>,
    pub ca: Arc<LeafCertAuthority>,
    pub upstream: Arc<UpstreamConnector>,
    pub upstream_tls: Arc<UpstreamTls>,
    /// LLM Gateway（provider 解析/模型改写/key 注入）；None = 恒 keep。
    pub llm: Option<Arc<LlmGateway>>,
    /// metadata-only Flow 记录出口（daemon /api/requests）。
    pub flow: Option<Arc<dyn FlowSink>>,
}

/// 已绑定的内部 MITM 监听。
pub struct MitmHandle {
    local_addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl MitmHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub struct MitmServer;

impl MitmServer {
    /// 校验配置并绑定内部 MITM 监听。
    ///
    /// # Errors
    /// 配置校验失败或 bind 失败。
    pub async fn bind(config: Arc<GatewayConfig>, deps: Arc<MitmDeps>) -> Result<MitmHandle> {
        if let Err(violations) = config.validate() {
            return Err(GatewayError::Config(violations));
        }
        let server_config = Arc::clone(&deps.ca).server_config()?;
        let listener = TcpListener::bind((BIND_HOST, config.mitm_port)).await?;
        let local_addr = listener.local_addr()?;
        // 临时端口（0）解析：服务配置带真实端口。
        let mut service_config = (*config).clone();
        service_config.mitm_port = local_addr.port();
        let service_config = Arc::new(service_config);
        deps.sink.emit(
            "ready",
            json!({
                "role": "mitm",
                "listen": local_addr.to_string(),
                "token_configured": !config.internal_token.is_empty(),
                "alpn": ["h2", "http/1.1"],
            }),
        );
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    break;
                };
                let service = MitmService {
                    config: Arc::clone(&service_config),
                    deps: Arc::clone(&deps),
                    server_config: Arc::clone(&server_config),
                    connection_id: new_connection_id(),
                };
                tokio::spawn(async move {
                    serve_connection(stream, service).await;
                });
            }
        });
        Ok(MitmHandle { local_addr, task })
    }
}

async fn serve_connection(stream: TcpStream, service: MitmService) {
    let connection_id = service.connection_id.clone();
    let sink = Arc::clone(&service.deps.sink);
    let head_timeout = service.config.timeouts.head;
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(hyper_util::rt::TokioTimer::new());
    builder.header_read_timeout(Some(head_timeout));
    let result = builder
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
    if let Err(err) = result {
        let reason = if err.is_parse() {
            "malformed_request"
        } else {
            "closed"
        };
        sink.emit(
            "connection.closed",
            json!({"connection_id": connection_id, "reason": reason, "role": "mitm"}),
        );
    }
}

fn text_response(status: StatusCode, message: &str, close: bool) -> http::Response<BoxBody> {
    let mut builder = http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8");
    if close {
        builder = builder.header(http::header::CONNECTION, "close");
    }
    builder
        .body(
            Full::new(Bytes::from(format!("qioqio-gateway: {message}\n")))
                .map_err(|err| Box::new(err) as crate::forward::BoxError)
                .boxed_unsync(),
        )
        .unwrap_or_else(|_| {
            http::Response::builder()
                .status(status)
                .body(
                    Full::new(Bytes::new())
                        .map_err(|err| Box::new(err) as crate::forward::BoxError)
                        .boxed_unsync(),
                )
                .expect("static response")
        })
}

fn established_response() -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::OK)
        .body(
            Full::new(Bytes::new())
                .map_err(|err| Box::new(err) as crate::forward::BoxError)
                .boxed_unsync(),
        )
        .expect("static CONNECT 200 response")
}

/// 内部 token 门禁（常量时间比较；缺失/错误都明确拒绝）。
fn check_internal_token(
    config: &GatewayConfig,
    headers: &HeaderMap,
    sink: &Arc<dyn EventSink>,
    connection_id: &str,
) -> Option<http::Response<BoxBody>> {
    let provided = headers
        .get("x-agent-router-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if crate::secret::constant_time_eq(provided, &config.internal_token) {
        return None;
    }
    let reason = if provided.is_empty() {
        "missing_internal_token"
    } else {
        "invalid_internal_token"
    };
    sink.emit(
        "internal_connect_rejected",
        json!({
            "connection_id": connection_id,
            "reason": reason,
            "status": 403,
        }),
    );
    Some(text_response(
        StatusCode::FORBIDDEN,
        "internal mitm port requires the frontend token",
        true,
    ))
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(http::header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

fn identity_from_headers(headers: &HeaderMap) -> AppIdentity {
    headers
        .get("x-agent-router-app")
        .and_then(|value| value.to_str().ok())
        .and_then(MitmAppPayload::decode)
        .map(|payload| payload.to_identity())
        .unwrap_or_default()
}

/// request 阶段决策事件（frontend/mitm 两个 listener 共用形状）。
#[allow(clippy::too_many_arguments)]
fn emit_decision(
    sink: &Arc<dyn EventSink>,
    connection_id: &str,
    listener: &str,
    identity: &AppIdentity,
    decision: &qioqio_contract::PolicyDecision,
    authority: &Authority,
    method: &str,
    path: &str,
    websocket: bool,
) {
    let legacy = decision.legacy_view();
    sink.emit(
        "decision",
        json!({
            "connection_id": connection_id,
            "listener": listener,
            "phase": "request",
            "decision": legacy.action,
            "canonical_decision": decision.decision,
            "reason": legacy.reason,
            "host": authority.host(),
            "port": authority.port(),
            "method": method,
            "path": path,
            "websocket": websocket,
            "endpoint_id": decision.endpoint_id,
            "request_modified": decision.request_modified,
            "app": identity.name,
            "pid": identity.pid,
            "source": identity.source,
            "confidence": identity.confidence,
        }),
    );
}

fn emit_upstream_error(
    sink: &Arc<dyn EventSink>,
    connection_id: &str,
    authority: &Authority,
    err: &ForwardError,
) {
    sink.emit(
        "upstream_error",
        json!({
            "connection_id": connection_id,
            "status": err.status().as_u16(),
            "detail": err.detail(),
            "host": authority.host(),
            "port": authority.port(),
        }),
    );
}

struct MitmService {
    config: Arc<GatewayConfig>,
    deps: Arc<MitmDeps>,
    server_config: Arc<rustls::ServerConfig>,
    connection_id: String,
}

impl MitmService {
    async fn handle(&self, req: Request<Incoming>) -> http::Response<BoxBody> {
        // trace id 优先沿用 Frontend 传入的 connection id。
        let connection_id = req
            .headers()
            .get("x-agent-router-connection-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
            .unwrap_or_else(|| self.connection_id.clone());
        if req.method() == Method::CONNECT {
            return self.handle_connect(req, &connection_id).await;
        }
        self.handle_plain(req, &connection_id).await
    }

    // -- CONNECT（TLS MITM 入口）---------------------------------------

    async fn handle_connect(
        &self,
        req: Request<Incoming>,
        connection_id: &str,
    ) -> http::Response<BoxBody> {
        if let Some(rejection) =
            check_internal_token(&self.config, req.headers(), &self.deps.sink, connection_id)
        {
            return rejection;
        }
        // 身份 payload 在 CONNECT 行上（TLS 内容对 frontend 不透明）；
        // TLS 终止后的逐请求决策复用该身份。
        let connect_identity = identity_from_headers(req.headers());
        let authority = match req.uri().authority() {
            Some(auth) => Authority::from_parts(auth.host(), auth.port_u16().unwrap_or(443)),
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

        let response = established_response();
        let connection_id = connection_id.to_string();
        let config = Arc::clone(&self.config);
        let deps = Arc::clone(&self.deps);
        let server_config = Arc::clone(&self.server_config);
        tokio::spawn(async move {
            let mut req = req;
            let Ok(upgraded) = hyper::upgrade::on(&mut req).await else {
                deps.sink.emit(
                    "connection.closed",
                    json!({"connection_id": connection_id, "reason": "upgrade_failed", "role": "mitm"}),
                );
                return;
            };
            let acceptor = tls_acceptor(server_config);
            let accepted = timeout(
                config.timeouts.mitm_handshake,
                acceptor.accept(TokioIo::new(upgraded)),
            )
            .await;
            let tls_stream = match accepted {
                Ok(Ok(tls_stream)) => tls_stream,
                Ok(Err(err)) => {
                    deps.sink.emit(
                        "mitm_tls_failed",
                        json!({"connection_id": connection_id, "detail": err.to_string()}),
                    );
                    return;
                }
                Err(_) => {
                    deps.sink.emit(
                        "mitm_tls_failed",
                        json!({"connection_id": connection_id, "detail": "handshake timeout"}),
                    );
                    return;
                }
            };
            let alpn = tls_stream
                .get_ref()
                .1
                .alpn_protocol()
                .unwrap_or(b"http/1.1")
                .to_vec();
            let service = OriginService {
                config: Arc::clone(&config),
                deps: Arc::clone(&deps),
                origin: authority,
                identity: connect_identity,
                connection_id: connection_id.clone(),
            };
            let dispatch_result = if alpn == ALPN_HTTP2 {
                // HTTP/2：ALPN 协商 + hyper 处理（multiplexing/flow control
                // 依赖 hyper，不自研协议实现）。
                hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(tls_stream), service)
                    .await
            } else {
                let mut builder = hyper::server::conn::http1::Builder::new();
                builder.timer(hyper_util::rt::TokioTimer::new());
                builder.header_read_timeout(Some(config.timeouts.head));
                builder
                    .serve_connection(TokioIo::new(tls_stream), service)
                    .with_upgrades()
                    .await
            };
            let reason = match &dispatch_result {
                Ok(()) => "mitm_session_done",
                Err(err) if err.is_parse() => "malformed_request",
                Err(_) => "closed",
            };
            deps.sink.emit(
                "connection.closed",
                json!({
                    "connection_id": connection_id,
                    "reason": reason,
                    "role": "mitm",
                    "alpn": String::from_utf8_lossy(&alpn).to_string(),
                }),
            );
        });
        response
    }

    // -- 明文入口（Frontend 转发的已知 endpoint HTTP）------------------

    async fn handle_plain(
        &self,
        req: Request<Incoming>,
        connection_id: &str,
    ) -> http::Response<BoxBody> {
        if let Some(rejection) =
            check_internal_token(&self.config, req.headers(), &self.deps.sink, connection_id)
        {
            return rejection;
        }
        let Some(forward_host) = req
            .headers()
            .get(FORWARD_HOST_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
        else {
            return text_response(
                StatusCode::BAD_REQUEST,
                "missing X-Agent-Router-Forward-Host (internal entry only)",
                true,
            );
        };
        let authority = match Authority::parse(&forward_host, 80) {
            Ok(authority) => authority,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_REQUEST,
                    &format!("bad forward host: {err}"),
                    true,
                );
            }
        };
        let identity = identity_from_headers(req.headers());
        let path = req.uri().path().to_string();
        let websocket = is_websocket_upgrade(req.headers());
        if websocket {
            self.deps.sink.emit(
                "websocket_not_supported",
                json!({
                    "connection_id": connection_id,
                    "host": authority.host(),
                    "port": authority.port(),
                    "listener": "mitm",
                    "path": path,
                }),
            );
            return text_response(
                StatusCode::NOT_IMPLEMENTED,
                "websocket relay through mitm is not supported by this build",
                true,
            );
        }
        // 明文请求按明文转发（scheme parity，archive mitmproxy 行为）；
        // 决策/LLM route/Flow 记录与 TLS 终止路径共用同一实现。
        forward_http_request(
            &self.config,
            &self.deps,
            connection_id,
            &identity,
            &authority,
            req,
            false,
        )
        .await
    }
}

/// TLS 终止后的逐请求服务（origin = CONNECT authority；身份来自 CONNECT 行）。
struct OriginService {
    config: Arc<GatewayConfig>,
    deps: Arc<MitmDeps>,
    origin: Authority,
    identity: AppIdentity,
    connection_id: String,
}

/// TLS 上游判定：endpoint protocols 含 https，或端口即 443。
fn endpoint_is_https(deps: &MitmDeps, origin: &Authority) -> bool {
    deps.policy
        .endpoints()
        .host_match(origin.host(), origin.port())
        .map(|rule| {
            rule.protocols
                .iter()
                .any(|protocol| protocol.eq_ignore_ascii_case("https"))
        })
        .unwrap_or(false)
}

impl OriginService {
    async fn handle(&self, req: Request<Incoming>) -> http::Response<BoxBody> {
        let websocket = is_websocket_upgrade(req.headers());
        let path = req.uri().path().to_string();
        let method = req.method().as_str().to_string();
        let identity = self.identity.clone();

        if websocket {
            // WS 不解析 body；决策后按 adapter 能力走 RFC6455 relay 或 501。
            let decision = self.deps.policy.request_decision(
                &identity,
                self.origin.host(),
                self.origin.port(),
                &method,
                &path,
                true,
                self.config.ingress_mode,
            );
            emit_decision(
                &self.deps.sink,
                &self.connection_id,
                "mitm",
                &identity,
                &decision,
                &self.origin,
                &method,
                &path,
                true,
            );
            return self.handle_websocket(req, &path, &decision).await;
        }

        // HTTP：共用转发路径（决策/LLM route/Flow 记录与明文入口同一实现）。
        let use_tls_origin =
            endpoint_is_https(&self.deps, &self.origin) || self.origin.port() == 443;
        forward_http_request(
            &self.config,
            &self.deps,
            &self.connection_id,
            &identity,
            &self.origin,
            req,
            use_tls_origin,
        )
        .await
    }

    /// WebSocket：adapter 声明 websocket → RFC6455 帧级透明 relay；
    /// 否则显式 501 + 事件（绝不退化成普通 HTTP）。
    async fn handle_websocket(
        &self,
        req: Request<Incoming>,
        path: &str,
        decision: &qioqio_contract::PolicyDecision,
    ) -> http::Response<BoxBody> {
        let endpoint_match = self.deps.policy.endpoints().match_request(
            self.origin.host(),
            self.origin.port(),
            "GET",
            path,
            true,
        );
        let ws_capable = endpoint_match
            .as_ref()
            .and_then(|m| m.capability())
            .map(|capability| capability.websocket)
            .unwrap_or(false);
        // endpoint 身份一次解析（成功行/失败行/事件共用同一来源）。
        let endpoint_id = endpoint_match
            .as_ref()
            .map(|m| m.endpoint_id.clone())
            .unwrap_or_default();
        let adapter_name = endpoint_match
            .as_ref()
            .map(|m| m.adapter.clone())
            .unwrap_or_default();
        if !ws_capable {
            self.deps.sink.emit(
                "websocket_not_supported",
                json!({
                    "connection_id": self.connection_id,
                    "host": self.origin.host(),
                    "port": self.origin.port(),
                    "listener": "mitm",
                    "adapter": endpoint_match.as_ref().map(|m| m.adapter.as_str()),
                }),
            );
            self.record_ws_handshake_failure(
                decision,
                req.method().as_str(),
                path,
                &endpoint_id,
                &adapter_name,
                StatusCode::NOT_IMPLEMENTED.as_u16(),
                FlowOutcome::Rejected,
                "websocket_not_supported_by_endpoint_adapter",
            );
            return text_response(
                StatusCode::NOT_IMPLEMENTED,
                "websocket is not supported by this endpoint adapter",
                true,
            );
        }

        // 客户端（TLS 内侧）握手校验。
        let client_key = match ws::validate_client_handshake(req.headers()) {
            Ok(key) => key,
            Err(err) => {
                self.record_ws_handshake_failure(
                    decision,
                    req.method().as_str(),
                    path,
                    &endpoint_id,
                    &adapter_name,
                    StatusCode::BAD_REQUEST.as_u16(),
                    FlowOutcome::Rejected,
                    "bad_client_websocket_handshake",
                );
                return text_response(
                    StatusCode::BAD_REQUEST,
                    &format!("bad websocket handshake: {err}"),
                    true,
                );
            }
        };

        // 连接 origin（endpoint https / port 443 → wss）。
        let use_tls = endpoint_is_https(&self.deps, &self.origin) || self.origin.port() == 443;
        let stream = match self
            .deps
            .upstream
            .tcp_stream(self.origin.host(), self.origin.port())
            .await
        {
            Ok(stream) => stream,
            Err(err) => {
                self.record_ws_handshake_failure(
                    decision,
                    req.method().as_str(),
                    path,
                    &endpoint_id,
                    &adapter_name,
                    StatusCode::BAD_GATEWAY.as_u16(),
                    FlowOutcome::UpstreamError,
                    "upstream_connect_failed",
                );
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream unavailable: {err}"),
                    true,
                );
            }
        };
        let stream = if use_tls {
            match self
                .deps
                .upstream_tls
                .connect(
                    self.origin.host(),
                    self.origin.port(),
                    stream,
                    self.config.timeouts.mitm_handshake,
                )
                .await
            {
                Ok(tls) => WsUpstreamIo::Tls(Box::new(tls)),
                Err(err) => {
                    self.record_ws_handshake_failure(
                        decision,
                        req.method().as_str(),
                        path,
                        &endpoint_id,
                        &adapter_name,
                        StatusCode::BAD_GATEWAY.as_u16(),
                        FlowOutcome::UpstreamError,
                        "upstream_tls_handshake_failed",
                    );
                    return text_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("upstream tls unavailable: {err}"),
                        true,
                    );
                }
            }
        } else {
            WsUpstreamIo::Plain(stream)
        };

        // 客户端握手发往 origin（保留 authorization / subprotocol 等）。
        let mut extra = req.headers().clone();
        sanitize_request_headers(&mut extra);
        let upstream_key = ws::generate_client_key();
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        let handshake = ws::client_handshake_with_key(
            &self.origin.authority_value(),
            &path_and_query,
            &extra,
            &upstream_key,
        );
        let mut stream = stream;
        if let Err(err) = stream.write_all(&handshake).await {
            self.record_ws_handshake_failure(
                decision,
                req.method().as_str(),
                path,
                &endpoint_id,
                &adapter_name,
                StatusCode::BAD_GATEWAY.as_u16(),
                FlowOutcome::UpstreamError,
                "upstream_handshake_write_failed",
            );
            return text_response(
                StatusCode::BAD_GATEWAY,
                &format!("upstream handshake write failed: {err}"),
                true,
            );
        }
        let (status, response_headers, extra_bytes) =
            match ws::read_upgrade_head(&mut stream, MAX_UPGRADE_HEAD_BYTES).await {
                Ok(head) => head,
                Err(err) => {
                    self.record_ws_handshake_failure(
                        decision,
                        req.method().as_str(),
                        path,
                        &endpoint_id,
                        &adapter_name,
                        StatusCode::BAD_GATEWAY.as_u16(),
                        FlowOutcome::UpstreamError,
                        "upstream_upgrade_read_failed",
                    );
                    return text_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("upstream upgrade failed: {err}"),
                        true,
                    );
                }
            };
        if !extra_bytes.is_empty() {
            self.record_ws_handshake_failure(
                decision,
                req.method().as_str(),
                path,
                &endpoint_id,
                &adapter_name,
                StatusCode::BAD_GATEWAY.as_u16(),
                FlowOutcome::UpstreamError,
                "upstream_data_before_upgrade",
            );
            return text_response(
                StatusCode::BAD_GATEWAY,
                "upstream sent data before upgrade completed",
                true,
            );
        }
        if let Err(err) = ws::validate_upstream_handshake(status, &response_headers, &upstream_key)
        {
            self.record_ws_handshake_failure(
                decision,
                req.method().as_str(),
                path,
                &endpoint_id,
                &adapter_name,
                StatusCode::BAD_GATEWAY.as_u16(),
                FlowOutcome::UpstreamError,
                "upstream_websocket_refused",
            );
            return text_response(
                StatusCode::BAD_GATEWAY,
                &format!("upstream websocket refused: {err}"),
                true,
            );
        }

        // 向客户端回 101（Accept 按客户端 key 计算；从不协商扩展）。
        let mut builder = http::Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
        for (name, value) in ws::server_handshake_headers(&client_key) {
            builder = builder.header(name, value);
        }
        let response = builder
            .body(
                Full::new(Bytes::new())
                    .map_err(|err| Box::new(err) as crate::forward::BoxError)
                    .boxed_unsync(),
            )
            .unwrap_or_else(|_| unreachable_response());

        // relay + flow（101 已交付，upgrade socket 由 hyper 提供）。
        let connection_id = self.connection_id.clone();
        let identity = self.identity.clone();
        let ws_path = path.to_string();
        let ws_method = req.method().as_str().to_string();
        // request 阶段决策（含 trace）随 relay 行落盘（不再硬编码 keep）。
        let ws_decision = decision.clone();
        let flow = self.deps.flow.clone();
        let sink = Arc::clone(&self.deps.sink);
        let host = self.origin.host().to_string();
        let port = self.origin.port();
        tokio::spawn(async move {
            // 耗时从 upgrade await 起算（101 已回给客户端，relay 行的
            // duration_ms = 本行记录时点 − upgrade 等待起点；不足 1ms 也
            // 向上取整为 1，恒 > 0）。
            let started = Instant::now();
            let mut req = req;
            match hyper::upgrade::on(&mut req).await {
                Ok(client_io) => {
                    let result = ws::relay_ws_frames(TokioIo::new(client_io), stream).await;
                    if let Some(flow) = flow {
                        let outcome = match result.outcome {
                            ws::WsRelayOutcome::Closed(_) => FlowOutcome::Completed,
                            // 无 close 帧的断开（1006 语义）= 未完整终止。
                            ws::WsRelayOutcome::PeerEof => FlowOutcome::ClientCancelled,
                            ws::WsRelayOutcome::Protocol(_) | ws::WsRelayOutcome::Io => {
                                FlowOutcome::UpstreamError
                            }
                        };
                        flow.record(FlowRecord {
                            bytes_to_upstream: result.client_to_upstream,
                            bytes_to_client: result.upstream_to_client,
                            outcome,
                            detail: format!("ws relay outcome={:?}", result.outcome),
                            ..ws_relay_flow_record(
                                &connection_id,
                                &endpoint_id,
                                &adapter_name,
                                &ws_decision,
                                &ws_method,
                                &host,
                                port,
                                &ws_path,
                                &identity,
                                (started.elapsed().as_micros() as u64).div_ceil(1000),
                            )
                        });
                    }
                }
                Err(err) => {
                    sink.emit(
                        "connection.closed",
                        json!({"connection_id": connection_id, "reason": "upgrade_failed", "role": "mitm", "detail": err.to_string()}),
                    );
                    if let Some(flow) = flow {
                        flow.record(FlowRecord {
                            outcome: FlowOutcome::ClientCancelled,
                            detail: "upgrade socket unavailable".to_string(),
                            ..ws_relay_flow_record(
                                &connection_id,
                                &endpoint_id,
                                &adapter_name,
                                &ws_decision,
                                &ws_method,
                                &host,
                                port,
                                &ws_path,
                                &identity,
                                (started.elapsed().as_micros() as u64).div_ceil(1000),
                            )
                        });
                    }
                }
            }
        });
        response
    }

    /// WS 握手/上游失败早退路径的 Flow 记录：status=本端实际回给客户端的码，
    /// outcome=Rejected（网关显式拒绝）/UpstreamError（上游失败），detail=原因
    /// 类别（metadata-only：不含 err 原文/上游响应正文/凭据）。
    #[allow(clippy::too_many_arguments)]
    fn record_ws_handshake_failure(
        &self,
        decision: &qioqio_contract::PolicyDecision,
        method: &str,
        path: &str,
        endpoint_id: &str,
        adapter: &str,
        status: u16,
        outcome: FlowOutcome,
        detail: &str,
    ) {
        let Some(flow) = self.deps.flow.as_ref() else {
            return;
        };
        flow.record(FlowRecord {
            connection_id: self.connection_id.clone(),
            listener: "mitm",
            endpoint_id: endpoint_id.to_string(),
            adapter: adapter.to_string(),
            decision: decision.decision.clone(),
            reason: decision.reason.clone(),
            selected_rule_id: decision.selected_rule_id.clone().unwrap_or_default(),
            rule_name: decision.rule_name.clone().unwrap_or_default(),
            trace: decision.trace.clone(),
            method: method.to_string(),
            host: self.origin.host().to_string(),
            port: self.origin.port(),
            path: path.to_string(),
            app: self.identity.name.clone(),
            session_id: self.identity.launch_session_id.clone(),
            status,
            outcome,
            detail: detail.to_string(),
            ..FlowRecord::default()
        });
    }
}

/// HTTP 请求的共用转发路径（TLS 终止入口与明文入口同一实现）：
/// 有界收集 body → adapter/original_model 解析 → request 决策（带模型）
/// → route 计划（提交前一次性完成；unsupported adapter 显式 501）→
/// 改写/重定向 provider → 提交上游（此后绝不重试）→ 响应 tap
/// （TTFT/usage 采集，透传保序保时）→ FlowRecord（元数据 + storeBodies
/// 开启时的正文预览；凭据恒脱敏）。
#[allow(clippy::too_many_arguments)]
async fn forward_http_request(
    config: &Arc<GatewayConfig>,
    deps: &Arc<MitmDeps>,
    connection_id: &str,
    identity: &AppIdentity,
    origin: &Authority,
    req: Request<Incoming>,
    use_tls_origin: bool,
) -> http::Response<BoxBody> {
    let path = req.uri().path().to_string();
    let method = req.method().as_str().to_string();

    // 头与 path_and_query 先克隆（body 消费 req）。
    let mut headers = req.headers().clone();
    let mut path_and_query = req.uri().path_and_query().cloned();

    // 1. 有界收集请求体（route 需要 JSON 解析；超限 413）。
    let body_bytes =
        match collect_bounded(req.into_body(), config.limits.max_request_body_bytes).await {
            Ok(bytes) => bytes,
            Err(err) => {
                emit_upstream_error(&deps.sink, connection_id, origin, &err);
                return text_response(err.status(), &err.detail(), true);
            }
        };
    // 1b. 请求正文预览（storeBodies；截断带标记）。
    let request_body_preview = if config.body_capture.enabled && !body_bytes.is_empty() {
        Some(body_preview(&body_bytes, config.body_capture.max_bytes))
    } else {
        None
    };

    // 2. adapter 与 original_model（JSON 解析失败 → 原样转发，不猜）。
    let endpoint_match =
        deps.policy
            .endpoints()
            .match_request(origin.host(), origin.port(), &method, &path, false);
    let adapter_name = endpoint_match
        .as_ref()
        .map(|m| m.adapter.as_str())
        .unwrap_or("");
    let adapter = adapter_kind_for(adapter_name);
    let body_json: Option<serde_json::Value> = if !body_bytes.is_empty() && adapter.is_some() {
        serde_json::from_slice(&body_bytes).ok()
    } else {
        None
    };
    let original_model = body_json
        .as_ref()
        .and_then(|value| adapter.and_then(|kind| kind.extract_request_model(value)))
        .unwrap_or_default();

    // 3. 决策（带 original_model；规则可按 model 匹配）。
    let decision = deps.policy.request_decision_with_model(
        identity,
        origin.host(),
        origin.port(),
        &method,
        &path,
        false,
        &original_model,
        config.ingress_mode,
    );
    emit_decision(
        &deps.sink,
        connection_id,
        "mitm",
        identity,
        &decision,
        origin,
        &method,
        &path,
        false,
    );

    // 4. route 计划（提交上游之前一次性完成，含 fallback）。
    let session_key = if identity.launch_session_id.is_empty() {
        connection_id.to_string()
    } else {
        identity.launch_session_id.clone()
    };
    let plan = deps
        .llm
        .as_ref()
        .map(|llm| llm.plan(&deps.policy, &decision, identity, &session_key));
    if let Some(RouteOutcome::Unsupported { detail }) = &plan {
        // 只识别不支持的适配器：显式 501，绝不伪装 OpenAI-compatible。
        record_flow(
            deps,
            connection_id,
            &decision,
            identity,
            origin,
            &method,
            &path,
            &original_model,
            adapter_name,
            body_bytes.len() as u64,
            None,
            FlowOutcome::Rejected,
            501,
            None,
            None,
            detail,
        );
        return text_response(StatusCode::NOT_IMPLEMENTED, detail, true);
    }

    // 5. 目标与请求构造（route：改写 model + 重定向 provider + key 注入；
    //    keep/降级：原样转发 origin）。
    let mut target = origin.clone();
    let mut use_tls = use_tls_origin;
    let mut out_body = Bytes::copy_from_slice(&body_bytes);
    let mut provider = String::new();
    let mut model_source = String::new();
    let mut request_modified = decision.request_modified;
    if let Some(RouteOutcome::Route(plan)) = &plan {
        target = plan.authority.clone();
        use_tls = plan.use_tls;
        provider = plan.provider.clone();
        model_source = plan.model_source.clone();
        if let (Some(kind), Some(value)) = (adapter, body_json.as_ref()) {
            let mut rewritten = value.clone();
            if kind.rewrite_model(&mut rewritten, &plan.model)
                && let Ok(bytes) = serde_json::to_vec(&rewritten)
            {
                out_body = Bytes::from(bytes);
                request_modified = true;
            }
        }
        // Host 换 provider；原 Authorization 一律剥离（绝不能把 origin
        // 凭据带给其他 host）；provider key 注入（未存密钥 → 无凭据提交，
        // 宁可上游 401 也不泄 origin 凭据）。
        if let Ok(host_value) = HeaderValue::from_str(&target.authority_value()) {
            headers.insert(http::header::HOST, host_value);
        }
        headers.remove(http::header::AUTHORIZATION);
        if let Some(auth) = &plan.authorization
            && let Ok(value) = HeaderValue::from_str(auth)
        {
            headers.insert(http::header::AUTHORIZATION, value);
        }
        path_and_query = join_path_and_query(&plan.base_path, path_and_query.as_ref());
    }

    let spec = crate::forward::ForwardSpec {
        method: req_method(&method),
        path_and_query: path_and_query.as_ref(),
        headers,
        body: Full::new(out_body.clone())
            .map_err(|err| Box::new(err) as crate::forward::BoxError)
            .boxed_unsync(),
        authority: &target,
        use_tls,
        upstream: &deps.upstream,
        tls: Some(&deps.upstream_tls),
        handshake_timeout: config.timeouts.mitm_handshake,
    };

    // 6. 提交上游（此后绝不重试/换 provider——fallback 只发生在提交前）。
    let started = Instant::now();
    let response = match forward_request(spec).await {
        Ok(response) => response,
        Err(err) => {
            emit_upstream_error(&deps.sink, connection_id, origin, &err);
            record_flow(
                deps,
                connection_id,
                &decision,
                identity,
                origin,
                &method,
                &path,
                &original_model,
                adapter_name,
                out_body.len() as u64,
                Some(&provider),
                FlowOutcome::UpstreamError,
                err.status().as_u16(),
                None,
                None,
                &err.detail(),
            );
            return text_response(err.status(), &err.detail(), true);
        }
    };

    // 7. 响应 tap（透传保序保时 + TTFT/usage 采集）→ FlowRecord。
    let (parts, body) = response.into_parts();
    let content_type = parts
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if let Some(flow) = &deps.flow {
        let mut base = base_flow_record(
            connection_id,
            &decision,
            identity,
            origin,
            &method,
            &path,
            &original_model,
            adapter_name,
            out_body.len() as u64,
        );
        base.request_body = request_body_preview;
        base.provider = provider;
        base.model_source = model_source;
        base.request_modified = request_modified || decision.request_modified;
        base.fallback = decision.fallback.clone();
        let status = parts.status.as_u16();
        let tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(flow),
                base,
                adapter,
                body_capture: if config.body_capture.enabled {
                    Some(config.body_capture.max_bytes)
                } else {
                    None
                },
            },
            started,
            status,
            content_type,
            false,
        );
        let mut out = http::Response::from_parts(parts, tapped);
        sanitize_response_headers(out.headers_mut());
        out
    } else {
        let mut out = http::Response::from_parts(parts, body);
        sanitize_response_headers(out.headers_mut());
        out
    }
}

/// 正文预览（UTF-8 有损转换；超限截断带标记，与 tap 响应侧同格式）。
fn body_preview(bytes: &[u8], cap: usize) -> String {
    if bytes.len() <= cap {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut text = String::from_utf8_lossy(&bytes[..cap]).into_owned();
    text.push_str(&format!("\n…[truncated at {cap} bytes]"));
    text
}

/// FlowRecord 预填（时序/usage/status 由 tap 补齐）。
#[allow(clippy::too_many_arguments)]
fn base_flow_record(
    connection_id: &str,
    decision: &qioqio_contract::PolicyDecision,
    identity: &AppIdentity,
    origin: &Authority,
    method: &str,
    path: &str,
    original_model: &str,
    adapter_name: &str,
    bytes_to_upstream: u64,
) -> FlowRecord {
    FlowRecord {
        connection_id: connection_id.to_string(),
        listener: "mitm",
        endpoint_id: decision.endpoint_id.clone().unwrap_or_default(),
        adapter: adapter_name.to_string(),
        decision: decision.decision.clone(),
        reason: decision.reason.clone(),
        selected_rule_id: decision.selected_rule_id.clone().unwrap_or_default(),
        rule_name: decision.rule_name.clone().unwrap_or_default(),
        trace: decision.trace.clone(),
        method: method.to_string(),
        host: origin.host().to_string(),
        port: origin.port(),
        path: path.to_string(),
        app: identity.name.clone(),
        session_id: identity.launch_session_id.clone(),
        original_model: original_model.to_string(),
        actual_model: decision.actual_model.clone().unwrap_or_default(),
        provider: String::new(),
        fallback: None,
        request_modified: decision.request_modified,
        bytes_to_upstream,
        ..FlowRecord::default()
    }
}

/// 非流式终点的 Flow 记录（错误/拒绝；时序已知）。
#[allow(clippy::too_many_arguments)]
fn record_flow(
    deps: &Arc<MitmDeps>,
    connection_id: &str,
    decision: &qioqio_contract::PolicyDecision,
    identity: &AppIdentity,
    origin: &Authority,
    method: &str,
    path: &str,
    original_model: &str,
    adapter_name: &str,
    bytes_to_upstream: u64,
    provider: Option<&str>,
    outcome: FlowOutcome,
    status: u16,
    ttft_ms: Option<u64>,
    duration_ms: Option<u64>,
    detail: &str,
) {
    let Some(flow) = deps.flow.as_ref() else {
        return;
    };
    let mut record = base_flow_record(
        connection_id,
        decision,
        identity,
        origin,
        method,
        path,
        original_model,
        adapter_name,
        bytes_to_upstream,
    );
    record.provider = provider.unwrap_or_default().to_string();
    record.outcome = outcome;
    record.status = status;
    record.ttft_ms = ttft_ms;
    record.duration_ms = duration_ms.unwrap_or(0);
    record.detail = detail.to_string();
    flow.record(record);
}

/// WS relay 行的公共字段构造：relay 成功行与 upgrade 失败行共用同一基础，
/// 字段形状（app/session_id/status=101/streaming/决策+trace）按构造保证
/// 一致；outcome/detail/字节计数由调用方按终态覆盖。
#[allow(clippy::too_many_arguments)]
fn ws_relay_flow_record(
    connection_id: &str,
    endpoint_id: &str,
    adapter: &str,
    decision: &qioqio_contract::PolicyDecision,
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    identity: &AppIdentity,
    duration_ms: u64,
) -> FlowRecord {
    FlowRecord {
        connection_id: connection_id.to_string(),
        listener: "mitm",
        endpoint_id: endpoint_id.to_string(),
        adapter: adapter.to_string(),
        decision: decision.decision.clone(),
        reason: decision.reason.clone(),
        selected_rule_id: decision.selected_rule_id.clone().unwrap_or_default(),
        rule_name: decision.rule_name.clone().unwrap_or_default(),
        trace: decision.trace.clone(),
        method: method.to_string(),
        host: host.to_string(),
        port,
        path: path.to_string(),
        app: identity.name.clone(),
        session_id: identity.launch_session_id.clone(),
        // status=101：本端已向客户端交付 Switching Protocols。
        status: 101,
        streaming: true,
        duration_ms,
        ..FlowRecord::default()
    }
}

fn req_method(word: &str) -> Method {
    Method::from_bytes(word.as_bytes()).unwrap_or(Method::GET)
}

/// WS 上游 IO（plain / TLS；tokio AsyncRead+Write 委托）。
enum WsUpstreamIo {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for WsUpstreamIo {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(io) => std::pin::Pin::new(io).poll_read(cx, buf),
            Self::Tls(io) => std::pin::Pin::new(io.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsUpstreamIo {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(io) => std::pin::Pin::new(io).poll_write(cx, buf),
            Self::Tls(io) => std::pin::Pin::new(io.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(io) => std::pin::Pin::new(io).poll_flush(cx),
            Self::Tls(io) => std::pin::Pin::new(io.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(io) => std::pin::Pin::new(io).poll_shutdown(cx),
            Self::Tls(io) => std::pin::Pin::new(io.as_mut()).poll_shutdown(cx),
        }
    }
}

/// provider base_path 与原始 path_and_query 拼接（避免双前缀）。
fn join_path_and_query(
    base_path: &str,
    path_and_query: Option<&http::uri::PathAndQuery>,
) -> Option<http::uri::PathAndQuery> {
    let original = path_and_query.map(|pq| pq.as_str().to_string());
    let original = original.unwrap_or_else(|| "/".to_string());
    let joined = if base_path.is_empty() || original == "/" || original.starts_with(base_path) {
        original
    } else {
        format!("{base_path}{original}")
    };
    http::uri::PathAndQuery::try_from(joined.as_str())
        .map(Some)
        .unwrap_or(path_and_query.cloned())
}

fn unreachable_response() -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(
            Full::new(Bytes::new())
                .map_err(|err| Box::new(err) as crate::forward::BoxError)
                .boxed_unsync(),
        )
        .expect("static response")
}

impl Service<Request<Incoming>> for MitmService {
    type Response = http::Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Self::Response, Self::Error>>
                + Send,
        >,
    >;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let this = MitmService {
            config: Arc::clone(&self.config),
            deps: Arc::clone(&self.deps),
            server_config: Arc::clone(&self.server_config),
            connection_id: self.connection_id.clone(),
        };
        Box::pin(async move { Ok(this.handle(req).await) })
    }
}

impl Service<Request<Incoming>> for OriginService {
    type Response = http::Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Self::Response, Self::Error>>
                + Send,
        >,
    >;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let this = OriginService {
            config: Arc::clone(&self.config),
            deps: Arc::clone(&self.deps),
            origin: self.origin.clone(),
            identity: self.identity.clone(),
            connection_id: self.connection_id.clone(),
        };
        Box::pin(async move { Ok(this.handle(req).await) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::IngressMode;
    use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore, PolicyEvaluator};

    /// 真机 2026-11-23 场景的根因钉子：内置注册表对 /v1/messages 只登记
    /// POST——已知 host（api.anthropic.com:443）经 MITM 的 GET /v1/messages
    /// 在 request 阶段不命中任何 route → passthrough，且 trace 含
    /// endpoint-registry 未命中步。base_flow_record 必须把该决策原样带入
    /// FlowRecord（/api/requests/{id}.trace 不再恒空的根因修复）。
    #[test]
    fn base_flow_record_carries_passthrough_trace_for_known_host_non_routed_request() {
        let rules = OrderedRuleStore::new();
        let bypass = BypassConfig::empty();
        let evaluator = PolicyEvaluator::new(&bypass, &rules, None);
        let app = AppIdentity::default();
        let endpoint_match = EndpointRegistry::builtin().match_request(
            "api.anthropic.com",
            443,
            "GET",
            "/v1/messages",
            false,
        );
        assert!(
            endpoint_match.is_none(),
            "builtin registry has POST-only /v1/messages"
        );
        let input = qioqio_policy::EvaluateInput::request(
            &app,
            "api.anthropic.com",
            443,
            endpoint_match.as_ref(),
            "GET",
            "/v1/messages",
            "",
            IngressMode::SystemProxy,
        );
        let decision = evaluator.evaluate(&input);
        assert_eq!(decision.decision, "passthrough");
        assert!(decision.endpoint_id.is_none());
        assert!(
            decision
                .trace
                .iter()
                .any(|step| step.rule_id == "endpoint-registry" && !step.matched),
            "trace must explain the registry miss: {decision:?}"
        );

        let origin = Authority::from_parts("api.anthropic.com", 443).unwrap();
        let record = base_flow_record(
            "conn-get",
            &decision,
            &app,
            &origin,
            "GET",
            "/v1/messages",
            "",
            "anthropic_messages",
            0,
        );
        assert_eq!(record.decision, "passthrough");
        assert_eq!(record.endpoint_id, "", "非路由请求无 endpoint");
        assert_eq!(record.selected_rule_id, "");
        assert_eq!(record.rule_name, "");
        assert_eq!(record.method, "GET");
        assert!(
            record
                .trace
                .iter()
                .any(|step| step.rule_id == "endpoint-registry" && !step.matched),
            "flow record must carry the evaluator trace: {record:?}"
        );
    }

    /// route 规则命中：base_flow_record 带命中规则 id/名与完整 trace。
    #[test]
    fn base_flow_record_carries_route_rule_identity_and_trace() {
        let mut rules = OrderedRuleStore::new();
        rules
            .add_rule(
                qioqio_policy::RoutingRule::from_value(&serde_json::json!({
                    "id": "rule-unit",
                    "name": "Unit rule",
                    "origin": "custom",
                    "order": 10,
                    "match": {"endpoint": "anthropic-messages"},
                    "action": {"kind": "route", "model": "mock-strong", "provider": "mock"}
                }))
                .unwrap(),
                0.0,
            )
            .unwrap();
        let bypass = BypassConfig::empty();
        let evaluator = PolicyEvaluator::new(&bypass, &rules, None);
        let app = AppIdentity::default();
        let endpoint_match = EndpointRegistry::builtin().match_request(
            "api.anthropic.com",
            443,
            "POST",
            "/v1/messages",
            false,
        );
        assert_eq!(
            endpoint_match.as_ref().map(|m| m.endpoint_id.as_str()),
            Some("anthropic-messages")
        );
        let input = qioqio_policy::EvaluateInput::request(
            &app,
            "api.anthropic.com",
            443,
            endpoint_match.as_ref(),
            "POST",
            "/v1/messages",
            "claude-sonnet-4",
            IngressMode::SystemProxy,
        );
        let decision = evaluator.evaluate(&input);
        // 无 provider 注册表 → 数据面后续由 LlmGateway 降级；规则身份与 trace 已在决策里。
        assert_eq!(decision.decision, "route");
        assert_eq!(decision.selected_rule_id.as_deref(), Some("rule-unit"));
        assert_eq!(decision.rule_name.as_deref(), Some("Unit rule"));
        assert!(
            decision
                .trace
                .iter()
                .any(|step| step.rule_id == "rule-unit" && step.matched),
            "{decision:?}"
        );

        let origin = Authority::from_parts("api.anthropic.com", 443).unwrap();
        let record = base_flow_record(
            "conn-post",
            &decision,
            &app,
            &origin,
            "POST",
            "/v1/messages",
            "claude-sonnet-4",
            "anthropic_messages",
            0,
        );
        assert_eq!(record.selected_rule_id, "rule-unit");
        assert_eq!(record.rule_name, "Unit rule");
        assert_eq!(record.endpoint_id, "anthropic-messages");
        assert!(
            record
                .trace
                .iter()
                .any(|step| step.rule_id == "rule-unit" && step.matched),
            "{record:?}"
        );
    }

    /// WS relay 行形状（t-ws-rows）：upgrade 失败行与 relay 成功行共用
    /// [`ws_relay_flow_record`] 基础 —— app/session_id 来自身份、status 恒
    /// 101（本端已响应的状态码）、决策词/规则身份/trace 原样、duration_ms
    /// 透传（>0），metadata-only（无 Authorization/body 通道）。
    #[test]
    fn ws_relay_flow_record_carries_identity_status_and_trace() {
        let app = AppIdentity {
            name: "codex".to_string(),
            launch_session_id: "ws-42".to_string(),
            ..AppIdentity::default()
        };
        let rules = OrderedRuleStore::new();
        let bypass = BypassConfig::empty();
        let evaluator = PolicyEvaluator::new(&bypass, &rules, None);
        let endpoint_match = EndpointRegistry::builtin().match_request(
            "chatgpt.com",
            443,
            "GET",
            "/backend-api/codex/responses",
            true,
        );
        let decision = evaluator.evaluate(&qioqio_policy::EvaluateInput::request(
            &app,
            "chatgpt.com",
            443,
            endpoint_match.as_ref(),
            "GET",
            "/backend-api/codex/responses",
            "",
            IngressMode::SystemProxy,
        ));

        // upgrade 失败行：Err 臂在基础之上只覆盖 outcome/detail。
        let endpoint_id = endpoint_match
            .as_ref()
            .map(|m| m.endpoint_id.clone())
            .unwrap_or_default();
        let adapter_name = endpoint_match
            .as_ref()
            .map(|m| m.adapter.clone())
            .unwrap_or_default();
        let record = FlowRecord {
            outcome: FlowOutcome::ClientCancelled,
            detail: "upgrade socket unavailable".to_string(),
            ..ws_relay_flow_record(
                "conn-ws-fail",
                &endpoint_id,
                &adapter_name,
                &decision,
                "GET",
                "chatgpt.com",
                443,
                "/backend-api/codex/responses",
                &app,
                7,
            )
        };
        assert_eq!(record.app, "codex", "{record:?}");
        assert_eq!(record.session_id, "ws-42", "{record:?}");
        assert_eq!(record.status, 101, "本端已响应的状态码保持 101: {record:?}");
        assert!(record.streaming);
        assert_eq!(record.listener, "mitm");
        assert_eq!(record.decision, decision.decision);
        assert_eq!(
            record.selected_rule_id,
            decision.selected_rule_id.unwrap_or_default()
        );
        assert!(
            record
                .trace
                .iter()
                .any(|step| step.rule_id == "default" && step.matched),
            "决策 trace 原样随行: {record:?}"
        );
        assert_eq!(record.duration_ms, 7, "duration_ms 透传（>0）");
        assert_eq!(record.outcome, FlowOutcome::ClientCancelled);
        // 行内无凭据/正文通道（metadata-only 形状钉子）。
        let json = serde_json::to_string(&record).unwrap();
        for banned in ["authorization", "cookie", "apiKey", "\"body\"", "prompt"] {
            assert!(
                !json.to_ascii_lowercase().contains(banned),
                "ws flow row must never carry {banned}: {json}"
            );
        }
    }
}
