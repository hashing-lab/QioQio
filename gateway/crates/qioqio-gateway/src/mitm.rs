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
//!   采集 TTFT/字节数/usage 并经 [`FlowSink`] 落 FlowRecord（元数据 +
//!   storeBodies 正文 + devMode 采集）；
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
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo};
use qioqio_contract::ports::BIND_HOST;
use qioqio_contract::{
    BabelTeleMetrics, BabelTeleMode, DevCapture, GatewayHookEvent, MiddlewareKind,
    MiddlewareTraceEntry,
};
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
    babeltele::{
        BabelTeleContextOptimizer, ModeBResponseOutcome, UpstreamDecoderTarget, UserLanguage,
        compiler::SkipReason, decoder_failure_response,
    },
    body::LimitBody,
    config::GatewayConfig,
    egress::{EgressForwardResult, EgressTarget, EgressTransportManager},
    error::{GatewayError, Result},
    events::{EventSink, new_connection_id},
    fingerprint::ConnectionFingerprintStore,
    flow::{FlowOutcome, FlowRecord, FlowSink},
    forward::{BoxBody, ForwardError, forward_request, full_body},
    headers::{sanitize_request_headers, sanitize_response_headers},
    hooks::HookBus,
    llm::{AdapterKind, LlmGateway, RouteOutcome, RoutePlan, UsageAccumulator, adapter_kind_for},
    middleware::MiddlewarePipeline,
    policy::{MitmAppPayload, PolicyPlane},
    redact::{capture_headers, mask_query},
    sse::{DEFAULT_MAX_EVENT_BYTES, SseDecoder},
    tap::{TapConfig, tap_response},
    tls::{ALPN_HTTP2, LeafCertAuthority, UpstreamTls, tls_acceptor},
    upload::{
        RequestTapBody, RequestTapState, collect_or_spill, is_json_content_type, normalized_mime,
    },
    upstream::UpstreamConnector,
    ws,
};

const FORWARD_HOST_HEADER: &str = "x-agent-router-forward-host";
const MAX_UPGRADE_HEAD_BYTES: usize = 16 * 1024;
const MAX_MODE_B_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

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
    /// Flow 记录出口（daemon /api/requests；元数据 + 正文 + 开发模式采集）。
    pub flow: Option<Arc<dyn FlowSink>>,
    /// 实验性 BabelTele 上下文优化器（默认 None 或全部 Agent=Off）。
    pub babeltele: Option<Arc<BabelTeleContextOptimizer>>,
    /// Egress TLS Profile 传输管理器（None = 恒走标准传输）。
    pub egress: Option<Arc<EgressTransportManager>>,
    /// 入站 TLS ClientHello 被动指纹存储（与 Frontend 共享，按 connection_id 关联 HTTP/2 多路请求）。
    pub fingerprints: Option<Arc<ConnectionFingerprintStore>>,
    /// Stage 06：可组合请求/响应头 Middleware 管道（None = 快速直通）。
    pub middleware: Option<Arc<MiddlewarePipeline>>,
    /// Stage 06：生命周期 Hook 总线（None = 关闭 Hook 派发）。
    pub hooks: Option<Arc<HookBus>>,
    /// Stage 12：Capability Runtime Tool Loop 桥接器（None = 不执行 Prompt Tool 增强循环）。
    pub capability_bridge: Option<Arc<dyn crate::capability_bridge::CapabilityLoopBridge>>,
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
        .body(full_body(format!("qioqio-gateway: {message}\n")))
        .unwrap_or_else(|_| {
            http::Response::builder()
                .status(status)
                .body(full_body(Bytes::new()))
                .expect("static response")
        })
}

fn established_response() -> http::Response<BoxBody> {
    http::Response::builder()
        .status(StatusCode::OK)
        .body(full_body(Bytes::new()))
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
                    let detail = err.to_string();
                    deps.sink.emit(
                        "mitm_tls_failed",
                        json!({
                            "connection_id": connection_id,
                            "host": authority.host(),
                            "port": authority.port(),
                            "app": connect_identity.name,
                            "classification": classify_client_tls_failure(&detail),
                            "suggested_action": "safe_passthrough_never_bypass_pinning",
                            "detail": detail,
                        }),
                    );
                    return;
                }
                Err(_) => {
                    deps.sink.emit(
                        "mitm_tls_failed",
                        json!({
                            "connection_id": connection_id,
                            "host": authority.host(),
                            "port": authority.port(),
                            "app": connect_identity.name,
                            "classification": "handshake_timeout",
                            "suggested_action": "safe_passthrough_never_bypass_pinning",
                            "detail": "handshake timeout",
                        }),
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
            .and_then(qioqio_policy::EndpointMatch::capability)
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
        // 连接 origin（endpoint https / port 443 → wss）。
        let use_tls = endpoint_is_https(&self.deps, &self.origin) || self.origin.port() == 443;
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        // 开发模式：握手请求行 query + 客户端握手头（凭据值按 redact 掩码）；
        // 上游握手头 / 上游应答头随握手推进补齐（未发出前保持为空）。
        let redact = self.config.dev_mode.redact_credentials;
        let masked_query = req.uri().query().map(|query| mask_query(query, redact));
        let mut dev = self.config.dev_mode.enabled.then(|| DevCapture {
            query: masked_query.clone(),
            // 掩码后的 query；转发仍用上面的原始 path_and_query。
            upstream_url: format!(
                "{}://{}{}{}",
                if use_tls { "wss" } else { "ws" },
                self.origin.authority_value(),
                req.uri().path(),
                masked_query
                    .as_deref()
                    .map(|query| format!("?{query}"))
                    .unwrap_or_default(),
            ),
            request_headers: capture_headers(req.headers(), redact),
            upstream_request_headers: Vec::new(),
            response_headers: Vec::new(),
        });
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
                dev.as_ref(),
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
                    dev.as_ref(),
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

        // 连接 origin（TLS 见上 `use_tls`）。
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
                    dev.as_ref(),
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
                        dev.as_ref(),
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
        if let Some(dev) = dev.as_mut() {
            dev.upstream_request_headers = capture_headers(&extra, redact);
        }
        let upstream_key = ws::generate_client_key();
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
                dev.as_ref(),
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
                        dev.as_ref(),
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
        if let Err(err) = ws::validate_upstream_handshake(status, &response_headers, &upstream_key)
        {
            self.record_ws_handshake_failure(
                decision,
                req.method().as_str(),
                path,
                &endpoint_id,
                &adapter_name,
                dev.as_ref(),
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

        // 向客户端回 101（Accept 按客户端 key 计算；透传上游协商的 subprotocol，从不协商扩展）。
        if let Some(dev) = dev.as_mut() {
            // 上游应答头（101 握手应答，含 subprotocol 等）。
            dev.response_headers = capture_headers(&response_headers, redact);
        }
        let mut builder = http::Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
        for (name, value) in ws::server_handshake_headers(&client_key) {
            builder = builder.header(name, value);
        }
        for (name, value) in &response_headers {
            if name.as_str().eq_ignore_ascii_case("sec-websocket-protocol") {
                builder = builder.header(http::header::SEC_WEBSOCKET_PROTOCOL, value);
            }
        }
        let response = builder
            .body(full_body(Bytes::new()))
            .unwrap_or_else(|_| unreachable_response());

        let skipped_egress = self
            .deps
            .egress
            .as_ref()
            .and_then(|mgr| {
                mgr.resolve_binding(&EgressTarget {
                    provider: "",
                    endpoint_id: &endpoint_id,
                    host: self.origin.host(),
                    port: self.origin.port(),
                })
            })
            .map(
                |(target_key, binding)| qioqio_contract::EgressTlsExecutionInfo {
                    target_key: Some(target_key),
                    configured_profile: binding.profile,
                    actual_transport: "standard".to_string(),
                    actual_profile: "standard".to_string(),
                    fallback_mode: binding.fallback_mode,
                    fallback_triggered: false,
                    fallback_reason: Some("websocket_upgrade_uses_standard_transport".to_string()),
                    negotiated_alpn: None,
                    status: "skipped_websocket".to_string(),
                },
            );
        // relay + flow（101 已交付，upgrade socket 由 hyper 提供）。
        let connection_id = self.connection_id.clone();
        let ws_ingress_tls = self
            .deps
            .fingerprints
            .as_ref()
            .and_then(|s| s.get(&connection_id));
        let identity = self.identity.clone();
        let ws_path = path.to_string();
        let ws_method = req.method().as_str().to_string();
        // request 阶段决策（含 trace）随 relay 行落盘（不再硬编码 keep）。
        let ws_decision = decision.clone();
        let flow = self.deps.flow.clone();
        let sink = Arc::clone(&self.deps.sink);
        let upstream_path = self.deps.upstream.route().display();
        let upstream_epoch = self.deps.upstream.epoch();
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
                    let result = if extra_bytes.is_empty() {
                        ws::relay_ws_frames(TokioIo::new(client_io), stream).await
                    } else {
                        ws::relay_ws_frames(
                            TokioIo::new(client_io),
                            PrefixedStream::new(extra_bytes, stream),
                        )
                        .await
                    };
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
                            dev: dev.clone(),
                            ingress_tls: ws_ingress_tls.clone(),
                            egress_tls_profile: skipped_egress,
                            upstream_path: Some(upstream_path.clone()),
                            upstream_epoch: Some(upstream_epoch),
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
                            dev,
                            ingress_tls: ws_ingress_tls,
                            egress_tls_profile: skipped_egress,
                            upstream_path: Some(upstream_path),
                            upstream_epoch: Some(upstream_epoch),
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
    /// 类别（metadata-only：不含 err 原文/上游响应正文）。`dev` = 开发模式
    /// 采集（默认模式 None；失败时点之前已发生的握手头原样带入）。
    #[allow(clippy::too_many_arguments)]
    fn record_ws_handshake_failure(
        &self,
        decision: &qioqio_contract::PolicyDecision,
        method: &str,
        path: &str,
        endpoint_id: &str,
        adapter: &str,
        dev: Option<&DevCapture>,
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
            identity_source: self.identity.source,
            identity_confidence: self.identity.confidence,
            identity_key: crate::flow::identity_key_for_flow(&self.identity),
            client_pid: self.identity.pid,
            status,
            outcome,
            detail: detail.to_string(),
            dev: dev.cloned(),
            ingress_tls: self
                .deps
                .fingerprints
                .as_ref()
                .and_then(|s| s.get(&self.connection_id)),
            upstream_path: Some(self.deps.upstream.route().display()),
            upstream_epoch: Some(self.deps.upstream.epoch()),
            ..FlowRecord::default()
        });
    }
}

/// HTTP 请求的共用转发路径（TLS 终止入口与明文入口同一实现）：
/// Pre-body 判定（endpoint + Content-Type）：
/// - 非 JSON / 非已知 LLM 改写路由 / 超大请求 → Fast-Path 零缓冲流式直通
///   （支持 GB 级上传、O(1) 内存、仅采集文本预览并跳过二进制）；
/// - 需改写/提取 model 的 JSON 请求 → 有界内存 / 溢写磁盘（`collect_or_spill`）
///   + 零 DOM 局部字节替换 `"model"` → 提交上游 → 响应 tap → FlowRecord。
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
    let content_type = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let request_mime = normalized_mime(content_type.as_deref());
    let header_provenance = extract_header_provenance(&headers);
    let resolved_web_identity = deps.policy.resolve_web_identity(
        identity,
        origin.host(),
        header_provenance.origin_host.as_deref(),
        header_provenance.referer_host.as_deref(),
        header_provenance.user_agent_family.as_deref(),
    );
    let effective_identity = resolved_web_identity
        .as_ref()
        .map(|(resolved, _)| resolved.clone())
        .unwrap_or_else(|| identity.clone());
    let identity = &effective_identity;
    let content_length = headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok());

    if content_length.is_some_and(|len| len > config.limits.max_request_body_bytes) {
        let err = ForwardError::TooLarge;
        emit_upstream_error(&deps.sink, connection_id, origin, &err);
        return text_response(err.status(), &err.detail(), true);
    }

    // 开发模式：客户端原始请求行 query 与请求头（凭据值按 redact 掩码）。
    let redact = config.dev_mode.redact_credentials;
    let dev = config.dev_mode.enabled.then(|| {
        let query = req.uri().query().map(|query| mask_query(query, redact));
        DevCapture {
            query: query.clone(),
            upstream_url: String::new(),
            request_headers: capture_headers(req.headers(), redact),
            upstream_request_headers: Vec::new(),
            response_headers: Vec::new(),
        }
    });
    // upstreamUrl 只用掩码后的 query（与 dev.query 同一份，绝不回退原值）。
    let dev_query = dev.as_ref().and_then(|dev| dev.query.clone());

    // Pre-body endpoint 匹配：在读取 body 前判断是否为需解析 model 的 LLM JSON 请求。
    let endpoint_match =
        deps.policy
            .endpoints()
            .match_request(origin.host(), origin.port(), &method, &path, false);
    let adapter_name = endpoint_match
        .as_ref()
        .map(|m| m.adapter.as_str())
        .unwrap_or("");
    let adapter = adapter_kind_for(adapter_name);

    let inspect_cap = config
        .upload
        .max_inspect_body_bytes
        .min(config.limits.max_request_body_bytes);
    let over_inspect_cap = content_length.is_some_and(|len| len > inspect_cap);
    let has_enhance_header = headers
        .get("x-qioqio-capability-enhance")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let authorized_web_target = matches!(resolved_web_identity, Some((_, true)));
    let capability_possible = deps.capability_bridge.is_some()
        && deps.policy.traffic_mode() == qioqio_contract::GlobalTrafficMode::NormalRouting
        && (has_enhance_header || authorized_web_target)
        && crate::site_adapter::supports_protocol_enhancement_with_custom(
            origin.host(),
            origin.port(),
            &method,
            &path,
            false,
            Some(deps.policy.custom_protocols().as_ref()),
        );
    let needs_body_inspection = (adapter.is_some() || capability_possible)
        && is_json_content_type(content_type.as_deref())
        && matches!(method.as_str(), "POST" | "PUT" | "PATCH")
        && !over_inspect_cap;

    let session_key = if identity.launch_session_id.is_empty() {
        connection_id.to_string()
    } else {
        identity.launch_session_id.clone()
    };
    let body_capture_cap = config
        .body_capture
        .enabled
        .then_some(config.body_capture.max_bytes);
    let mw_snap = deps.middleware.as_ref().map(|m| m.freeze());

    emit_hook(
        deps,
        GatewayHookEvent::RequestReceived,
        connection_id,
        json!({
            "host": origin.host(),
            "port": origin.port(),
            "method": &method,
            "path": &path,
            "adapter": adapter_name,
        }),
    )
    .await;

    if !needs_body_inspection {
        // Fast-Path：零缓冲流式直通（非 JSON / multipart / 大文件上传）。
        emit_hook(
            deps,
            GatewayHookEvent::RequestBeforeRoute,
            connection_id,
            json!({"host": origin.host(), "fastPath": true}),
        )
        .await;
        let decision = deps.policy.request_decision_with_model(
            identity,
            origin.host(),
            origin.port(),
            &method,
            &path,
            false,
            "",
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
        emit_hook(
            deps,
            GatewayHookEvent::RequestAfterRoute,
            connection_id,
            json!({"decision": &decision.decision, "fastPath": true}),
        )
        .await;
        let plan = if let Some(llm) = deps.llm.as_ref() {
            Some(
                llm.plan_async(&deps.policy, &decision, identity, &session_key, None)
                    .await,
            )
        } else {
            None
        };
        if let Some(RouteOutcome::Unsupported { detail }) = &plan {
            let empty_req = RequestCapture {
                content_type: request_mime,
                dev,
                ..RequestCapture::default()
            }
            .with_provenance(&header_provenance);
            emit_hook(
                deps,
                GatewayHookEvent::RequestFailed,
                connection_id,
                json!({"status": 501, "detail": detail}),
            )
            .await;
            record_flow(
                deps,
                connection_id,
                &decision,
                identity,
                origin,
                &method,
                &path,
                "",
                adapter_name,
                0,
                &empty_req,
                None,
                FlowOutcome::Rejected,
                501,
                None,
                None,
                detail,
            );
            return text_response(StatusCode::NOT_IMPLEMENTED, detail, true);
        }

        let mut target = origin.clone();
        let mut use_tls = use_tls_origin;
        let mut provider = String::new();
        let mut model_source = String::new();
        let mut fast_req_modified = decision.request_modified;
        let active_plan = match &plan {
            Some(RouteOutcome::Route(plan)) => {
                if apply_route_plan(
                    plan,
                    adapter,
                    &mut target,
                    &mut use_tls,
                    &mut provider,
                    &mut model_source,
                    &mut headers,
                    &mut path_and_query,
                ) {
                    fast_req_modified = true;
                }
                Some(plan.as_ref())
            }
            _ => None,
        };
        let mut fast_mw_trace = Vec::new();
        let traffic_normal =
            deps.policy.traffic_mode() == qioqio_contract::GlobalTrafficMode::NormalRouting;
        if traffic_normal
            && let (Some(mw_pipe), Some(snap)) = (deps.middleware.as_ref(), mw_snap.as_ref())
        {
            let mw_out = mw_pipe
                .apply_request(snap, adapter, &mut headers, None)
                .await;
            fast_mw_trace = mw_out.trace;
            if mw_out.headers_modified {
                fast_req_modified = true;
            }
            if let Some((status, reason)) = mw_out.rejected {
                let rej_req = RequestCapture {
                    content_type: request_mime,
                    dev,
                    middleware_trace: fast_mw_trace,
                    ..RequestCapture::default()
                }
                .with_provenance(&header_provenance);
                emit_hook(
                    deps,
                    GatewayHookEvent::RequestFailed,
                    connection_id,
                    json!({"status": status.as_u16(), "reason": &reason}),
                )
                .await;
                record_flow(
                    deps,
                    connection_id,
                    &decision,
                    identity,
                    origin,
                    &method,
                    &path,
                    "",
                    adapter_name,
                    0,
                    &rej_req,
                    Some(&provider),
                    FlowOutcome::Rejected,
                    status.as_u16(),
                    None,
                    None,
                    &reason,
                );
                return text_response(status, &reason, true);
            }
        }

        let dev = finalize_dev_upstream(
            dev,
            &headers,
            use_tls,
            &target,
            path_and_query.as_ref(),
            dev_query.as_deref(),
            redact,
        );

        let request_tap = RequestTapState::new(body_capture_cap, content_type.as_deref());
        let limited = LimitBody::new(req.into_body(), config.limits.max_request_body_bytes);
        let body = RequestTapBody::new(limited, Arc::clone(&request_tap))
            .map_err(|err| Box::new(err) as crate::forward::BoxError)
            .boxed_unsync();

        let spec = crate::forward::ForwardSpec {
            method: req_method(&method),
            path_and_query: path_and_query.as_ref(),
            headers,
            body,
            authority: &target,
            use_tls,
            upstream: &deps.upstream,
            tls: Some(&deps.upstream_tls),
            handshake_timeout: config.timeouts.mitm_handshake,
        };
        let egress_target = EgressTarget {
            provider: &provider,
            endpoint_id: decision.endpoint_id.as_deref().unwrap_or(""),
            host: target.host(),
            port: target.port(),
        };
        emit_hook(
            deps,
            GatewayHookEvent::UpstreamBeforeSend,
            connection_id,
            json!({"target": target.authority_value(), "provider": &provider}),
        )
        .await;
        let started = Instant::now();
        let EgressForwardResult {
            response: forwarded,
            egress_tls_profile,
        } = dispatch_forward(deps, connection_id, spec, egress_target).await;
        let mut response = match forwarded {
            Ok(response) => {
                if let (Some(llm), Some(rp)) = (deps.llm.as_ref(), active_plan) {
                    llm.on_upstream_result(
                        rp,
                        Some(response.status().as_u16()),
                        started.elapsed().as_secs_f64() * 1000.0,
                        false,
                    );
                }
                response
            }
            Err(err) => {
                if let (Some(llm), Some(rp)) = (deps.llm.as_ref(), active_plan) {
                    llm.on_upstream_result(
                        rp,
                        Some(err.status().as_u16()),
                        started.elapsed().as_secs_f64() * 1000.0,
                        true,
                    );
                }
                let snap = request_tap.snapshot();
                let capture = RequestCapture {
                    body: snap.body,
                    content_type: request_mime,
                    truncated: snap.truncated,
                    binary_omitted: snap.binary_omitted,
                    dev,
                    egress_tls_profile,
                    middleware_trace: fast_mw_trace,
                    ..RequestCapture::default()
                }
                .with_provenance(&header_provenance);
                emit_upstream_error(&deps.sink, connection_id, origin, &err);
                emit_hook(
                    deps,
                    GatewayHookEvent::RequestFailed,
                    connection_id,
                    json!({"status": err.status().as_u16(), "detail": err.detail()}),
                )
                .await;
                record_flow(
                    deps,
                    connection_id,
                    &decision,
                    identity,
                    origin,
                    &method,
                    &path,
                    "",
                    adapter_name,
                    snap.bytes_to_upstream,
                    &capture,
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

        emit_hook(
            deps,
            GatewayHookEvent::UpstreamHeaders,
            connection_id,
            json!({"status": response.status().as_u16()}),
        )
        .await;
        if let (Some(mw_pipe), Some(snap)) = (deps.middleware.as_ref(), mw_snap.as_ref()) {
            fast_mw_trace.extend(mw_pipe.apply_response_headers(snap, response.headers_mut()));
        }

        let capture = RequestCapture {
            content_type: request_mime,
            dev,
            egress_tls_profile,
            middleware_trace: fast_mw_trace,
            ..RequestCapture::default()
        }
        .with_provenance(&header_provenance);
        return finish_tapped_response(
            deps,
            config,
            response,
            connection_id,
            &decision,
            identity,
            origin,
            &method,
            &path,
            "",
            adapter_name,
            adapter,
            0,
            capture,
            provider,
            model_source,
            fast_req_modified,
            started,
            redact,
            Some(request_tap),
            None,
        );
    }

    // Inspected Path：已知 LLM JSON 端点 —— 有界内存 / 溢写磁盘 + 零 DOM 局部扫描。
    // Always default to a dedicated subdirectory so spool permission hardening never touches `/tmp`.
    let spool_dir = config
        .upload
        .spool_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("qioqio-spool"));
    let inspected = match collect_or_spill(
        req.into_body(),
        config.upload.in_memory_inspect_bytes,
        inspect_cap,
        &spool_dir,
        body_capture_cap,
        config.upload.body_idle_timeout,
    )
    .await
    {
        Ok(inspected) => inspected,
        Err(err) => {
            emit_upstream_error(&deps.sink, connection_id, origin, &err);
            return text_response(err.status(), &err.detail(), true);
        }
    };

    let mut original_model = inspected.original_model().unwrap_or("").to_string();
    if original_model.is_empty() && adapter == Some(crate::llm::AdapterKind::Gemini) {
        original_model = crate::llm::protocol::extract_gemini_path_model(&path).unwrap_or_default();
    }
    let (request_body_preview, request_body_truncated) = inspected.preview();
    let orig_len = inspected.len();
    let mut request = RequestCapture {
        body: request_body_preview,
        content_type: request_mime,
        truncated: request_body_truncated,
        binary_omitted: false,
        dev,
        egress_tls_profile: None,
        middleware_trace: Vec::new(),
        ..RequestCapture::default()
    }
    .with_provenance(&header_provenance);

    emit_hook(
        deps,
        GatewayHookEvent::RequestNormalized,
        connection_id,
        json!({"originalModel": &original_model, "bytes": orig_len}),
    )
    .await;
    emit_hook(
        deps,
        GatewayHookEvent::RequestBeforeRoute,
        connection_id,
        json!({"host": origin.host(), "originalModel": &original_model}),
    )
    .await;

    // 决策（带 original_model；规则可按 model 匹配）。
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
    emit_hook(
        deps,
        GatewayHookEvent::RequestAfterRoute,
        connection_id,
        json!({"decision": &decision.decision, "actualModel": &decision.actual_model}),
    )
    .await;

    // route 计划（提交上游之前一次性完成，含 fallback）。
    let plan = if let Some(llm) = deps.llm.as_ref() {
        Some(
            llm.plan_async(
                &deps.policy,
                &decision,
                identity,
                &session_key,
                (!original_model.is_empty()).then_some(original_model.as_str()),
            )
            .await,
        )
    } else {
        None
    };
    if let Some(RouteOutcome::Unsupported { detail }) = &plan {
        emit_hook(
            deps,
            GatewayHookEvent::RequestFailed,
            connection_id,
            json!({"status": 501, "detail": detail}),
        )
        .await;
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
            orig_len,
            &request,
            None,
            FlowOutcome::Rejected,
            501,
            None,
            None,
            detail,
        );
        return text_response(StatusCode::NOT_IMPLEMENTED, detail, true);
    }

    let mut target = origin.clone();
    let mut use_tls = use_tls_origin;
    let mut provider = String::new();
    let mut model_source = String::new();
    let mut request_modified = decision.request_modified;
    let mut rewrite_model: Option<String> = None;
    let active_plan = match &plan {
        Some(RouteOutcome::Route(plan)) => {
            if apply_route_plan(
                plan,
                adapter,
                &mut target,
                &mut use_tls,
                &mut provider,
                &mut model_source,
                &mut headers,
                &mut path_and_query,
            ) {
                request_modified = true;
            }
            rewrite_model = (adapter != Some(crate::llm::AdapterKind::Gemini))
                .then(|| plan.model.clone());
            Some(plan.as_ref())
        }
        _ => None,
    };

    let traffic_normal =
        deps.policy.traffic_mode() == qioqio_contract::GlobalTrafficMode::NormalRouting;
    let mut mw_body_override: Option<Bytes> = None;
    if traffic_normal
        && let (Some(mw_pipe), Some(snap)) = (deps.middleware.as_ref(), mw_snap.as_ref())
    {
        let mw_out = mw_pipe
            .apply_request(
                snap,
                adapter,
                &mut headers,
                inspected.memory_bytes().map(AsRef::as_ref),
            )
            .await;
        request.middleware_trace = mw_out.trace;
        if mw_out.headers_modified {
            request_modified = true;
        }
        if let Some((status, reason)) = mw_out.rejected {
            emit_hook(
                deps,
                GatewayHookEvent::RequestFailed,
                connection_id,
                json!({"status": status.as_u16(), "reason": &reason}),
            )
            .await;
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
                orig_len,
                &request,
                Some(&provider),
                FlowOutcome::Rejected,
                status.as_u16(),
                None,
                None,
                &reason,
            );
            return text_response(status, &reason, true);
        }
        if let Some(mut mw_bytes) = mw_out.body_bytes {
            let alias_applied = request
                .middleware_trace
                .iter()
                .any(|t| t.kind == MiddlewareKind::ModelAlias && t.modified);
            if !alias_applied && let Some(ref rm) = rewrite_model {
                let scan = crate::json_model::scan_bytes(&mw_bytes);
                if let Some(re_model) = crate::json_model::rewrite_model_bytes(&mw_bytes, &scan, rm)
                {
                    mw_bytes = re_model;
                }
            }
            mw_body_override = Some(mw_bytes);
            request_modified = true;
        }
    }

    // 在请求开始时快照 Agent 对应的实验性 BabelTele 模式，确保配置变更不影响在途请求。
    let bt_mode = if traffic_normal && decision.to_gateway() {
        deps.babeltele
            .as_ref()
            .map_or(BabelTeleMode::Off, |opt| opt.mode_for(identity))
    } else {
        BabelTeleMode::Off
    };

    struct ModeBDecodeContext {
        optimizer: Arc<BabelTeleContextOptimizer>,
        adapter_kind: AdapterKind,
        model: String,
        user_language: UserLanguage,
        target: UpstreamDecoderTarget,
    }

    let mut babel_tele_metrics: Option<BabelTeleMetrics> = None;
    let mut mode_b_ctx: Option<ModeBDecodeContext> = None;

    let (mut out_body, mut out_len, mut body_rewritten, enhance_candidate) = if bt_mode
        != BabelTeleMode::Off
        && let Some(optimizer) = deps.babeltele.as_ref()
        && let Some(adapter_kind) = adapter
    {
        let effective_model = rewrite_model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or(&original_model)
            .to_string();
        if let Some(raw_bytes) = mw_body_override
            .as_deref()
            .or_else(|| inspected.memory_bytes().map(AsRef::as_ref))
        {
            // 为 LLM Compressor 与 Mode B Decoder 复用直连上游目标（绝不递归走 Gateway）。
            let mut llm_target_opt =
                if matches!(bt_mode, BabelTeleMode::Direct | BabelTeleMode::Decoder) {
                    let mut helper_headers = headers.clone();
                    sanitize_request_headers(&mut helper_headers);
                    Some(UpstreamDecoderTarget {
                        authority: target.clone(),
                        use_tls,
                        path_and_query: path_and_query.clone(),
                        headers: helper_headers,
                        upstream: Arc::clone(&deps.upstream),
                        upstream_tls: Arc::clone(&deps.upstream_tls),
                        handshake_timeout: config.timeouts.mitm_handshake,
                        local_service_ports: config.local_service_ports(),
                        fallback_non_reasoning_model: None,
                    })
                } else {
                    None
                };
            let opt = optimizer
                .optimize_request_with_mode(
                    adapter_kind,
                    bt_mode,
                    raw_bytes,
                    &effective_model,
                    rewrite_model.as_deref(),
                    None,
                    llm_target_opt.clone(),
                )
                .await;
            babel_tele_metrics = Some(opt.metrics);
            if opt.decoder_eligible
                && let Some(dec_target) = llm_target_opt.take()
            {
                // 请求未压缩响应，保证 SSE/JSON 可解析；若上游仍回压缩流，响应侧安全跳过。
                headers.insert(
                    http::header::ACCEPT_ENCODING,
                    HeaderValue::from_static("identity"),
                );
                mode_b_ctx = Some(ModeBDecodeContext {
                    optimizer: Arc::clone(optimizer),
                    adapter_kind,
                    model: effective_model,
                    user_language: opt.user_language,
                    target: dec_target,
                });
            }
            if let Some(modified_bytes) = opt.modified_body {
                let len = modified_bytes.len() as u64;
                let body = full_body(modified_bytes.clone());
                (body, len, true, Some(Bytes::from(modified_bytes)))
            } else if let Some(mw_bytes) = mw_body_override {
                let len = mw_bytes.len() as u64;
                (full_body(mw_bytes.clone()), len, true, Some(mw_bytes))
            } else {
                let cap = inspected
                    .memory_bytes()
                    .map(|b| Bytes::copy_from_slice(b.as_ref()));
                let (b, l, r) = inspected.into_forward_body(rewrite_model.as_deref());
                (b, l, r, cap)
            }
        } else {
            babel_tele_metrics = Some(BabelTeleMetrics {
                mode: bt_mode,
                compression_backend: optimizer.options().compression_backend,
                effective_mode: "skipped".to_string(),
                skipped_segments: 1,
                skip_reasons: vec![SkipReason::SpilledLargePayload.code().to_string()],
                compressor_status: "not_applicable".to_string(),
                decoder_status: "not_applicable".to_string(),
                ..BabelTeleMetrics::default()
            });
            let (b, l, r) = inspected.into_forward_body(rewrite_model.as_deref());
            (b, l, r, None)
        }
    } else if let Some(mw_bytes) = mw_body_override {
        let len = mw_bytes.len() as u64;
        (full_body(mw_bytes.clone()), len, true, Some(mw_bytes))
    } else {
        let cap = inspected
            .memory_bytes()
            .map(|b| Bytes::copy_from_slice(b.as_ref()));
        let (b, l, r) = inspected.into_forward_body(rewrite_model.as_deref());
        (b, l, r, cap)
    };

    let mut prepared_cap_loop = None;
    if mode_b_ctx.is_none()
        && let Some(raw_cap) = enhance_candidate.as_deref()
        && let Some((enhanced_bytes, params)) =
            crate::tool_loop::try_prepare_enhancement_with_custom(
                deps.capability_bridge.as_ref(),
                traffic_normal,
                decision.to_gateway(),
                identity,
                header_provenance.origin_host.as_deref(),
                header_provenance.referer_host.as_deref(),
                origin.host(),
                origin.port(),
                &path,
                &req_method(&method),
                &headers,
                raw_cap,
                &session_key,
                Some(deps.policy.custom_protocols().as_ref()),
            )
    {
        headers.insert(
            http::header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        out_len = enhanced_bytes.len() as u64;
        out_body = full_body(enhanced_bytes.clone());
        body_rewritten = true;
        prepared_cap_loop = Some((enhanced_bytes, params));
    }

    if body_rewritten {
        request_modified = true;
        headers.remove(http::header::TRANSFER_ENCODING);
        if let Ok(len_value) = HeaderValue::from_str(&out_len.to_string()) {
            headers.insert(http::header::CONTENT_LENGTH, len_value);
        }
    }

    let cap_loop_ctx =
        prepared_cap_loop.map(
            |(enhanced_bytes, params)| crate::tool_loop::CapabilityLoopContext {
                bridge: params.bridge,
                adapter_id: params.adapter_id,
                origin_host: origin.host().to_string(),
                session_id: params.session_id,
                agent_id: params.agent_id,
                site_domain: params.site_domain,
                current_req_body: enhanced_bytes,
                req_headers: headers.clone(),
                method: req_method(&method),
                target: target.clone(),
                use_tls,
                path_and_query: path_and_query.clone(),
                handshake_timeout: config.timeouts.mitm_handshake,
                provider: provider.clone(),
                endpoint_id: decision.endpoint_id.clone().unwrap_or_default(),
                upstream: Arc::clone(&deps.upstream),
                upstream_tls: Arc::clone(&deps.upstream_tls),
                egress: deps.egress.clone(),
                fingerprints: deps.fingerprints.clone(),
                connection_id: connection_id.to_string(),
                custom_protocols: Some(deps.policy.custom_protocols()),
            },
        );

    request.dev = finalize_dev_upstream(
        request.dev,
        &headers,
        use_tls,
        &target,
        path_and_query.as_ref(),
        dev_query.as_deref(),
        redact,
    );

    let spec = crate::forward::ForwardSpec {
        method: req_method(&method),
        path_and_query: path_and_query.as_ref(),
        headers,
        body: out_body,
        authority: &target,
        use_tls,
        upstream: &deps.upstream,
        tls: Some(&deps.upstream_tls),
        handshake_timeout: config.timeouts.mitm_handshake,
    };
    let egress_target = EgressTarget {
        provider: &provider,
        endpoint_id: decision.endpoint_id.as_deref().unwrap_or(""),
        host: target.host(),
        port: target.port(),
    };

    emit_hook(
        deps,
        GatewayHookEvent::UpstreamBeforeSend,
        connection_id,
        json!({"target": target.authority_value(), "provider": &provider}),
    )
    .await;

    // 提交上游（此后绝不重试/换 provider——fallback 只发生在提交前）。
    let started = Instant::now();
    let EgressForwardResult {
        response: forwarded,
        egress_tls_profile,
    } = dispatch_forward(deps, connection_id, spec, egress_target).await;
    request.egress_tls_profile = egress_tls_profile;
    let mut response = match forwarded {
        Ok(response) => {
            if let (Some(llm), Some(rp)) = (deps.llm.as_ref(), active_plan) {
                llm.on_upstream_result(
                    rp,
                    Some(response.status().as_u16()),
                    started.elapsed().as_secs_f64() * 1000.0,
                    false,
                );
            }
            response
        }
        Err(err) => {
            if let (Some(llm), Some(rp)) = (deps.llm.as_ref(), active_plan) {
                llm.on_upstream_result(
                    rp,
                    Some(err.status().as_u16()),
                    started.elapsed().as_secs_f64() * 1000.0,
                    true,
                );
            }
            emit_upstream_error(&deps.sink, connection_id, origin, &err);
            emit_hook(
                deps,
                GatewayHookEvent::RequestFailed,
                connection_id,
                json!({"status": err.status().as_u16(), "detail": err.detail()}),
            )
            .await;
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
                out_len,
                &request,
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

    emit_hook(
        deps,
        GatewayHookEvent::UpstreamHeaders,
        connection_id,
        json!({"status": response.status().as_u16()}),
    )
    .await;
    if let (Some(mw_pipe), Some(snap)) = (deps.middleware.as_ref(), mw_snap.as_ref()) {
        request
            .middleware_trace
            .extend(mw_pipe.apply_response_headers(snap, response.headers_mut()));
    }

    if let Some(dctx) = mode_b_ctx {
        let is_compressed_encoding = response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|enc| {
                let norm = enc.trim().to_ascii_lowercase();
                !norm.is_empty() && norm != "identity"
            });
        if response.status().is_success() && !is_compressed_encoding {
            return finish_mode_b_response(
                deps,
                config,
                response,
                connection_id,
                &decision,
                identity,
                origin,
                &method,
                &path,
                &original_model,
                adapter_name,
                out_len,
                request,
                provider,
                model_source,
                request_modified,
                started,
                redact,
                babel_tele_metrics.unwrap_or_default(),
                dctx.optimizer,
                dctx.adapter_kind,
                &dctx.model,
                dctx.user_language,
                dctx.target,
            )
            .await;
        }
        if let Some(ref mut m) = babel_tele_metrics {
            m.effective_mode = "decoder_skipped".to_string();
            m.decoder_status = "skipped".to_string();
            m.decoder_reason = Some(if !response.status().is_success() {
                format!("upstream_status_{}", response.status().as_u16())
            } else {
                "compressed_response_encoding".to_string()
            });
        }
    }

    if let Some(cctx) = cap_loop_ctx {
        response = crate::tool_loop::maybe_run_tool_loop(cctx, response).await;
    }

    finish_tapped_response(
        deps,
        config,
        response,
        connection_id,
        &decision,
        identity,
        origin,
        &method,
        &path,
        &original_model,
        adapter_name,
        adapter,
        out_len,
        request,
        provider,
        model_source,
        request_modified,
        started,
        redact,
        None,
        babel_tele_metrics,
    )
}

async fn dispatch_forward<'a>(
    deps: &MitmDeps,
    connection_id: &str,
    spec: crate::forward::ForwardSpec<'a>,
    egress_target: EgressTarget<'a>,
) -> EgressForwardResult {
    if let Some(egress) = &deps.egress {
        let observed = deps
            .fingerprints
            .as_ref()
            .and_then(|store| store.get(connection_id));
        egress
            .forward_with_ingress(spec, egress_target, observed.as_ref())
            .await
    } else {
        EgressForwardResult {
            response: forward_request(spec).await,
            egress_tls_profile: None,
        }
    }
}

fn classify_client_tls_failure(detail: &str) -> &'static str {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("unknown ca")
        || lower.contains("certificate unknown")
        || lower.contains("bad certificate")
        || lower.contains("access denied")
        || lower.contains("alert")
        || lower.contains("unexpected eof")
    {
        "client_rejected_ca_or_pinned"
    } else if lower.contains("protocol version") || lower.contains("unsupported") {
        "unsupported_tls_version"
    } else if lower.contains("timeout") {
        "handshake_timeout"
    } else {
        "tls_handshake_error"
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_route_plan(
    plan: &RoutePlan,
    adapter: Option<crate::llm::AdapterKind>,
    target: &mut Authority,
    use_tls: &mut bool,
    provider: &mut String,
    model_source: &mut String,
    headers: &mut HeaderMap,
    path_and_query: &mut Option<http::uri::PathAndQuery>,
) -> bool {
    *target = plan.authority.clone();
    *use_tls = plan.use_tls;
    *provider = plan.provider.clone();
    *model_source = plan.model_source.clone();
    // Host 换 provider；原 Authorization / x-api-key / x-goog-api-key 与 ?key= 一律剥离
    // （绝不能把 origin 凭据带给其他 host）；按协议注入 provider 凭据。
    if let Ok(host_value) = HeaderValue::from_str(&target.authority_value()) {
        headers.insert(http::header::HOST, host_value);
    }
    headers.remove(http::header::AUTHORIZATION);
    headers.remove("x-api-key");
    headers.remove("x-goog-api-key");
    if let Some(auth) = &plan.authorization
        && let Ok(value) = HeaderValue::from_str(auth)
    {
        headers.insert(http::header::AUTHORIZATION, value);
    }
    if let Some((hdr_name, hdr_val)) = &plan.api_key_header
        && let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(hdr_name.as_bytes()),
            HeaderValue::from_str(hdr_val),
        )
    {
        headers.insert(name, value);
    }
    if let Some(ver) = &plan.anthropic_version
        && !headers.contains_key("anthropic-version")
        && let Ok(value) = HeaderValue::from_str(ver)
    {
        headers.insert(
            http::header::HeaderName::from_static("anthropic-version"),
            value,
        );
    }

    let mut path_modified = false;
    let stripped_pq = strip_credential_query_params(path_and_query.as_ref());
    if let Some(ref pq) = stripped_pq
        && adapter == Some(crate::llm::AdapterKind::Gemini)
        && !plan.model.trim().is_empty()
        && let Some(rewritten_path) =
            crate::llm::protocol::rewrite_gemini_path_model(pq.path(), &plan.model)
    {
        if rewritten_path != pq.path() {
            path_modified = true;
        }
        let next_str = match pq.query() {
            Some(q) if !q.is_empty() => format!("{rewritten_path}?{q}"),
            _ => rewritten_path,
        };
        if let Ok(next_pq) = http::uri::PathAndQuery::try_from(next_str.as_str()) {
            *path_and_query = join_path_and_query(&plan.base_path, Some(&next_pq));
            return path_modified;
        }
    }
    *path_and_query = join_path_and_query(&plan.base_path, stripped_pq.as_ref());
    path_modified
}

fn strip_credential_query_params(
    path_and_query: Option<&http::uri::PathAndQuery>,
) -> Option<http::uri::PathAndQuery> {
    let pq = path_and_query?;
    let Some(query) = pq.query() else {
        return Some(pq.clone());
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or("");
            !name.eq_ignore_ascii_case("key") && !name.eq_ignore_ascii_case("api_key")
        })
        .collect();
    if kept.len() == query.split('&').count() {
        return Some(pq.clone());
    }
    let next = if kept.is_empty() {
        pq.path().to_string()
    } else {
        format!("{}?{}", pq.path(), kept.join("&"))
    };
    http::uri::PathAndQuery::try_from(next.as_str())
        .ok()
        .or_else(|| Some(pq.clone()))
}

fn finalize_dev_upstream(
    dev: Option<DevCapture>,
    headers: &HeaderMap,
    use_tls: bool,
    target: &Authority,
    path_and_query: Option<&http::uri::PathAndQuery>,
    dev_query: Option<&str>,
    redact: bool,
) -> Option<DevCapture> {
    dev.map(|mut dev| {
        let mut sent = headers.clone();
        sanitize_request_headers(&mut sent);
        dev.upstream_url = format!(
            "{}://{}{}{}",
            if use_tls { "https" } else { "http" },
            target.authority_value(),
            path_and_query.map(http::uri::PathAndQuery::path).unwrap_or("/"),
            dev_query
                .map(|query| format!("?{query}"))
                .unwrap_or_default(),
        );
        dev.upstream_request_headers = capture_headers(&sent, redact);
        dev
    })
}

#[allow(clippy::too_many_arguments)]
fn finish_tapped_response(
    deps: &Arc<MitmDeps>,
    config: &Arc<GatewayConfig>,
    response: http::Response<BoxBody>,
    connection_id: &str,
    decision: &qioqio_contract::PolicyDecision,
    identity: &AppIdentity,
    origin: &Authority,
    method: &str,
    path: &str,
    original_model: &str,
    adapter_name: &str,
    adapter: Option<crate::llm::AdapterKind>,
    bytes_to_upstream: u64,
    request: RequestCapture,
    provider: String,
    model_source: String,
    request_modified: bool,
    started: Instant,
    redact: bool,
    request_tap: Option<Arc<RequestTapState>>,
    babel_tele: Option<BabelTeleMetrics>,
) -> http::Response<BoxBody> {
    let (parts, body) = response.into_parts();
    let content_type = parts
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if let Some(flow) = &deps.flow {
        let mut base = base_flow_record(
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
        base.request_body = request.body;
        base.request_content_type = request.content_type;
        base.request_body_truncated = request.truncated;
        base.request_binary_omitted = request.binary_omitted;
        base.dev = request.dev;
        base.origin_host = request.origin_host;
        base.referer_host = request.referer_host;
        base.user_agent_family = request.user_agent_family;
        base.ingress_tls = deps
            .fingerprints
            .as_ref()
            .and_then(|s| s.get(connection_id));
        base.egress_tls_profile = request.egress_tls_profile;
        if let Some(dev) = base.dev.as_mut() {
            // 上游响应头（forward 已剥 hop-by-hop；即回给客户端的端到端头）。
            dev.response_headers = capture_headers(&parts.headers, redact);
        }
        base.provider = provider;
        base.model_source = model_source;
        base.request_modified = request_modified || decision.request_modified;
        base.fallback = decision.fallback.clone();
        base.babel_tele = babel_tele;
        base.middleware_trace = request.middleware_trace;
        base.upstream_path = Some(deps.upstream.route().display());
        base.upstream_epoch = Some(deps.upstream.epoch());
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
                request_tap,
                hooks: deps.hooks.clone(),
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

/// Mode B 响应收集 + BT-Decoder 解码 + 原生协议（JSON / SSE）重建。
/// 绝不把 Decoder 普通文本直接伪装成 SSE，绝不静默泄漏 `#BT` 文本给客户端。
#[allow(clippy::too_many_arguments)]
async fn finish_mode_b_response(
    deps: &Arc<MitmDeps>,
    config: &Arc<GatewayConfig>,
    response: http::Response<BoxBody>,
    connection_id: &str,
    decision: &qioqio_contract::PolicyDecision,
    identity: &AppIdentity,
    origin: &Authority,
    method: &str,
    path: &str,
    original_model: &str,
    adapter_name: &str,
    bytes_to_upstream: u64,
    mut request: RequestCapture,
    provider: String,
    model_source: String,
    request_modified: bool,
    started: Instant,
    redact: bool,
    mut metrics: BabelTeleMetrics,
    optimizer: Arc<BabelTeleContextOptimizer>,
    adapter_kind: AdapterKind,
    effective_model: &str,
    user_language: UserLanguage,
    upstream_target: UpstreamDecoderTarget,
) -> http::Response<BoxBody> {
    let (mut parts, mut body) = response.into_parts();
    let status = parts.status.as_u16();
    let content_type = parts
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let is_sse = content_type
        .as_deref()
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if let Some(dev) = request.dev.as_mut() {
        dev.response_headers = capture_headers(&parts.headers, redact);
    }

    let mut raw_buf = Vec::new();
    let mut ttft: Option<Instant> = None;
    let mut first_event: Option<Instant> = None;
    let mut sse_probe = SseDecoder::new(DEFAULT_MAX_EVENT_BYTES);

    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => {
                if let Some(data) = frame.data_ref()
                    && !data.is_empty()
                {
                    let now = Instant::now();
                    if ttft.is_none() {
                        ttft = Some(now);
                    }
                    if is_sse
                        && first_event.is_none()
                        && let Ok(events) = sse_probe.push(data)
                        && !events.is_empty()
                    {
                        first_event = Some(now);
                    }
                    if raw_buf.len().saturating_add(data.len()) > MAX_MODE_B_RESPONSE_BYTES {
                        metrics.effective_mode = "decoder_error".to_string();
                        metrics.decoder_status = "failed".to_string();
                        metrics.decoder_reason =
                            Some("upstream response exceeded Mode B 16 MiB buffer limit".into());
                        let mut acc = UsageAccumulator::new();
                        if !is_sse
                            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw_buf)
                        {
                            let _ = adapter_kind.parse_usage_json(&v);
                        } else if is_sse {
                            let mut dec = SseDecoder::new(DEFAULT_MAX_EVENT_BYTES);
                            if let Ok(mut evs) = dec.push(&raw_buf) {
                                evs.extend(dec.finish());
                                for ev in &evs {
                                    adapter_kind.absorb_sse_event(ev, &mut acc);
                                }
                            }
                        }
                        let err_detail = metrics
                            .decoder_reason
                            .clone()
                            .unwrap_or_else(|| "mode B buffer overflow".into());
                        emit_mode_b_flow(
                            deps,
                            config,
                            connection_id,
                            decision,
                            identity,
                            origin,
                            method,
                            path,
                            original_model,
                            adapter_name,
                            bytes_to_upstream,
                            &request,
                            &provider,
                            &model_source,
                            request_modified,
                            status,
                            is_sse,
                            ttft,
                            first_event,
                            started,
                            0,
                            acc.finish(qioqio_contract::UsageQuality::Upstream),
                            FlowOutcome::UpstreamError,
                            &err_detail,
                            None,
                            content_type.clone(),
                            metrics,
                        );
                        return decoder_failure_response(adapter_kind, &err_detail);
                    }
                    raw_buf.extend_from_slice(data);
                }
            }
            Err(err) => {
                let err_detail = format!("upstream body error during Mode B capture: {err}");
                metrics.effective_mode = "decoder_error".to_string();
                metrics.decoder_status = "failed".to_string();
                metrics.decoder_reason = Some(err_detail.clone());
                emit_mode_b_flow(
                    deps,
                    config,
                    connection_id,
                    decision,
                    identity,
                    origin,
                    method,
                    path,
                    original_model,
                    adapter_name,
                    bytes_to_upstream,
                    &request,
                    &provider,
                    &model_source,
                    request_modified,
                    status,
                    is_sse,
                    ttft,
                    first_event,
                    started,
                    0,
                    None,
                    FlowOutcome::UpstreamError,
                    &err_detail,
                    None,
                    content_type.clone(),
                    metrics,
                );
                return text_response(StatusCode::BAD_GATEWAY, &err_detail, true);
            }
        }
    }

    let compressed_upstream = parts
        .headers
        .get(http::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|enc| {
            let trimmed = enc.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("identity")
        });

    let outcome = if compressed_upstream {
        metrics.effective_mode = "decoder_skipped".to_string();
        metrics.decoder_executed = false;
        metrics.decoder_status = "skipped".to_string();
        metrics.decoder_reason = Some("compressed_upstream_response".to_string());
        let main_usage =
            if !is_sse && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw_buf) {
                adapter_kind.parse_usage_json(&v)
            } else {
                None
            };
        ModeBResponseOutcome::Skipped {
            body: raw_buf,
            metrics,
            main_usage,
        }
    } else {
        optimizer
            .decode_response(
                adapter_kind,
                effective_model,
                user_language,
                is_sse,
                &raw_buf,
                metrics,
                None,
                upstream_target,
            )
            .await
    };

    match outcome {
        ModeBResponseOutcome::Decoded {
            body: out_bytes,
            metrics,
            main_usage,
            ..
        }
        | ModeBResponseOutcome::Skipped {
            body: out_bytes,
            metrics,
            main_usage,
        } => {
            let out_len = out_bytes.len() as u64;
            let resp_preview = if config.body_capture.enabled {
                let cap = config.body_capture.max_bytes;
                let text = String::from_utf8_lossy(&out_bytes);
                if out_bytes.len() > cap {
                    let prefix = String::from_utf8_lossy(&out_bytes[..cap]);
                    Some((format!("{prefix}\n…[truncated at {cap} bytes]"), true))
                } else if !text.is_empty() {
                    Some((text.into_owned(), false))
                } else {
                    None
                }
            } else {
                None
            };
            emit_mode_b_flow(
                deps,
                config,
                connection_id,
                decision,
                identity,
                origin,
                method,
                path,
                original_model,
                adapter_name,
                bytes_to_upstream,
                &request,
                &provider,
                &model_source,
                request_modified,
                status,
                is_sse,
                ttft,
                first_event,
                started,
                out_len,
                main_usage,
                FlowOutcome::Completed,
                &format!("babeltele_mode_b: {}", metrics.decoder_status),
                resp_preview,
                content_type.clone(),
                metrics,
            );
            sanitize_response_headers(&mut parts.headers);
            parts.headers.remove(http::header::CONTENT_LENGTH);
            if !is_sse && let Ok(val) = HeaderValue::from_str(&out_len.to_string()) {
                parts.headers.insert(http::header::CONTENT_LENGTH, val);
            }
            http::Response::from_parts(parts, full_body(out_bytes))
        }
        ModeBResponseOutcome::Failed {
            error,
            metrics,
            main_usage,
        } => {
            let err_detail = error.to_string();
            emit_mode_b_flow(
                deps,
                config,
                connection_id,
                decision,
                identity,
                origin,
                method,
                path,
                original_model,
                adapter_name,
                bytes_to_upstream,
                &request,
                &provider,
                &model_source,
                request_modified,
                StatusCode::BAD_GATEWAY.as_u16(),
                is_sse,
                ttft,
                first_event,
                started,
                0,
                main_usage,
                FlowOutcome::UpstreamError,
                &err_detail,
                None,
                content_type.clone(),
                metrics,
            );
            decoder_failure_response(adapter_kind, &err_detail)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_mode_b_flow(
    deps: &Arc<MitmDeps>,
    _config: &Arc<GatewayConfig>,
    connection_id: &str,
    decision: &qioqio_contract::PolicyDecision,
    identity: &AppIdentity,
    origin: &Authority,
    method: &str,
    path: &str,
    original_model: &str,
    adapter_name: &str,
    bytes_to_upstream: u64,
    request: &RequestCapture,
    provider: &str,
    model_source: &str,
    request_modified: bool,
    status: u16,
    streaming: bool,
    ttft: Option<Instant>,
    first_event: Option<Instant>,
    started: Instant,
    bytes_to_client: u64,
    usage: Option<qioqio_contract::Usage>,
    outcome: FlowOutcome,
    detail: &str,
    response_preview: Option<(String, bool)>,
    response_content_type: Option<String>,
    babel_tele: BabelTeleMetrics,
) {
    let Some(flow) = &deps.flow else {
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
    record.provider = provider.to_string();
    record.model_source = model_source.to_string();
    record.request_modified = request_modified || decision.request_modified;
    record.fallback = decision.fallback.clone();
    record.status = status;
    record.streaming = streaming;
    record.ttft_ms = ttft.map(|at| at.duration_since(started).as_millis() as u64);
    record.first_event_ms = first_event.map(|at| at.duration_since(started).as_millis() as u64);
    record.duration_ms = started.elapsed().as_millis() as u64;
    record.bytes_to_client = bytes_to_client;
    record.usage = usage;
    record.outcome = outcome;
    record.detail = detail.to_string();
    record.request_body = request.body.clone();
    record.request_content_type = request.content_type.clone();
    record.request_body_truncated = request.truncated;
    record.request_binary_omitted = request.binary_omitted;
    record.dev = request.dev.clone();
    record.origin_host = request.origin_host.clone();
    record.referer_host = request.referer_host.clone();
    record.user_agent_family = request.user_agent_family.clone();
    record.response_content_type = normalized_mime(response_content_type.as_deref());
    if let Some((resp_body, truncated)) = response_preview {
        record.response_body = Some(resp_body);
        record.response_body_truncated = truncated;
    }
    record.babel_tele = Some(babel_tele);
    record.ingress_tls = deps
        .fingerprints
        .as_ref()
        .and_then(|s| s.get(connection_id));
    record.egress_tls_profile = request.egress_tls_profile.clone();
    record.middleware_trace = request.middleware_trace.clone();
    record.upstream_path = Some(deps.upstream.route().display());
    record.upstream_epoch = Some(deps.upstream.epoch());
    flow.record(record);
}

/// 请求侧载荷（body 收集后一次成形）：正文预览（storeBodies/devMode）+
/// 开发模式采集（devMode；route 计划之后补齐上游 URL/上游请求头）。成功行
/// 经 tap `base`、失败行经 [`record_flow`] 落到同一条 FlowRecord。
#[derive(Debug, Clone, Default)]
struct HeaderProvenance {
    origin_host: Option<String>,
    referer_host: Option<String>,
    user_agent_family: Option<String>,
}

fn extract_host_from_header_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return None;
    }
    let host_no_user = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_no_user.starts_with('[') {
        host_no_user
            .split(']')
            .next()
            .map(|h| h.trim_start_matches('['))
            .unwrap_or("")
    } else {
        host_no_user.split(':').next().unwrap_or("")
    }
    .trim()
    .trim_end_matches('.')
    .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn classify_user_agent_family(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let family = if lower.contains("claude-cli") || lower.contains("claude-code") {
        "claude-cli"
    } else if lower.contains("codex") {
        "codex"
    } else if lower.contains("edg/") || lower.contains("edge/") {
        "edge"
    } else if lower.contains("arc/") || lower.contains("arcbrowser") {
        "arc"
    } else if lower.contains("brave") {
        "brave"
    } else if lower.contains("opr/") || lower.contains("opera") {
        "opera"
    } else if lower.contains("vivaldi") {
        "vivaldi"
    } else if lower.contains("firefox/") {
        "firefox"
    } else if lower.contains("chrome/") || lower.contains("crios/") || lower.contains("chromium") {
        "chrome"
    } else if lower.contains("safari/") && !lower.contains("chrome/") {
        "safari"
    } else if lower.contains("curl/") {
        "curl"
    } else if lower.contains("python") || lower.contains("httpx") || lower.contains("aiohttp") {
        "python"
    } else if lower.contains("node") || lower.contains("undici") || lower.contains("axios") {
        "node"
    } else if lower.contains("mozilla/") || lower.contains("webkit/") {
        "browser"
    } else {
        return None;
    };
    Some(family.to_string())
}

fn extract_header_provenance(headers: &HeaderMap) -> HeaderProvenance {
    let origin_host = headers
        .get(http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_host_from_header_value);
    let referer_host = headers
        .get(http::header::REFERER)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_host_from_header_value);
    let user_agent_family = headers
        .get(http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .and_then(classify_user_agent_family);
    HeaderProvenance {
        origin_host,
        referer_host,
        user_agent_family,
    }
}

#[derive(Debug, Clone, Default)]
struct RequestCapture {
    body: Option<String>,
    content_type: Option<String>,
    truncated: bool,
    binary_omitted: bool,
    dev: Option<DevCapture>,
    egress_tls_profile: Option<qioqio_contract::EgressTlsExecutionInfo>,
    middleware_trace: Vec<MiddlewareTraceEntry>,
    origin_host: Option<String>,
    referer_host: Option<String>,
    user_agent_family: Option<String>,
}

impl RequestCapture {
    fn with_provenance(mut self, p: &HeaderProvenance) -> Self {
        self.origin_host.clone_from(&p.origin_host);
        self.referer_host.clone_from(&p.referer_host);
        self.user_agent_family.clone_from(&p.user_agent_family);
        self
    }
}

async fn emit_hook(
    deps: &MitmDeps,
    event: GatewayHookEvent,
    connection_id: &str,
    metadata: serde_json::Value,
) {
    if let Some(hooks) = deps.hooks.as_ref() {
        let _ = hooks.emit(event, connection_id, metadata).await;
    }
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
        identity_source: identity.source,
        identity_confidence: identity.confidence,
        identity_key: crate::flow::identity_key_for_flow(identity),
        client_pid: identity.pid,
        original_model: original_model.to_string(),
        actual_model: decision.actual_model.clone().unwrap_or_default(),
        provider: String::new(),
        fallback: None,
        request_modified: decision.request_modified,
        bytes_to_upstream,
        ..FlowRecord::default()
    }
}

/// 非流式终点的 Flow 记录（错误/拒绝；时序已知）。请求侧载荷
/// （`request`）与成功行同样落盘——501/502 行也能看到完整请求。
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
    request: &RequestCapture,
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
    record.request_body = request.body.clone();
    record.request_content_type = request.content_type.clone();
    record.request_body_truncated = request.truncated;
    record.request_binary_omitted = request.binary_omitted;
    record.dev = request.dev.clone();
    record.origin_host = request.origin_host.clone();
    record.referer_host = request.referer_host.clone();
    record.user_agent_family = request.user_agent_family.clone();
    record.ingress_tls = deps
        .fingerprints
        .as_ref()
        .and_then(|s| s.get(connection_id));
    record.egress_tls_profile = request.egress_tls_profile.clone();
    record.middleware_trace = request.middleware_trace.clone();
    record.upstream_path = Some(deps.upstream.route().display());
    record.upstream_epoch = Some(deps.upstream.epoch());
    flow.record(record);
}

/// WS relay 行的公共字段构造：relay 成功行与 upgrade 失败行共用同一基础，
/// 字段形状（app/session_id/status=101/streaming/决策+trace）按构造保证
/// 一致；outcome/detail/字节计数由调用方按终态覆盖。
struct PrefixedStream<S> {
    prefix: std::io::Cursor<Vec<u8>>,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix: std::io::Cursor::new(prefix),
            inner,
        }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let pos = self.prefix.position() as usize;
        let rem = &self.prefix.get_ref()[pos..];
        if !rem.is_empty() {
            let take = rem.len().min(buf.remaining());
            buf.put_slice(&rem[..take]);
            self.prefix.set_position((pos + take) as u64);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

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
        identity_source: identity.source,
        identity_confidence: identity.confidence,
        identity_key: crate::flow::identity_key_for_flow(identity),
        client_pid: identity.pid,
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
        .body(full_body(Bytes::new()))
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
