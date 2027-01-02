//! Control API（127.0.0.1，默认 18082；端口只来自 `PortsConfig`）。
//!
//! 安全门（plan §5.9）：
//! - Bearer token（0600 token 文件；常量时间比较）；`GET /api/health` 匿名
//!   但有独立限流桶（120/min；认证请求 240/min）；
//! - Host 校验：`127.0.0.1:<port>` / `localhost:<port>` 精确匹配；
//! - Origin 校验：只精确回显 loopback / tauri origin（不用 `*`）；
//! - mutation body ≤ 1 MiB；chunked 拒绝（400）；JSON content-type 强制；
//! - 所有响应带 `X-QioQio-Contract: 1` 头与顶层 `contractVersion` 字段；
//! - 日志/错误绝不包含 token/Authorization/query/body。
//!
//! 契约路由中本阶段未实现的端点一律存在并返回 501 `not_implemented`
//! JSON 信封（不伪装成功）；未知路径 404 `not_found`。例外：
//! `POST /api/takeover` 正式链已接线（t-takeover-apply，Fake/显式注入
//! backend 全链；生产 backend=None 仍 501）；`POST /api/proxy/restore`、
//! `/api/proxy/retake`、`/api/proxy/conflict/resolve` 与 `GET /api/recovery`
//! 已接线（t-takeover-restore ④：restore/retake/resolve 走 platform 事务与
//! CAS；recovery 视图只读 journal，backend=None 也可用）。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use qioqio_contract::{
    AgentKind, ApiError, BabelTeleConfigPatch, ConfigPatch, ConflictAction, DiagnosticLevel,
    DiagnosticsCheckRequest, DiagnosticsCheckResponse, DiagnosticsCheckResult, DryRunInput,
    EgressTlsConfigPatch, EgressTlsConfigSnapshot, HealthState, HealthSummary, InternetHealth,
    LegacyHealth, LegacyHealthStatus, MAX_LOG_STORAGE_LIMIT_MB, MIN_LOG_STORAGE_LIMIT_MB,
    ManualBindingUpsert, NetworkCompatibilitySnapshot, PortConflict, PortViolation, PortsConfig,
    ProxyRestoreResult, QuicInspectRequest, RecoveryEvent, RecoverySnapshot, RequestLog,
    RequestStatus, RequestStrategy, RequestsPage, RuntimePhase, RuntimeStatus, SettingsPatch,
    ShutdownResponse, ShutdownStatus, Strategy, SystemProxyHealth, TakeoverResult,
    TlsCompatibilitySnapshot, True, UpstreamCoexistenceStatus, UpstreamHealth, UpstreamSpec,
    UsageGroupBy, WatchdogHealth, codes,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use qioqio_platform::{
    PlatformError, assert_no_pac_conflict, select_takeover_services, validate_takeover_request,
};

use crate::events::StoredEvent;
use crate::health::HealthSnapshot;
use crate::requests::{RequestFilter, enrich_request_log};
use crate::sse::{SseBody, frame, heartbeat};
use crate::supervisor::{DaemonRuntime, ResolvedPorts};
use crate::token::constant_time_eq;

/// mutation body 上限（1 MiB；plan §5.9）。
const MAX_BODY_BYTES: u64 = 1024 * 1024;

/// 默认诊断检查集（不触发公网探测；`upstream` 仅显式配置时探测）。
const DEFAULT_CHECKS: &[&str] = &["ports", "config_file", "ca", "upstream"];

type BoxBody = http_body_util::combinators::UnsyncBoxBody<Bytes, std::convert::Infallible>;

fn full_body(bytes: Bytes) -> BoxBody {
    Full::new(bytes).map_err(|err| match err {}).boxed_unsync()
}

/// Control API 服务（每连接克隆）。
#[derive(Clone)]
pub struct ControlService {
    /// 共享运行时。
    pub rt: Arc<DaemonRuntime>,
}

impl Service<Request<Incoming>> for ControlService {
    type Response = Response<BoxBody>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let rt = Arc::clone(&self.rt);
        Box::pin(async move { Ok(handle_request(rt, req).await) })
    }
}

/// Control API accept loop（关机时停止 accept；在途连接随进程退出）。
///
/// # Errors
/// accept 失败（listener 关闭等致命 I/O）。
pub async fn run_control_server(rt: Arc<DaemonRuntime>) -> crate::error::Result<()> {
    let service = ControlService {
        rt: Arc::clone(&rt),
    };
    let mut shutdown_rx = rt.shutdown_tx.subscribe();
    loop {
        let accepted = tokio::select! {
            result = rt.control_listener.accept() => result,
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return Ok(());
                }
                continue;
            }
        };
        let (stream, _peer) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                rt.logger
                    .warn("control_accept_failed", json!({"error": err.to_string()}));
                return Err(err.into());
            }
        };
        let svc = service.clone();
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, svc)
                .await;
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthPrincipal {
    Admin,
    ExtensionExec,
    ExtensionApproval,
}

fn is_forbidden_antigravity_value(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
        || lower.starts_with("agy:")
        || lower.ends_with("-agy")
        || lower.ends_with("_agy")
}

fn is_extension_approval_route(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && path
            .strip_prefix("/api/capabilities/approvals/")
            .and_then(|suffix| suffix.strip_suffix("/decide"))
            .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// Only routes used by the paired browser UI; browser credentials never grant management scope.
/// Approval decisions require the dedicated popup-only approval credential (never the exec token).
fn is_scoped_extension_route(method: &Method, path: &str) -> bool {
    match (method, path) {
        (&Method::GET, "/api/capabilities/snapshot" | "/api/capabilities/approvals" | "/api/capabilities/tools/executions") => true,
        (&Method::POST, "/api/capabilities/workspace/pick"
            | "/api/capabilities/skills/load"
            | "/api/capabilities/tools/execute"
            | "/api/capabilities/sessions/cancel"
            | "/api/capabilities/sessions/workspace"
            | "/api/extension/research/tasks/claim") => true,
        (&Method::POST, _) => is_extension_research_complete_path(path),
        _ => false,
    }
}

fn is_extension_research_complete_path(path: &str) -> bool {
    path.strip_prefix("/api/extension/research/tasks/")
        .and_then(|suffix| suffix.strip_suffix("/complete"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

#[cfg(test)]
#[test]
fn browser_credential_scope_excludes_management_routes() {
    assert!(is_scoped_extension_route(&Method::GET, "/api/capabilities/snapshot"));
    assert!(is_scoped_extension_route(&Method::POST, "/api/extension/research/tasks/claim"));
    assert!(is_scoped_extension_route(&Method::POST, "/api/extension/research/tasks/rtask-123/complete"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/extension/research/tasks/a/b/complete"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/applications"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/capabilities/approvals/ap-1/decide"));
    assert!(is_extension_approval_route(&Method::POST, "/api/capabilities/approvals/ap-1/decide"));
    assert!(!is_extension_approval_route(&Method::POST, "/api/capabilities/approvals/a/b/decide"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/v1/research/browser-tasks"));
    assert!(!is_scoped_extension_route(&Method::GET, "/api/v1/research/extension-status"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/capabilities/snapshot"));
    assert!(!is_scoped_extension_route(&Method::POST, "/api/schedules"));
    assert!(!is_scoped_extension_route(&Method::GET, "/api/providers"));
}

/// 请求处理主入口。
async fn handle_request(rt: Arc<DaemonRuntime>, req: Request<Incoming>) -> Response<BoxBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let headers = req.headers().clone();

    // 1. Host 校验（跨站 DNS rebinding / 任意进程打点防护）。判定 fail-closed
    //    （缺失/非 UTF-8/无端口 → false），不匹配即 403 拒绝。
    if !host_check(&rt, headers.get(http::header::HOST)) {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST)
                .with_detail("host header must match the loopback control port"),
            None,
        );
    }

    // 2. Origin / CORS。
    let origin = headers
        .get(http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let origin_allowed = origin.as_deref().is_some_and(origin_allowed);
    if origin.as_deref().is_some_and(|_| !origin_allowed) {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST).with_detail("origin not allowed"),
            None,
        );
    }
    if method == Method::OPTIONS {
        return cors_preflight(origin_allowed, origin.as_deref());
    }

    // 3. 认证（GET /api/health 匿名；extension pair start/poll 严格校验扩展 Origin）+ 限流。
    let is_ext_pair_anon_route = method == Method::POST
        && matches!(path.as_str(), "/api/extension/pair/start" | "/api/extension/pair/poll");
    if is_ext_pair_anon_route && !origin.as_deref().is_some_and(is_extension_origin) {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST)
                .with_detail("extension pairing requires valid browser extension origin"),
            cors_of(origin_allowed, origin.as_deref()),
        );
    }
    let is_v1_proxy_route = path == "/v1/models"
        || path == "/v1/chat/completions"
        || path == "/v1/responses"
        || path == "/v1/messages";
    let anonymous = (path == "/api/health" && method == Method::GET) || is_ext_pair_anon_route;
    let mut principal = AuthPrincipal::Admin;
    if !anonymous {
        let provided = headers
            .get(http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(bearer_token)
            .or_else(|| {
                is_v1_proxy_route.then(|| {
                    headers
                        .get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })?
            });
        let extension_origin = origin.as_deref().filter(|value| is_extension_origin(value));
        let resolved_principal = provided.and_then(|token| match extension_origin {
            Some(origin) => {
                let now_ms = crate::events::now_unix_ms();
                if is_extension_approval_route(&method, &path) {
                    rt.extension_pairing
                        .is_approval_credential_valid(origin, token, now_ms)
                        .then_some(AuthPrincipal::ExtensionApproval)
                } else if is_scoped_extension_route(&method, &path) {
                    rt.extension_pairing
                        .is_scoped_credential_valid(origin, token, now_ms)
                        .then_some(AuthPrincipal::ExtensionExec)
                } else {
                    None
                }
            }
            None => constant_time_eq(token, &rt.token).then_some(AuthPrincipal::Admin),
        });
        let Some(rp) = resolved_principal else {
            rt.logger.warn(
                "auth_rejected",
                json!({"path": path, "has_token": provided.is_some()}),
            );
            return error_response(
                StatusCode::UNAUTHORIZED,
                &ApiError::new(codes::UNAUTHORIZED).with_detail("missing or invalid bearer token"),
                cors_of(origin_allowed, origin.as_deref()),
            );
        };
        principal = rp;
    }
    if !rt.rate_limiter.allow(anonymous) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            &ApiError::new("rate_limited").with_detail("too many requests"),
            cors_of(origin_allowed, origin.as_deref()),
        );
    }

    if is_v1_proxy_route {
        let cors = cors_of(origin_allowed, origin.as_deref());
        return crate::api_proxy::handle_v1_proxy_request(rt, method, path, headers, req, cors)
            .await;
    }

    // 4. mutation body 限制（chunked 拒绝；≤ 1 MiB；JSON content-type）。
    let has_body = matches!(
        method,
        Method::POST | Method::PATCH | Method::PUT | Method::DELETE
    );
    let mut body_json: Option<Value> = None;
    if has_body {
        let chunked = headers
            .get(http::header::TRANSFER_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.to_ascii_lowercase().contains("chunked"));
        if chunked && path != "/api/mcp" {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::BAD_REQUEST)
                    .with_detail("chunked request body is not accepted"),
                cors_of(origin_allowed, origin.as_deref()),
            );
        }
        let is_research_complete =
            method == Method::POST && is_extension_research_complete_path(&path);
        let max_bytes = if is_research_complete {
            crate::research_broker::MAX_COMPLETE_PAYLOAD_BYTES as u64
        } else {
            MAX_BODY_BYTES
        };
        let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        let limited = Limited::new(req.into_body(), limit);
        let collected = match limited.collect().await {
            Ok(collected) => collected,
            Err(_) => {
                let detail = if is_research_complete {
                    "request body exceeds 4 MiB limit"
                } else {
                    "request body exceeds 1 MiB limit"
                };
                return error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &ApiError::new(codes::BAD_REQUEST).with_detail(detail),
                    cors_of(origin_allowed, origin.as_deref()),
                );
            }
        };
        let bytes = collected.to_bytes();
        // 无 body 的 mutation（如 POST /api/shutdown）不要求 content-type；
        // 有 body 时强制 application/json。
        if !bytes.is_empty() {
            let content_type = headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let content_type_ok = content_type
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
            if !content_type_ok {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &ApiError::new(codes::BAD_REQUEST)
                        .with_detail("mutations with a body require application/json"),
                    cors_of(origin_allowed, origin.as_deref()),
                );
            }
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) => body_json = Some(value),
                Err(err) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &ApiError::new(codes::BAD_REQUEST)
                            .with_detail(format!("invalid JSON body: {err}")),
                        cors_of(origin_allowed, origin.as_deref()),
                    );
                }
            }
        }
    }

    // 5. 路由分发。
    let cors = cors_of(origin_allowed, origin.as_deref());
    route(
        &rt,
        &method,
        &path,
        query.as_deref(),
        &headers,
        body_json,
        cors,
        principal,
    )
    .await
}

fn is_valid_chrome_extension_origin(origin: &str) -> bool {
    let Some(id) = origin.strip_prefix("chrome-extension://") else {
        return false;
    };
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'a'..=b'p'))
}

fn is_valid_moz_extension_origin(origin: &str) -> bool {
    let Some(uuid) = origin.strip_prefix("moz-extension://") else {
        return false;
    };
    let bytes = uuid.as_bytes();
    bytes.len() == 36
        && bytes
            .iter()
            .enumerate()
            .all(|(i, &b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
}

fn is_extension_origin(origin: &str) -> bool {
    is_valid_chrome_extension_origin(origin) || is_valid_moz_extension_origin(origin)
}

fn origin_allowed(origin: &str) -> bool {
    origin == "tauri://localhost"
        || origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("http://localhost:")
        || origin.starts_with("http://[::1]:")
        || is_extension_origin(origin)
}

fn cors_of(allowed: bool, origin: Option<&str>) -> Option<Vec<(&'static str, String)>> {
    if allowed {
        let mut headers = vec![("Vary", "Origin".to_string())];
        if let Some(value) = origin {
            headers.push(("Access-Control-Allow-Origin", value.to_string()));
        }
        Some(headers)
    } else {
        None
    }
}

fn cors_preflight(allowed: bool, origin: Option<&str>) -> Response<BoxBody> {
    let mut builder = Response::builder().status(StatusCode::NO_CONTENT).header(
        qioqio_contract::CONTRACT_HEADER,
        qioqio_contract::CONTRACT_HEADER_VALUE,
    );
    if let Some(value) = allowed.then_some(origin).flatten() {
        builder = builder
            .header("Access-Control-Allow-Origin", value)
            .header("Vary", "Origin")
            .header(
                "Access-Control-Allow-Methods",
                "GET, POST, PATCH, PUT, DELETE, OPTIONS",
            )
            .header(
                "Access-Control-Allow-Headers",
                "Authorization, Content-Type, Last-Event-ID",
            );
    }
    builder.body(full_body(Bytes::new())).unwrap()
}

fn bearer_token(value: &str) -> Option<&str> {
    value
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// Host 头判定（纯函数、无早退）：缺失（None）/ 非 UTF-8 / 无端口 / 端口
/// 不符 / 非 `127.0.0.1`|`localhost` 一律 false（fail-closed）。control 端口
/// 合法下界是 1024（contract ports.rs `MIN_PORT`），无端口 Host 隐含的 80
/// 永不合法，故直接拒绝；listener 是纯 HTTP/1（无 h2 `:authority` 路径）。
/// 主机名大小写敏感、IPv6 字面量不匹配——维持现状，不扩大放行面。
fn host_header_matches(host: Option<&http::HeaderValue>, expected_port: u16) -> bool {
    host.and_then(|value| value.to_str().ok())
        .and_then(|host| host.rsplit_once(':'))
        .is_some_and(|(host_part, port_part)| {
            matches!(host_part, "127.0.0.1" | "localhost")
                && port_part
                    .parse::<u16>()
                    .is_ok_and(|port| port == expected_port)
        })
}

/// 请求门第一步：Host 不匹配即拒绝（跨站 DNS rebinding / 任意进程打点防护）。
fn host_check(rt: &Arc<DaemonRuntime>, host: Option<&http::HeaderValue>) -> bool {
    host_header_matches(host, rt.control_port.load(Ordering::SeqCst))
}

/// JSON 响应（`X-QioQio-Contract` 头 + 顶层 `contractVersion` 注入）。
fn json_response(
    status: StatusCode,
    mut body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    if let Value::Object(map) = &mut body {
        map.insert(
            "contractVersion".to_string(),
            Value::from(qioqio_contract::CONTRACT_VERSION),
        );
    }
    respond_with(status, body, cors)
}

fn error_response(
    status: StatusCode,
    error: &ApiError,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    respond_with(
        status,
        serde_json::to_value(error).unwrap_or(Value::Null),
        cors,
    )
}

fn respond_with(
    status: StatusCode,
    body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let mut builder = Response::builder()
        .status(status)
        .header(
            qioqio_contract::CONTRACT_HEADER,
            qioqio_contract::CONTRACT_HEADER_VALUE,
        )
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(cors) = cors {
        for (name, value) in cors {
            builder = builder.header(name, value);
        }
    }
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
    builder.body(full_body(bytes)).unwrap()
}

fn no_content_response(cors: Option<Vec<(&'static str, String)>>) -> Response<BoxBody> {
    let mut builder = Response::builder().status(StatusCode::NO_CONTENT).header(
        qioqio_contract::CONTRACT_HEADER,
        qioqio_contract::CONTRACT_HEADER_VALUE,
    );
    if let Some(cors) = cors {
        for (name, value) in cors {
            builder = builder.header(name, value);
        }
    }
    builder.body(full_body(Bytes::new())).unwrap()
}

fn not_implemented(detail: &str, cors: Option<Vec<(&'static str, String)>>) -> Response<BoxBody> {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        &ApiError::new(codes::NOT_IMPLEMENTED).with_detail(detail.to_string()),
        cors,
    )
}

fn not_found(cors: Option<Vec<(&'static str, String)>>) -> Response<BoxBody> {
    error_response(
        StatusCode::NOT_FOUND,
        &ApiError::not_found("no such control API route"),
        cors,
    )
}

fn bad_request(detail: &str, cors: Option<Vec<(&'static str, String)>>) -> Response<BoxBody> {
    error_response(
        StatusCode::BAD_REQUEST,
        &ApiError::new(codes::BAD_REQUEST).with_detail(detail.to_string()),
        cors,
    )
}

/// 501 路由表（契约 §3 已登记但本阶段未实现的端点；完整清单见
/// docs/implementation/KNOWN-LIMITATIONS.md「Stage 9.3 daemon」小节。
/// 注意 `POST /api/takeover` 与 `POST /api/proxy/restore|retake`、
/// `POST /api/proxy/conflict/resolve`、`GET /api/recovery` 不在此表：
/// 正式链已接线（t-takeover-apply / t-takeover-restore ④），仅 backend
/// 未接线时在入口返回 501）。
fn known_unimplemented(_method: &Method, _path: &str) -> Option<&'static str> {
    None
}

/// 路由分发（已通过认证）。
#[allow(clippy::too_many_arguments)]
async fn route(
    rt: &Arc<DaemonRuntime>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
    principal: AuthPrincipal,
) -> Response<BoxBody> {
    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.first() != Some(&"api") {
        return not_found(cors);
    }
    let rest = &segments[1..];
    match (method, rest) {
        (&Method::GET, ["health"]) => health(rt, cors).await,
        (&Method::GET, ["status"] | ["daemon", "health"]) => {
            let status = runtime_status(rt).await;
            json_response(
                StatusCode::OK,
                serde_json::to_value(status).unwrap_or_default(),
                cors,
            )
        }
        (&Method::GET, ["config"]) => {
            let config = app_config(rt).await;
            json_response(
                StatusCode::OK,
                serde_json::to_value(config).unwrap_or_default(),
                cors,
            )
        }
        (&Method::PATCH, ["config"]) => patch_config(rt, body, cors).await,
        // GET /api/settings：回显持久化 settings（ports/launchAtLogin 从
        // config 拼装）。timeout 已接线 gateway（supervisor 启动快照派生
        // upstream_connect）；PATCH 后需重启 daemon 才生效（见 patch_settings
        // 文档注释与 KNOWN-LIMITATIONS §10）。
        (&Method::GET, ["settings"]) => {
            let settings = app_settings(rt).await;
            json_response(
                StatusCode::OK,
                serde_json::to_value(settings).unwrap_or_default(),
                cors,
            )
        }
        (&Method::PATCH, ["settings"]) => patch_settings(rt, body, cors).await,
        (&Method::POST, ["shutdown"]) => shutdown(rt, cors),
        (&Method::GET, ["events"]) => sse_response(rt, query, headers, cors),
        (&Method::POST, ["diagnostics", "checks"]) | (&Method::GET, ["diagnostics", "checks"]) => {
            diagnostics_checks(rt, body, cors).await
        }
        (&Method::GET, ["diagnostics", "events"]) => json_response(
            StatusCode::OK,
            Value::Array(
                rt.diagnostics
                    .query(query_u32(query, "limit", 50), None)
                    .into_iter()
                    .map(|event| serde_json::to_value(event).unwrap_or_default())
                    .collect(),
            ),
            cors,
        ),
        (&Method::GET, ["requests"]) => requests(rt, query, cors),
        (&Method::GET, ["requests", id]) => request_detail(rt, id, cors),
        (&Method::GET, ["usage"]) => usage(rt, query, cors),
        (&Method::GET, ["sessions"]) => sessions_list(rt, query, cors),
        (&Method::GET, ["sessions", id]) => session_detail(rt, id, cors),
        (&Method::GET, ["storage"]) => json_response(
            StatusCode::OK,
            serde_json::to_value(rt.requests.storage_stats()).unwrap_or_default(),
            cors,
        ),
        (&Method::POST, ["storage", "clear-media"]) => json_response(
            StatusCode::OK,
            serde_json::to_value(rt.requests.clear_media()).unwrap_or_default(),
            cors,
        ),
        (&Method::POST, ["storage", "clear-bodies"]) => json_response(
            StatusCode::OK,
            serde_json::to_value(rt.requests.clear_bodies()).unwrap_or_default(),
            cors,
        ),
        (&Method::POST, ["storage", "clear-all"]) => json_response(
            StatusCode::OK,
            serde_json::to_value(rt.requests.clear_all()).unwrap_or_default(),
            cors,
        ),
        (&Method::GET, ["storage", "media", sha256]) => storage_media(rt, sha256, cors),
        (&Method::GET, ["discovery"]) => discovery_list(rt, cors),
        (&Method::POST, ["applications"]) => create_application(rt, body, cors),
        (&Method::GET, ["applications", id]) => get_application(rt, id, cors),
        (&Method::PATCH, ["applications", id]) => patch_application(rt, id, body, cors),
        (&Method::DELETE, ["applications", id]) => delete_application(rt, id, cors),
        (&Method::POST, ["applications", id, "profile"]) => {
            apply_application_profile(rt, id, body, cors)
        }
        (&Method::GET, ["agents", "templates"]) => list_agent_templates(rt, cors),
        (&Method::GET, ["agents", "observed-sites"]) => list_observed_sites_handler(rt, cors),
        (&Method::POST, ["agents", "observed-sites", "ignore"]) => {
            ignore_observed_site_handler(rt, body, cors)
        }
        (&Method::POST, ["agents", "inspect-path"]) => inspect_agent_path_handler(rt, body, cors),
        (&Method::GET, ["agents", "unknown"]) => unknown_agents_list(rt, cors),
        (&Method::POST, ["agents", "unknown", id, "ignore"]) => {
            ignore_unknown_agent(rt, id, body, cors)
        }
        (&Method::POST, ["agents", "unknown", id, "convert"]) => {
            convert_unknown_agent(rt, id, body, cors)
        }
        (&Method::GET, ["agents", "profiles"]) => list_agent_profiles(rt, cors),
        (&Method::POST, ["agents", "profiles"]) => upsert_agent_profile(rt, body, cors),
        (&Method::DELETE, ["agents", "profiles", id]) => delete_agent_profile(rt, id, cors),
        (&Method::GET, ["launch"]) => launch_list(rt, cors),
        (&Method::POST, ["launch"]) => launch_start(rt, body, cors).await,
        (&Method::GET, ["launch", id]) => launch_get(rt, id, cors),
        (&Method::POST, ["launch", id, "stop"]) => launch_stop(rt, id, cors),
        (&Method::GET, ["policy"]) => policy_snapshot(rt, cors),
        (&Method::GET, ["endpoints"]) => list_endpoints_handler(rt, cors),
        (&Method::PUT, ["endpoints"]) => put_endpoints_handler(rt, body, cors),
        (&Method::POST, ["endpoints"]) => create_endpoint_handler(rt, body, cors),
        (&Method::PATCH, ["endpoints", id]) => patch_endpoint_handler(rt, id, body, cors),
        (&Method::DELETE, ["endpoints", id]) => delete_endpoint_handler(rt, id, cors),
        (&Method::GET, ["custom-protocols"]) => list_custom_protocols_handler(rt, cors),
        (&Method::POST, ["custom-protocols"]) => upsert_custom_protocol_handler(rt, body, cors),
        (&Method::POST, ["custom-protocols", "import"]) => {
            import_custom_protocols_handler(rt, body, cors)
        }
        (&Method::DELETE, ["custom-protocols", id]) => {
            delete_custom_protocol_handler(rt, id, query, cors)
        }
        (&Method::GET, ["bypass"]) => list_bypass_handler(rt, cors),
        (&Method::PUT, ["bypass"]) => put_bypass_handler(rt, body, cors),
        (&Method::POST, ["bypass"]) => create_bypass_handler(rt, body, cors),
        (&Method::PATCH, ["bypass", id]) => patch_bypass_handler(rt, id, body, cors),
        (&Method::DELETE, ["bypass", id]) => delete_bypass_handler(rt, id, cors),
        (&Method::GET, ["rules"]) => {
            let hits = rt.requests.rule_hit_stats_24h(crate::events::now_unix_ms());
            json_response(
                StatusCode::OK,
                json!({ "rules": crate::routing::list_canonical_rules_with_hits(&rt.plane, &hits) }),
                cors,
            )
        }
        (&Method::POST, ["rules"]) => create_rule_handler(rt, body, cors),
        (&Method::PATCH, ["rules", id]) => patch_rule_handler(rt, id, body, cors),
        (&Method::DELETE, ["rules", id]) => delete_rule_handler(rt, id, cors),
        (&Method::POST, ["rules", "reorder"]) => reorder_rules_handler(rt, body, cors),
        (&Method::POST, ["rules", "dry-run"]) => dry_run(rt, body, cors).await,
        (&Method::GET, ["routing", "groups"]) => list_routing_groups_handler(rt, cors),
        (&Method::POST, ["routing", "groups"]) => create_routing_group_handler(rt, body, cors),
        (&Method::PATCH, ["routing", "groups", id]) => {
            patch_routing_group_handler(rt, id, body, cors)
        }
        (&Method::DELETE, ["routing", "groups", id]) => {
            delete_routing_group_handler(rt, id, query, cors)
        }
        (&Method::GET, ["routing", "intent"]) => get_intent_routing_handler(rt, cors),
        (&Method::PUT, ["routing", "intent"]) => put_intent_routing_handler(rt, body, cors),
        (&Method::POST, ["routing", "explain"]) => explain_routing_handler(rt, body, cors).await,
        (&Method::GET, ["routing", "health"]) => routing_health_handler(rt, query, cors),
        (&Method::POST, ["routing", "sessions", "clear"]) => {
            clear_routing_sessions_handler(rt, body, cors)
        }
        (&Method::POST, ["routing", "simulate-failover"]) => {
            simulate_failover_handler(rt, body, cors)
        }
        (&Method::GET, ["middleware"]) => list_middleware_handler(rt, cors),
        (&Method::POST, ["middleware"]) => upsert_middleware_handler(rt, body, cors),
        (&Method::POST, ["middleware", "reorder"]) => reorder_middleware_handler(rt, body, cors),
        (&Method::POST, ["middleware", "preview"]) => {
            preview_middleware_handler(rt, body, cors).await
        }
        (&Method::PATCH, ["middleware", id]) => patch_middleware_handler(rt, id, body, cors),
        (&Method::DELETE, ["middleware", id]) => delete_middleware_handler(rt, id, cors),
        (&Method::GET, ["hooks"]) => list_hooks_handler(rt, cors),
        (&Method::POST, ["hooks"]) => upsert_hook_handler(rt, body, cors),
        (&Method::POST, ["hooks", "test"]) => test_hook_handler(rt, body, cors).await,
        (&Method::PATCH, ["hooks", id]) => patch_hook_handler(rt, id, body, cors),
        (&Method::DELETE, ["hooks", id]) => delete_hook_handler(rt, id, cors),
        (&Method::GET, ["plugins"]) => list_plugins_handler(rt, cors),
        (&Method::POST, ["plugins", "validate"]) => validate_plugin_handler(rt, body, cors),
        (&Method::POST, ["plugins", "install"]) => install_plugin_handler(rt, body, cors).await,
        (&Method::GET, ["plugins", "external-mcp"]) => list_external_mcp_handler(rt, cors),
        (&Method::POST, ["plugins", "external-mcp"]) => {
            upsert_external_mcp_handler(rt, body, cors).await
        }
        (&Method::DELETE, ["plugins", "external-mcp", id]) => {
            delete_external_mcp_handler(rt, id, cors).await
        }
        (&Method::POST, ["plugins", id, "enable"]) => enable_plugin_handler(rt, id, cors).await,
        (&Method::POST, ["plugins", id, "disable"]) => disable_plugin_handler(rt, id, cors).await,
        (&Method::PATCH, ["plugins", id, "config"]) => {
            configure_plugin_handler(rt, id, body, cors).await
        }
        (&Method::POST, ["plugins", id, "update"]) => {
            update_plugin_handler(rt, id, body, cors).await
        }
        (&Method::POST, ["plugins", id, "rollback"]) => rollback_plugin_handler(rt, id, cors).await,
        (&Method::DELETE, ["plugins", id]) => delete_plugin_handler(rt, id, cors).await,
        (&Method::GET, ["capabilities", "snapshot"]) => get_capabilities_snapshot_handler(rt, cors),
        (&Method::POST, ["capabilities", "scan"]) => scan_capabilities_handler(rt, cors).await,
        (&Method::PUT, ["capabilities", "governance"]) => {
            put_capabilities_governance_handler(rt, body, cors).await
        }
        (&Method::POST, ["capabilities", "toggle"]) => {
            toggle_capability_item_handler(rt, body, cors).await
        }
        (&Method::GET, ["capabilities", "deltas"]) => {
            get_capabilities_deltas_handler(rt, query, cors)
        }
        (&Method::POST, ["capabilities", "skills", "search"]) => {
            search_capabilities_skills_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "skills", "describe"]) => {
            describe_capability_skill_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "skills", "load"]) => {
            load_capability_skill_handler(rt, body, cors).await
        }
        (&Method::POST, ["capabilities", "skills", "qioqio"]) => {
            upsert_qioqio_skill_handler(rt, body, cors).await
        }
        (&Method::DELETE, ["capabilities", "skills", "qioqio", slug]) => {
            delete_qioqio_skill_handler(rt, &percent_decode_path(slug), cors).await
        }
        (&Method::POST, ["capabilities", "tools", "search"]) => {
            search_capabilities_tools_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "tools", "schema"]) => {
            schema_capability_tool_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "tools", "execute"]) => {
            execute_capability_tool_handler(rt, body, cors).await
        }
        (&Method::POST, ["capabilities", "tools", "cancel"]) => {
            cancel_capability_tool_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "sessions", "cancel"]) => {
            cancel_capability_session_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "sessions", "workspace"]) => {
            set_capability_session_workspace_handler(
                rt,
                body,
                principal != AuthPrincipal::Admin,
                cors,
            )
        }
        (&Method::POST, ["capabilities", "workspace", "pick"]) => {
            pick_capability_workspace_handler(rt, body, cors).await
        }
        (&Method::GET, ["capabilities", "tools", "executions"]) => {
            list_capability_tool_executions_handler(rt, query, cors)
        }
        (&Method::GET, ["capabilities", "approvals"]) => {
            list_capability_approvals_handler(rt, cors)
        }
        (&Method::POST, ["capabilities", "approvals", id, "decide"]) => {
            decide_capability_approval_handler(
                rt,
                &percent_decode_path(id),
                body,
                principal != AuthPrincipal::Admin,
                cors,
            )
            .await
        }
        (&Method::POST, ["capabilities", "approvals", id, "cancel"]) => {
            cancel_capability_approval_handler(rt, &percent_decode_path(id), body, cors)
        }
        (&Method::POST, ["capabilities", "mcp", id, "authorize"]) => {
            authorize_capability_mcp_handler(rt, &percent_decode_path(id), body, cors).await
        }
        (&Method::POST, ["capabilities", "mcp", id, "connect"]) => {
            connect_capability_mcp_handler(rt, &percent_decode_path(id), cors).await
        }
        (&Method::POST, ["capabilities", "mcp", id, "disconnect"]) => {
            disconnect_capability_mcp_handler(rt, &percent_decode_path(id), cors).await
        }
        (&Method::POST, ["capabilities", "mcp", id, "refresh"]) => {
            refresh_capability_mcp_handler(rt, &percent_decode_path(id), cors).await
        }
        (&Method::GET, ["capabilities", "mcp", id, "secrets"]) => {
            get_capability_mcp_secrets_handler(rt, &percent_decode_path(id), cors)
        }
        (&Method::PUT, ["capabilities", "mcp", id, "secrets"]) => {
            put_capability_mcp_secrets_handler(rt, &percent_decode_path(id), body, cors)
        }
        (&Method::GET, ["capabilities", "updates"]) => {
            get_capabilities_updates_handler(rt, cors)
        }
        (&Method::POST, ["capabilities", "updates", "check"]) => {
            check_capabilities_updates_handler(rt, body, cors).await
        }
        (&Method::POST, ["capabilities", "updates", "apply"]) => {
            apply_capability_update_handler(rt, body, cors).await
        }
        (&Method::POST, ["capabilities", "updates", "apply-all"]) => {
            apply_all_capability_updates_handler(rt, cors).await
        }
        (&Method::PUT, ["capabilities", "updates", "config"]) => {
            put_capability_update_config_handler(rt, body, cors)
        }
        (&Method::POST, ["capabilities", "updates", "sources"]) => {
            upsert_capability_upstream_source_handler(rt, body, cors)
        }
        (&Method::DELETE, ["capabilities", "updates", "sources", id]) => {
            delete_capability_upstream_source_handler(rt, &percent_decode_path(id), cors)
        }
        (&Method::POST, ["capabilities", "updates", "bind"]) => {
            bind_skill_upstream_handler(rt, body, cors)
        }
        (&Method::GET, ["mcp"]) => get_mcp_sse_handler(rt, headers, cors),
        (&Method::POST, ["mcp"]) => post_mcp_handler(rt, headers, body, cors).await,
        (&Method::DELETE, ["mcp"]) => delete_mcp_handler(rt, headers, cors),
        (&Method::GET, ["mcp", "client-snippets"]) => get_mcp_client_snippets_handler(rt, cors),
        (&Method::POST, ["providers", "scan-local"]) => {
            scan_local_providers_handler(rt, cors).await
        }
        (&Method::POST, ["providers", "scan-local", "import"]) => {
            import_local_providers_handler(rt, body, cors)
        }
        (&Method::GET, ["providers"]) => json_response(
            StatusCode::OK,
            json!({"providers": provider_views(rt)}),
            cors,
        ),
        (&Method::POST, ["providers"]) => create_provider_handler(rt, body, cors),
        (&Method::PATCH, ["providers", id]) => patch_provider_handler(rt, id, body, cors),
        (&Method::DELETE, ["providers", id]) => delete_provider_handler(rt, id, query, cors),
        (&Method::PUT, ["providers", id, "key"]) => put_provider_key_handler(rt, id, body, cors),
        (&Method::DELETE, ["providers", id, "key"]) => delete_provider_key_handler(rt, id, cors),
        (&Method::POST, ["providers", id, "test"]) => {
            test_provider_handler(rt, id, body, cors).await
        }
        (&Method::POST, ["providers", id, "discover-models"]) => {
            test_provider_handler(rt, id, None, cors).await
        }
        (&Method::GET, ["models"]) => {
            json_response(StatusCode::OK, rt.models.selection_snapshot(), cors)
        }
        (&Method::PUT, ["models"]) => put_models_selection_handler(rt, body, cors),
        (&Method::GET, ["models", "catalog"]) => json_response(
            StatusCode::OK,
            json!({ "models": rt.models.list_catalog() }),
            cors,
        ),
        (&Method::PATCH, ["models", "catalog"]) => patch_models_catalog_handler(rt, body, cors),
        (&Method::POST, ["models", "catalog"]) => upsert_model_catalog_handler(rt, body, cors),
        (&Method::DELETE, ["models", "catalog", id]) => delete_model_catalog_handler(rt, id, cors),
        (&Method::GET, ["subscriptions", "adapters"]) => json_response(
            StatusCode::OK,
            json!({ "adapters": rt.subscriptions.adapter_descriptors() }),
            cors,
        ),
        (&Method::GET, ["subscriptions"]) => json_response(
            StatusCode::OK,
            json!({ "subscriptions": rt.subscriptions.list(unix_seconds()) }),
            cors,
        ),
        (&Method::POST, ["subscriptions"]) => create_subscription_handler(rt, body, cors),
        (&Method::PATCH, ["subscriptions", id]) => patch_subscription_handler(rt, id, body, cors),
        (&Method::DELETE, ["subscriptions", id]) => delete_subscription_handler(rt, id, cors).await,
        (&Method::POST, ["subscriptions", id, "auth", "start"]) => {
            start_subscription_auth_handler(rt, id, cors).await
        }
        (&Method::POST, ["subscriptions", id, "auth", "complete"]) => {
            complete_subscription_auth_handler(rt, id, body, cors).await
        }
        (&Method::POST, ["subscriptions", id, "import-tokens"]) => {
            import_subscription_tokens_handler(rt, id, body, cors).await
        }
        (&Method::POST, ["subscriptions", id, "refresh"]) => {
            refresh_subscription_handler(rt, id, cors).await
        }
        (&Method::POST, ["subscriptions", id, "models", "discover"]) => {
            discover_subscription_models_handler(rt, id, cors).await
        }
        (&Method::POST, ["subscriptions", id, "quota", "refresh"]) => {
            refresh_subscription_quota_handler(rt, id, cors).await
        }
        (&Method::GET, ["ingress"]) => get_ingress_handler(rt, cors).await,
        (&Method::PATCH, ["ingress", mode]) => patch_ingress_handler(rt, mode, body, cors).await,
        (&Method::POST, ["onboarding", "env-check"]) => {
            onboarding_env_check_handler(rt, cors).await
        }
        (&Method::POST, ["onboarding", "backup"]) => onboarding_backup_handler(rt, cors).await,
        (&Method::POST, ["onboarding", "provider"]) => {
            onboarding_provider_handler(rt, body, cors).await
        }
        (&Method::POST, ["gateway", "test-request"]) => {
            gateway_test_request_handler(rt, body, cors).await
        }
        (&Method::GET, ["proxy", "current"]) => proxy_current(rt, cors),
        (&Method::GET, ["proxy", "backup"]) => proxy_backup(rt, cors),
        (&Method::POST, ["takeover"]) => takeover(rt, body, cors).await,
        (&Method::POST, ["proxy", "restore"]) => proxy_restore(rt, cors).await,
        (&Method::POST, ["proxy", "retake"]) => proxy_retake(rt, cors).await,
        (&Method::POST, ["proxy", "conflict", "resolve"]) => {
            proxy_conflict_resolve(rt, body, cors).await
        }
        (&Method::GET, ["recovery"]) => recovery_snapshot(rt, cors),
        (&Method::GET, ["experimental", "babeltele"]) => get_babeltele(rt, cors),
        (&Method::PATCH, ["experimental", "babeltele"]) => patch_babeltele(rt, body, cors).await,
        (&Method::GET, ["fingerprints", "profiles"]) => get_fingerprint_profiles(rt, cors),
        (&Method::PUT, ["fingerprints", "bindings"]) => put_fingerprint_binding(rt, body, cors),
        (&Method::DELETE, ["fingerprints", "bindings", ja4]) => {
            delete_fingerprint_binding(rt, ja4, cors)
        }
        (&Method::GET, ["fingerprints", "egress"]) => get_egress_tls(rt, cors),
        (&Method::PATCH, ["fingerprints", "egress"]) => patch_egress_tls(rt, body, cors).await,
        (&Method::GET, ["network", "compatibility"]) => get_network_compatibility(rt, cors).await,
        (&Method::GET, ["network", "quic"]) => get_network_quic(rt, cors),
        (&Method::POST, ["network", "quic", "inspect"]) => inspect_network_quic(rt, body, cors),
        (&Method::POST, ["network", "quic", "relay"]) => {
            control_network_quic_relay(rt, body, cors).await
        }
        (&Method::POST, ["network", "upstream", "probe"]) => {
            probe_network_upstream(rt, body, cors).await
        }
        (&Method::POST, ["extension", "pair", "start"]) => {
            start_extension_pair_handler(rt, headers, body, cors)
        }
        (&Method::POST, ["extension", "pair", "poll"]) => {
            poll_extension_pair_handler(rt, headers, body, cors)
        }
        (&Method::GET, ["extension", "pair", "pending"]) => {
            list_extension_pair_pending_handler(rt, cors)
        }
        (&Method::POST, ["extension", "pair", "approve"]) => {
            decide_extension_pair_handler(rt, body, true, cors)
        }
        (&Method::POST, ["extension", "pair", "reject"]) => {
            decide_extension_pair_handler(rt, body, false, cors)
        }
        (&Method::GET, ["v1", "research", "extension-status"]) => {
            let resp = crate::research_broker::handle_extension_status(rt);
            json_response(resp.status, resp.body, cors)
        }
        (&Method::POST, ["v1", "research", "browser-tasks"]) => {
            let resp = crate::research_broker::handle_submit_browser_task(rt, body).await;
            json_response(resp.status, resp.body, cors)
        }
        (&Method::POST, ["extension", "research", "tasks", "claim"]) => {
            let has_ext_origin = headers
                .get(http::header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .is_some_and(is_extension_origin);
            let resp = crate::research_broker::handle_claim_task(rt, has_ext_origin, body).await;
            json_response(resp.status, resp.body, cors)
        }
        (&Method::POST, ["extension", "research", "tasks", task_id, "complete"]) => {
            let has_ext_origin = headers
                .get(http::header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .is_some_and(is_extension_origin);
            let resp = crate::research_broker::handle_complete_task(
                rt,
                has_ext_origin,
                &percent_decode_path(task_id),
                body,
            );
            json_response(resp.status, resp.body, cors)
        }
        (&Method::GET, ["schedules"]) => list_schedules_handler(rt, query, cors),
        (&Method::POST, ["schedules"]) => create_schedule_handler(rt, body, cors),
        (&Method::POST, ["schedules", "client-lease"]) => {
            claim_client_schedules_handler(rt, body, cors)
        }
        (&Method::GET, ["schedules", id]) => get_schedule_handler(rt, id, cors),
        (&Method::PATCH, ["schedules", id]) => update_schedule_handler(rt, id, body, cors),
        (&Method::DELETE, ["schedules", id]) => delete_schedule_handler(rt, id, cors),
        (&Method::POST, ["schedules", id, "run"]) => run_schedule_now_handler(rt, id, query, cors),
        (&Method::POST, ["schedules", id, "report"]) => {
            report_schedule_run_handler(rt, id, body, cors)
        }
        (method, _) => {
            if let Some(detail) = known_unimplemented(method, path) {
                not_implemented(detail, cors)
            } else {
                not_found(cors)
            }
        }
    }
}

/// `GET /api/proxy/current`（t-takeover-inject 只读视图）：把 backend 的
/// effective dictionary 原样回显（`{"current": <SC dict>}`）。
///
/// - backend 未接线（生产路径本阶段形状）→ 501 `not_implemented`（不伪装）；
/// - 读失败 → 503 `scproxy_failed`（读端点绝不触发 swiftc 编译/任何写，
///   archived control.py `_proxy_current` 同语义）。
fn proxy_current(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(backend) = rt.proxy.backend() else {
        return not_implemented(
            "system proxy backend is not wired in this daemon stage (takeover lands in stage-5)",
            cors,
        );
    };
    match backend.read_active() {
        Ok(active) => json_response(StatusCode::OK, json!({"current": active}), cors),
        Err(err) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &ApiError::new("scproxy_failed").with_detail(err.to_string()),
            cors,
        ),
    }
}

/// `GET /api/proxy/backup`：recovery journal 里最近一次接管的快照。
///
/// - 无 journal（未发生过事务）→ 200 空/none 形状
///   `{"backup": null, "journalPhase": null}`；
/// - 有事务 → `Snapshot.to_dict` 形状（capturedAt/active/services）+
///   附加 `journalPhase`（archived control.py `_proxy_backup` 语义）；
/// - journal 损坏 → 500 `internal`（fail-safe，绝不把未知状态当正常）。
fn proxy_backup(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.proxy.journal_payload() {
        Ok(Some(payload)) => json_response(
            StatusCode::OK,
            json!({
                "backup": serde_json::to_value(&payload.snapshot).unwrap_or(Value::Null),
                "journalPhase": payload.phase,
            }),
            cors,
        ),
        Ok(None) => json_response(
            StatusCode::OK,
            json!({"backup": Value::Null, "journalPhase": Value::Null}),
            cors,
        ),
        Err(err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
            cors,
        ),
    }
}

/* ------------------------------------------------------------------ */
/* t-takeover-restore ④：restore / retake / conflict resolve / recovery */
/* ------------------------------------------------------------------ */

/// `GET /api/recovery`（t-takeover-restore ④）：recovery journal 视图 +
/// recovery 事件列表（启动期恢复与 restore/retake/conflict resolve 的
/// 结果记录）。只读：绝不触发恢复动作、绝不触碰 backend。
///
/// - journal 损坏 → 500 `internal`（fail-safe：绝不把未知状态当正常，
///   与 `GET /api/proxy/backup` 同规则）；
/// - 无 journal → `journal: null`（200，形状照常返回）。
fn recovery_snapshot(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let journal = match rt.proxy.journal_payload() {
        Ok(payload) => payload
            .map(|payload| serde_json::to_value(&payload).unwrap_or(Value::Null))
            .unwrap_or(Value::Null),
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    };
    let events: Vec<RecoveryEvent> = rt
        .recovery_events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let snapshot = RecoverySnapshot { journal, events };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&snapshot).unwrap_or_default(),
        cors,
    )
}

/// `POST /api/proxy/restore`（t-takeover-restore ④）：立即恢复系统代理。
///
/// 优先级：槽内事务（唯一持有 journal 文件锁的对象，t-takeover-apply 存入）
/// → 盘上 journal（崩溃遗留的他人 owner；经 owner 存活守卫 + platform
/// [`qioqio_platform::restore_payload`] CAS 恢复）。
///
/// 硬边界（验收）：
/// - external_change 场景绝不写任何代理：restore_payload 指纹 CAS 先行，
///   一个字都不写 → 409 `external_change` + 被改服务归因（契约 §0：409
///   专用于外部变更），journal → external_change（终态）；
/// - journal owner 仍存活 → 409 `transaction_conflict`（绝不抢——启动期
///   [`crate::supervisor::startup_recover`] 同一判定）；
/// - 无 journal / 终态 → 200 `{restored:false, network:[]}`（诚实：没有
///   可恢复的东西，不伪装成功）；
/// - 成功 → 200 [`ProxyRestoreResult`]（restored=验证对拍通过；network=
///   实际恢复的服务）+ 运行态收账 services_only；
/// - backend 未接线（生产本阶段形状）→ 501。
async fn proxy_restore(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let backend = match rt.active_proxy_backend().await {
        Ok(Some(b)) => b,
        Ok(None) => {
            return not_implemented(
                "system proxy backend is not wired in this daemon stage",
                cors,
            );
        }
        Err(err) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &ApiError::new("scproxy_failed").with_detail(err.to_string()),
                cors,
            );
        }
    };
    let Some(_inflight) =
        crate::supervisor::TakeoverInflightGuard::try_acquire(&rt.takeover_inflight)
    else {
        rt.logger.warn("proxy_restore_in_progress", json!({}));
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(
                "a system proxy takeover or restore operation is already in progress; wait for it to finish",
            ),
            cors,
        );
    };
    // 槽内事务优先（本进程自己的接管）。
    if let Some(transaction) = rt.proxy_transaction.take() {
        return restore_via_transaction(rt, transaction, cors).await;
    }
    restore_from_journal(rt, backend, cors).await
}

/// 槽内事务路径：取出 → `begin_stop`（stopping）→ `restore`（CAS）。
/// 取出后不回存：restore 之后事务必为终态（restored/external_change/failed），
/// 槽空即「本进程无在途接管」，关机收尾不会再重复 restore。
async fn restore_via_transaction(
    rt: &Arc<DaemonRuntime>,
    mut transaction: qioqio_platform::SystemProxyTransaction,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let services = transaction.payload().applied_services.len();
    let joined = tokio::task::spawn_blocking(move || {
        // begin_stop 失败不阻断 restore（watchdog 协作标记；restore 只信任
        // 盘上 payload）。
        let stop_error = transaction.begin_stop().err();
        let outcome = transaction.restore();
        (stop_error, outcome)
    })
    .await;
    match joined {
        Ok((stop_error, Ok(outcome))) => {
            if let Some(err) = stop_error {
                rt.logger.warn(
                    "proxy_restore_begin_stop_failed",
                    json!({"error": err.to_string()}),
                );
            }
            rt.logger.info(
                "proxy_restore_slot",
                json!({"services": services, "externalChange": outcome.external_change}),
            );
            respond_restore_outcome(rt, outcome, cors).await
        }
        Ok((_, Err(err))) => restore_error_response(rt, &err, cors),
        Err(join_error) => {
            // 链任务 panic：journal 状态未知 → 运行态如实收账。
            mark_system_proxy_released(rt);
            rt.diagnostics.push(
                DiagnosticLevel::Error,
                qioqio_contract::DiagnosticKind::Incident,
                "system proxy restore task failed; journal state unknown",
                Some(join_error.to_string()),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL)
                    .with_detail(format!("restore task failed: {join_error}")),
                cors,
            )
        }
    }
}

/// 无槽内事务的 journal 路径（owner=已死的其他进程 / CLI 遗留）。
async fn restore_from_journal(
    rt: &Arc<DaemonRuntime>,
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let journal_path = rt.proxy.journal_path().to_owned();
    let ctx = rt.system_proxy_context.clone();
    let joined = tokio::task::spawn_blocking(
        move || -> std::result::Result<JournalRestoreStep, qioqio_platform::PlatformError> {
            let journal = qioqio_platform::RecoveryJournal::new(journal_path);
            let now = ctx.clock.now();
            let Some(payload) = journal.load(now)? else {
                return Ok(JournalRestoreStep::NothingToRestore);
            };
            if payload.is_terminal() {
                return Ok(JournalRestoreStep::NothingToRestore);
            }
            // owner 存活守卫：与启动期 recover_journal 同一 staleness 判定。
            if matches!(
                journal.staleness(ctx.clock.as_ref(), ctx.process.as_ref()),
                qioqio_platform::StaleReason::OwnerAlive
            ) {
                return Ok(JournalRestoreStep::OwnerAlive(payload.owner.pid));
            }
            let mut payload = payload;
            let outcome =
                qioqio_platform::restore_payload(&mut payload, &journal, backend.as_ref(), now)?;
            Ok(JournalRestoreStep::Outcome(outcome))
        },
    )
    .await;
    match joined {
        Ok(Ok(JournalRestoreStep::NothingToRestore)) => {
            rt.logger.info("proxy_restore_noop", json!({}));
            empty_restore_response(cors)
        }
        Ok(Ok(JournalRestoreStep::OwnerAlive(pid))) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(format!(
                "recovery journal owner is still alive (pid {pid}); refusing to restore over a live owner"
            )),
            cors,
        ),
        Ok(Ok(JournalRestoreStep::Outcome(outcome))) => {
            respond_restore_outcome(rt, outcome, cors).await
        }
        Ok(Err(err)) => restore_error_response(rt, &err, cors),
        Err(join_error) => {
            mark_system_proxy_released(rt);
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL)
                    .with_detail(format!("restore task failed: {join_error}")),
                cors,
            )
        }
    }
}

/// journal 路径的中间结果。
enum JournalRestoreStep {
    /// 无 journal / 终态。
    NothingToRestore,
    /// owner 仍存活（另一实例 / CLI）。
    OwnerAlive(u32),
    /// restore_payload 完成（终态 phase 由 outcome 推导）。
    Outcome(qioqio_platform::RestoreOutcome),
}

/// restore 成功路径的统一收账与响应（槽内与 journal 路径共用）。
async fn respond_restore_outcome(
    rt: &Arc<DaemonRuntime>,
    outcome: qioqio_platform::RestoreOutcome,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    if outcome.external_change {
        // 外部变更：restore_payload 已让出所有权、一个字未写。
        mark_system_proxy_released(rt);
        rt.record_recovery_event(
            "external_change",
            format!(
                "restore yielded to external change in {} service(s); nothing written",
                outcome.external_services.len()
            ),
        );
        rt.diagnostics.push(
            DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "system proxy restore yielded to an external change",
            Some(format!(
                "changed services: {}",
                outcome.external_services.join(", ")
            )),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
        rt.logger.warn(
            "proxy_restore_external_change",
            json!({"services": outcome.external_services.len()}),
        );
        return external_change_response(&outcome.external_services, cors);
    }
    // 与 restore_payload 的终态选择一致：errors 空 + 对拍通过 → restored。
    let ok = outcome.errors.is_empty() && outcome.proxy_restored;
    let final_phase = if ok { "restored" } else { "failed" };
    mark_system_proxy_released(rt);
    rt.record_recovery_event(
        final_phase,
        format!(
            "restore: reason={} services={} errors={}",
            outcome.reason,
            outcome.restored_services.len(),
            outcome.errors.len()
        ),
    );
    if ok {
        rt.diagnostics.push(
            DiagnosticLevel::Ok,
            qioqio_contract::DiagnosticKind::Repair,
            "system proxy restored",
            Some(format!("services={}", outcome.restored_services.len())),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
        rt.logger.info(
            "proxy_restored",
            json!({"services": outcome.restored_services.len()}),
        );
    } else {
        rt.diagnostics.push(
            DiagnosticLevel::Error,
            qioqio_contract::DiagnosticKind::Incident,
            "system proxy restore incomplete; journal phase=failed",
            Some(outcome.errors.join("; ")),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
        rt.logger.error(
            "proxy_restore_failed",
            json!({"errors": outcome.errors.len()}),
        );
    }
    // 契约形状：restored=验证对拍通过（诚实——部分失败不算已恢复）；
    // network=实际恢复的服务。
    let result = ProxyRestoreResult {
        restored: ok,
        network: outcome.restored_services.clone(),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&result).unwrap_or_default(),
        cors,
    )
}

/// 无可恢复的东西（无 journal / 终态）→ 200 空 result（不伪装成功）。
fn empty_restore_response(cors: Option<Vec<(&'static str, String)>>) -> Response<BoxBody> {
    let result = ProxyRestoreResult {
        restored: false,
        network: Vec::new(),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&result).unwrap_or_default(),
        cors,
    )
}

/// restore 平台错误 → 500（journal 未知状态不阻塞 daemon，诊断已记）。
fn restore_error_response(
    rt: &Arc<DaemonRuntime>,
    err: &qioqio_platform::PlatformError,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    mark_system_proxy_released(rt);
    rt.diagnostics.push(
        DiagnosticLevel::Error,
        qioqio_contract::DiagnosticKind::Incident,
        "system proxy restore failed",
        Some(err.to_string()),
        Some(qioqio_contract::DiagnosticComponent::SystemProxy),
    );
    rt.logger
        .error("proxy_restore_error", json!({"error": err.to_string()}));
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
        cors,
    )
}

/// external_change → 409 信封（契约 §0：409 专用于端口冲突/外部变更）；
/// detail 归因被改服务（metadata：服务名，绝不含代理配置内容）。
fn external_change_response(
    external_services: &[String],
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let detail = if external_services.is_empty() {
        "system proxy state no longer matches the applied fingerprint; nothing was written"
            .to_string()
    } else {
        format!(
            "externally modified services: {}; nothing was written; \
             resolve via /api/proxy/conflict/resolve (keep_user | retake | restore_backup)",
            external_services.join(", ")
        )
    };
    error_response(
        StatusCode::CONFLICT,
        &ApiError::new("external_change").with_detail(detail),
        cors,
    )
}

/// 释放接管后的运行态收账：systemProxy 清空（→ disabled）；仅把 Active
/// 降回 services_only（gateway 已 failed 时保持 failed——restore 不改变
/// 监听器状态，不得谎报）。
fn mark_system_proxy_released(rt: &Arc<DaemonRuntime>) {
    {
        let mut health = rt
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if health.phase == RuntimePhase::Active {
            health.phase = RuntimePhase::ServicesOnly;
        }
        health.system_proxy_state = None;
        health.system_proxy_services = Vec::new();
    }
    rt.publish_health_event("services_only");
}

/// `POST /api/proxy/retake`（t-takeover-restore ④）：重新执行完整接管事务。
///
/// 语义对齐 Python `resolve_conflict("retake")`（stage-5 §B）：基于当前
/// 新设置重跑 takeover 链，fresh snapshot 自动成为新备份。实现上与
/// `POST /api/takeover` 正式链完全同一（守卫/幂等/409 语义一致）：
/// - frontend 未绑定 → 409 `services_not_running`（服务存活的等价守卫；
///   Rust daemon restore 不停监听，故 Python 的「restore 后 retake 必失败」
///   形状不存在）；
/// - external_change journal 是终态 → open() 允许新 generation；
/// - 未终态遗留 journal → 409 `transaction_conflict`（须先 restore /
///   启动期恢复）。
async fn proxy_retake(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let backend = match rt.active_proxy_backend().await {
        Ok(Some(b)) => b,
        Ok(None) => {
            return not_implemented(
                "system proxy backend is not wired in this daemon stage",
                cors,
            );
        }
        Err(err) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &ApiError::new("scproxy_failed").with_detail(err.to_string()),
                cors,
            );
        }
    };
    rt.logger.info("proxy_retake_requested", json!({}));
    takeover_apply(rt, backend, false, cors).await
}

/// `POST /api/proxy/conflict/resolve`（t-takeover-restore ④）：external_change
/// 的三个显式处理动作（契约 §3.2 [`ConflictAction`]；stage-5 §B 语义）。
///
/// - 状态前提：journal `phase=external_change`（无冲突可解 → 409
///   `transaction_conflict`）；
/// - `keep_user`：确认外部变更、绝不回写（journal 注记 + 事件）；
/// - `retake`：重跑 takeover 链（见 [`proxy_retake`]）；
/// - `restore_backup`：无 `confirm:true` → 400 `confirmation_required`；
///   confirm 后**有意覆盖**（无 expected_port 守卫、绕过 CAS，journal 快照
///   逐服务写回，`journal → restored`）；
/// - 缺 body / 未知 action → 400；backend 未接线 → 501。
async fn proxy_conflict_resolve(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let backend = match rt.active_proxy_backend().await {
        Ok(Some(b)) => b,
        Ok(None) => {
            return not_implemented(
                "system proxy backend is not wired in this daemon stage",
                cors,
            );
        }
        Err(err) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &ApiError::new("scproxy_failed").with_detail(err.to_string()),
                cors,
            );
        }
    };
    let Some(body) = body else {
        return bad_request(
            r#"missing JSON body: {"action": "keep_user" | "retake" | "restore_backup"}"#,
            cors,
        );
    };
    let action: ConflictAction =
        match serde_json::from_value(body.get("action").cloned().unwrap_or(Value::Null)) {
            Ok(action) => action,
            Err(_) => {
                return bad_request(
                    "action must be one of keep_user | retake | restore_backup",
                    cors,
                );
            }
        };
    let confirm = body
        .get("confirm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // 状态前提：journal phase == external_change（Python resolve_conflict
    // 的 phase 守卫；无冲突可解是状态冲突 → 409）。
    let payload = match rt.proxy.journal_payload() {
        Ok(Some(payload)) => payload,
        Ok(None) => return no_conflict_response("no recovery journal", cors),
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    };
    if payload.phase != "external_change" {
        return no_conflict_response(
            &format!("journal phase is {:?}, not external_change", payload.phase),
            cors,
        );
    }
    match action {
        ConflictAction::KeepUser => resolve_keep_user(rt, &payload, cors).await,
        ConflictAction::Retake => {
            // 重跑 takeover 链；事后按盘上 journal 记 recovery 事件（响应即
            // takeover 的 Applied/错误形状）。
            let response = takeover_apply(rt, backend, false, cors).await;
            let phase = rt
                .proxy
                .journal_payload()
                .ok()
                .flatten()
                .map(|payload| payload.phase)
                .unwrap_or_default();
            if phase == "active" {
                rt.record_recovery_event(
                    "active",
                    "conflict resolved: retake (fresh takeover applied)".into(),
                );
            } else {
                rt.record_recovery_event(
                    &phase,
                    "conflict resolve retake did not reach active".into(),
                );
            }
            response
        }
        ConflictAction::RestoreBackup => {
            if !confirm {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &ApiError::new("confirmation_required").with_detail(
                        "restore_backup deliberately overwrites the current proxy settings; call again with {\"confirm\": true}",
                    ),
                    cors,
                );
            }
            resolve_restore_backup(rt, backend, payload.generation, cors).await
        }
    }
}

/// 无冲突可解 → 409 `transaction_conflict`（外部变更类状态冲突的缺位形态）。
fn no_conflict_response(
    detail: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    error_response(
        StatusCode::CONFLICT,
        &ApiError::new(codes::TRANSACTION_CONFLICT)
            .with_detail(format!("no external-change conflict to resolve ({detail})")),
        cors,
    )
}

/// `keep_user`：确认外部变更、绝不回写。journal 已终态 external_change，
/// 只补审计注记（generation CAS；短阻塞在 spawn_blocking）。
async fn resolve_keep_user(
    rt: &Arc<DaemonRuntime>,
    payload: &qioqio_platform::JournalPayload,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let journal_path = rt.proxy.journal_path().to_owned();
    let ctx = rt.system_proxy_context.clone();
    let generation = payload.generation;
    let joined = tokio::task::spawn_blocking(move || {
        let journal = qioqio_platform::RecoveryJournal::new(journal_path);
        journal.update(generation, ctx.clock.now(), |payload| {
            payload.notes.push(
                "conflict resolved: keep_user (external change kept, never rewritten)".into(),
            );
        })
    })
    .await;
    match joined {
        Ok(Ok(_)) => {
            mark_system_proxy_released(rt);
            rt.record_recovery_event("external_change", "conflict resolved: keep_user".into());
            rt.logger
                .info("conflict_resolved", json!({"action": "keep_user"}));
            json_response(
                StatusCode::OK,
                json!({"resolution": "keep_user", "phase": "external_change"}),
                cors,
            )
        }
        Ok(Err(err)) => {
            rt.logger
                .error("conflict_resolve_failed", json!({"action": "keep_user"}));
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            )
        }
        Err(join_error) => {
            rt.logger
                .error("conflict_resolve_failed", json!({"action": "keep_user"}));
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL)
                    .with_detail(format!("keep_user task failed: {join_error}")),
                cors,
            )
        }
    }
}

/// `restore_backup`（confirm 后）的有意覆盖执行（spawn_blocking）。
///
/// 锁语义与 [`qioqio_platform::recover_journal`] 相同：短暂动作，
/// generation CAS 提供并发保护，不取 JournalLock（journal 此刻已是终态
/// external_change，不存在活 owner）。
async fn resolve_restore_backup(
    rt: &Arc<DaemonRuntime>,
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    generation: u64,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let journal_path = rt.proxy.journal_path().to_owned();
    let ctx = rt.system_proxy_context.clone();
    let joined = tokio::task::spawn_blocking(move || {
        run_restore_backup(backend, journal_path, ctx, generation)
    })
    .await;
    match joined {
        Ok(Ok(outcome)) => {
            let ok = outcome.errors.is_empty() && outcome.proxy_restored;
            mark_system_proxy_released(rt);
            rt.record_recovery_event(
                if ok { "restored" } else { "failed" },
                format!(
                    "conflict resolved: restore_backup (deliberate overwrite) services={} errors={}",
                    outcome.restored_services.len(),
                    outcome.errors.len()
                ),
            );
            if ok {
                rt.diagnostics.push(
                    DiagnosticLevel::Ok,
                    qioqio_contract::DiagnosticKind::Repair,
                    "conflict resolved: backup restored over current settings (confirmed)",
                    Some(format!("services={}", outcome.restored_services.len())),
                    Some(qioqio_contract::DiagnosticComponent::SystemProxy),
                );
                rt.logger.info(
                    "conflict_resolved",
                    json!({"action": "restore_backup", "restored": true}),
                );
            } else {
                rt.diagnostics.push(
                    DiagnosticLevel::Error,
                    qioqio_contract::DiagnosticKind::Incident,
                    "restore_backup could not restore the backup; journal phase=failed",
                    Some(outcome.errors.join("; ")),
                    Some(qioqio_contract::DiagnosticComponent::SystemProxy),
                );
                rt.logger.warn(
                    "conflict_resolved",
                    json!({"action": "restore_backup", "restored": false}),
                );
            }
            let result = ProxyRestoreResult {
                restored: ok,
                network: outcome.restored_services,
            };
            json_response(
                StatusCode::OK,
                serde_json::to_value(&result).unwrap_or_default(),
                cors,
            )
        }
        Ok(Err(err)) => {
            rt.logger.error(
                "conflict_resolve_failed",
                json!({"action": "restore_backup", "error": err.to_string()}),
            );
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            )
        }
        Err(join_error) => {
            rt.logger.error(
                "conflict_resolve_failed",
                json!({"action": "restore_backup", "error": join_error.to_string()}),
            );
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL)
                    .with_detail(format!("restore_backup task failed: {join_error}")),
                cors,
            )
        }
    }
}

/// restore_backup 的实际写回（有意覆盖：无 expected_port 守卫、绕过 CAS；
/// stage-5 §B「confirm 即授权」语义）。
///
/// 恢复顺序与 [`qioqio_platform::restore_payload`] 一致（applying 优先、
/// applied 逆序）；每服务独立、跨服务继续、汇总错误；验证对拍后
/// `journal → restored`（失败 → failed + 回滚报告）。空配置服务显式全关
/// （platform `restore_config_or_off`，plan §5.3.2 修复 Python 跳过缺陷）。
fn run_restore_backup(
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    journal_path: std::path::PathBuf,
    ctx: qioqio_platform::SystemContext,
    expected_generation: u64,
) -> qioqio_platform::Result<qioqio_platform::RestoreOutcome> {
    let journal = qioqio_platform::RecoveryJournal::new(journal_path);
    let now = ctx.clock.now();
    let payload = journal
        .load(now)?
        .ok_or_else(|| qioqio_platform::PlatformError::Journal("journal missing".into()))?;
    let snapshot_services: std::collections::BTreeMap<String, qioqio_platform::model::JsonMap> =
        payload
            .snapshot
            .services
            .iter()
            .map(|service| (service.name.clone(), service.config.clone()))
            .collect();
    let mut order: Vec<String> = Vec::new();
    if let Some(applying) = &payload.applying_service {
        order.push(applying.clone());
    }
    let mut applied = payload.applied_services.clone();
    applied.reverse();
    for service in applied {
        if !order.contains(&service) {
            order.push(service);
        }
    }
    let mut outcome = qioqio_platform::RestoreOutcome::default();
    for name in &order {
        let Some(recorded) = snapshot_services.get(name) else {
            continue;
        };
        let config = qioqio_platform::restore::restore_config_or_off(recorded);
        match backend.restore(name, &config) {
            Ok(()) => outcome.restored_services.push(name.clone()),
            Err(error) => outcome.errors.push(format!("{name}: {error}")),
        }
    }
    let active_after = backend.read_active()?;
    outcome.proxy_restored =
        qioqio_platform::fingerprint::effective_maps_equiv(&payload.snapshot.active, &active_after);
    outcome.restored = true;
    let ok = outcome.errors.is_empty() && outcome.proxy_restored;
    journal.update(expected_generation, now, |payload| {
        payload.phase = if ok { "restored" } else { "failed" }.to_string();
        payload.applying_service = None;
        payload.rollback = Some(qioqio_platform::RollbackReport {
            restored_services: outcome.restored_services.clone(),
            errors: outcome.errors.clone(),
            complete: outcome.errors.is_empty(),
        });
        payload
            .notes
            .push("conflict resolved: restore_backup (deliberate overwrite after confirm)".into());
        payload
            .notes
            .push(format!("verification ok={}", outcome.proxy_restored));
    })?;
    outcome.reason = if ok {
        "restore_backup".to_string()
    } else {
        "restore_backup_failed".to_string()
    };
    Ok(outcome)
}

/// `POST /api/takeover` 入口：`{"dryRun":true}` → 只读预检预览
/// （[`takeover_dry_run`]）；`dryRun` 缺席/false → 正式接管链
/// （[`takeover_apply`]，t-takeover-apply）。backend 未接线（生产形状）→
/// 501（两条路径统一入口拦截，绝不伪装成功）。
async fn takeover(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let dry_run = body
        .as_ref()
        .and_then(|value| value.get("dryRun"))
        .and_then(Value::as_bool);
    let socks_taken_over = body
        .as_ref()
        .and_then(|value| value.get("takeoverSocks"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let backend = match rt.active_proxy_backend().await {
        Ok(Some(b)) => b,
        Ok(None) => {
            return not_implemented(
                "system proxy backend is not wired in this daemon stage",
                cors,
            );
        }
        Err(err) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &ApiError::new("scproxy_failed").with_detail(err.to_string()),
                cors,
            );
        }
    };
    if dry_run == Some(true) {
        return takeover_dry_run(rt, backend, socks_taken_over, cors).await;
    }
    takeover_apply(rt, backend, socks_taken_over, cors).await
}

/// `POST /api/takeover` 正式链（t-takeover-apply）：前置守卫（零写入）→
/// `spawn_blocking` 内 open → begin → apply → activate（platform
/// [`qioqio_platform::SystemProxyTransaction`]，recovery journal 是唯一
/// 持久化事实源；startup probe = TCP connect 本 daemon frontend）→ 成功
/// 存入常驻事务槽（proxy.rs `TransactionSlot`，事务持有 journal 文件锁活到
/// 关机 restore）→ 运行态 `phase=active` + 已接管服务 → `Applied` 形状。
///
/// 硬边界（验收）：
/// - frontend 未绑定 / 请求接管 SOCKS（本 daemon 无 SOCKS 监听）→ 409
///   `services_not_running`（绝不把系统代理指向死端口）；
/// - 槽内已有 active 事务 → 幂等返回当前 Applied 形状（零副作用）；
/// - PAC/WPAD 冲突 → 409 `pac_conflict`（begin 内用同一对函数再校验一次）；
/// - journal 文件锁被持有 / 未终态事务 / phase 流转非法 → 409
///   `transaction_conflict`；读快照失败 → 503 `scproxy_failed`；
/// - 链中写失败（NetworkSetup / VerifyFailed / RollbackIncomplete /
///   journal）→ 500 `internal` + detail（回滚不完整时 detail 携带 rollback
///   errors）。运行态以盘上 journal 为准：phase=failed 且回滚完整 →
///   services_only；其余非终态 → failed + Error 诊断（④ 启动恢复接手）；
/// - 错误响应一律 `ApiError` 信封，绝不是 Applied 形状（不得谎称已接管）；
/// - 慢路径在 `spawn_blocking`，async 侧绝不跨 await 持事务互斥量，读路径
///   一律读 [`crate::health::HealthSnapshot`]。
async fn takeover_apply(
    rt: &Arc<DaemonRuntime>,
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    socks_taken_over: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    // 前置守卫（零写入：journal 与系统代理都不碰）。
    let resolved = rt.resolved_ports_snapshot();
    if resolved.frontend == 0 {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::SERVICES_NOT_RUNNING).with_detail(
                "frontend listener is not running; system proxy would point at a dead port",
            ),
            cors,
        );
    }
    if socks_taken_over {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::SERVICES_NOT_RUNNING).with_detail(
                "this daemon has no SOCKS listener; refusing to point system SOCKS at a dead port",
            ),
            cors,
        );
    }
    // 幂等：槽内已有 active 事务 → 当前 Applied 形状原样返回。
    if let Some(summary) = rt.proxy_transaction.active_summary() {
        return applied_takeover_response(summary.applied_services, cors);
    }
    if rt.takeover_inflight.load(Ordering::SeqCst) {
        rt.logger.warn("takeover_in_progress", json!({}));
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(
                "a system proxy takeover or restore operation is already in progress; wait for it to finish",
            ),
            cors,
        );
    }
    match crate::supervisor::execute_takeover_apply(rt, backend).await {
        Ok(services) => applied_takeover_response(services, cors),
        Err((error, _began)) => takeover_chain_error_response(&error, cors),
    }
}

/// 成功/幂等共用的 `Applied` 响应（external_change 本阶段恒 None：运行期
/// 外部变更检测属 `/api/proxy/restore|retake`，④ 接线）。
fn applied_takeover_response(
    services: Vec<String>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let result = TakeoverResult::Applied {
        system_proxy: SystemProxyHealth {
            state: HealthState::Ok,
            services,
            external_change: None,
        },
        phase: Some(RuntimePhase::Active),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&result).unwrap_or_default(),
        cors,
    )
}

/// 链错误 → HTTP（不得谎称已接管：响应恒 `ApiError` 信封）。
fn takeover_chain_error_response(
    error: &PlatformError,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (status, api_error) = match error {
        PlatformError::ScProxy(msg) if msg.starts_with("helper_not_built:") => (
            StatusCode::CONFLICT,
            ApiError::new(codes::HELPER_NOT_BUILT).with_detail(msg.clone()),
        ),
        PlatformError::ScProxy(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            ApiError::new("scproxy_failed").with_detail(error.to_string()),
        ),
        PlatformError::NoServiceSelected => (
            StatusCode::CONFLICT,
            ApiError::new(codes::SERVICES_NOT_RUNNING)
                .with_detail("no network service selected for takeover"),
        ),
        PlatformError::PacConflict(_) => (
            StatusCode::CONFLICT,
            ApiError::new(codes::PAC_CONFLICT).with_detail(error.to_string()),
        ),
        PlatformError::ActiveTransactionOwned(_)
        | PlatformError::LockHeld(_)
        | PlatformError::InProgress(_)
        | PlatformError::InvalidPhase { .. } => (
            StatusCode::CONFLICT,
            ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(error.to_string()),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiError::new(codes::INTERNAL).with_detail(error.to_string()),
        ),
    };
    error_response(status, &api_error, cors)
}

/// `POST /api/takeover` dry-run（t-takeover-dryrun）：`{"dryRun":true}` 预检
/// 预览 —— 读两级快照 → 服务选择 → 纯校验（loopback / SOCKS 端口 / PAC/WPAD
/// 冲突，与正式 [`qioqio_platform::SystemProxyTransaction::begin`] 共用同一
/// 对函数）→ 端口冲突对照 → `TakeoverResult::DryRun`。
///
/// 硬边界（验收）：
/// - 全程不写 journal（`<state>/recovery.json` 保持不存在/原样）、不产生
///   任何 backend 写动词（FakeSystemProxyBackend.calls() 保持为空）；
/// - 读快照失败 → 503 `scproxy_failed`；
/// - PAC/WPAD 冲突 → 409 `pac_conflict`（点名来源，绝不静默继续）；
/// - 无服务可选 → 409 `services_not_running`。
async fn takeover_dry_run(
    rt: &Arc<DaemonRuntime>,
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    socks_taken_over: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    // 只读快照（Fake backend 的 read_* 不产生调用记录）。
    let snapshot = match backend.read_snapshot() {
        Ok(snapshot) => snapshot,
        Err(err) => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &ApiError::new("scproxy_failed").with_detail(err.to_string()),
                cors,
            );
        }
    };
    let (ports, resolved) = {
        let config = rt.config.read().await;
        (config.ports.clone(), rt.resolved_ports_snapshot())
    };
    let socks_port = socks_taken_over.then_some(ports.socks);
    let selected = select_takeover_services(&snapshot);
    if let Err(err) = validate_takeover_request(
        qioqio_contract::ports::BIND_HOST,
        socks_taken_over,
        socks_port,
        &selected,
    ) {
        return match err {
            PlatformError::NoServiceSelected => error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::SERVICES_NOT_RUNNING)
                    .with_detail("no network service selected for takeover"),
                cors,
            ),
            other => bad_request(&other.to_string(), cors),
        };
    }
    if let Err(err) = assert_no_pac_conflict(&snapshot, &selected) {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::PAC_CONFLICT).with_detail(err.to_string()),
            cors,
        );
    }
    let conflicts = takeover_conflicts(resolved, &ports, socks_taken_over);
    let frontend_port = if resolved.frontend > 0 {
        resolved.frontend
    } else {
        ports.frontend
    };
    let preview = json!({
        "listenHost": qioqio_contract::ports::BIND_HOST,
        "frontendPort": frontend_port,
        "mitmPort": resolved.mitm,
        "gatewayPort": ports.gateway,
        "socksPort": socks_port,
        "socks": socks_taken_over,
        "services": selected,
        "upstream": explicit_upstream_display(&ports),
    });
    // metadata-only 日志：计数与开关，不含服务名以外内容/任何凭据。
    rt.logger.info(
        "takeover_dry_run",
        json!({
            "services": selected.len(),
            "conflicts": conflicts.len(),
            "socksRequested": socks_taken_over,
        }),
    );
    let result = TakeoverResult::DryRun {
        dry_run: True,
        conflicts,
        preview,
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&result).unwrap_or_default(),
        cors,
    )
}

/// dry-run 端口冲突对照（预览用；bind 探测有 TOCTOU 窗口，不作为事务依据）：
/// - takeover 目标端口（frontend 恒候选；socks 仅 `socks_taken_over` 时）：
///   必须由本 daemon 自己监听 —— 否则系统代理将指向死端口或他人端口 →
///   冲突（holder 未知 → `None`，绝不编造进程名）；
/// - 环防护保留端口（gateway / control，supervisor.rs `reserved_ports`）：
///   被其他进程占用才冲突（保留位空闲不阻塞接管）。
fn takeover_conflicts(
    resolved: ResolvedPorts,
    ports: &PortsConfig,
    socks_taken_over: bool,
) -> Vec<PortConflict> {
    let held: Vec<u16> = [resolved.control, resolved.frontend, resolved.mitm]
        .into_iter()
        .filter(|port| *port > 0)
        .collect();
    let frontend = if resolved.frontend > 0 {
        resolved.frontend
    } else {
        ports.frontend
    };
    let mut targets = vec![frontend];
    if socks_taken_over {
        targets.push(ports.socks);
    }
    let reserved = vec![ports.gateway, resolved.control];
    conflict_entries(&targets, &reserved, &held, &port_in_use)
}

/// 纯分类（probe 注入 → 确定性单测）：targets 不在 held 即冲突；
/// reserved 仅在「不在 held 且探测占用」时冲突；端口去重保序。
fn conflict_entries(
    targets: &[u16],
    reserved: &[u16],
    held: &[u16],
    in_use: &dyn Fn(u16) -> bool,
) -> Vec<PortConflict> {
    let mut entries: Vec<PortConflict> = Vec::new();
    let push = |port: u16, entries: &mut Vec<PortConflict>| {
        if !held.contains(&port) && !entries.iter().any(|entry| entry.port == port) {
            entries.push(PortConflict { port, holder: None });
        }
    };
    for port in targets {
        push(*port, &mut entries);
    }
    for port in reserved {
        if in_use(*port) {
            push(*port, &mut entries);
        }
    }
    entries
}

/// bind 探测（127.0.0.1:port；绑定失败 = 已被占用）。仅预览用途的短阻塞。
fn port_in_use(port: u16) -> bool {
    std::net::TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], port))).is_err()
}

/// `GET /api/health`（匿名；legacy 形状 + summary + contractVersion）。
async fn health(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snapshot = health_snapshot(rt);
    let degraded = snapshot.phase == RuntimePhase::Failed
        || snapshot.frontend != Some(HealthState::Ok)
        || snapshot.mitm != Some(HealthState::Ok);
    let upstream_state = upstream_state(rt, &snapshot).await;
    let watchdog_state = current_watchdog_health_state(rt, &snapshot);
    let health = LegacyHealth {
        status: if degraded {
            LegacyHealthStatus::Degraded
        } else {
            LegacyHealthStatus::Ok
        },
        service: "qioqio-daemon".to_string(),
        pid: std::process::id(),
        checked_at: unix_seconds(),
        summary: HealthSummary {
            gateway: snapshot.gateway,
            frontend: snapshot.frontend,
            socks: Some(HealthState::Disabled),
            mitm: snapshot.mitm,
            // 接管状态读 HealthSnapshot（t-takeover-apply；绝不锁事务互斥量）。
            system_proxy: Some(snapshot.system_proxy_state.unwrap_or(HealthState::Disabled)),
            upstream: Some(upstream_state),
            internet: Some(HealthState::Disabled),
            watchdog: Some(watchdog_state),
            phase: Some(snapshot.phase),
        },
        contract_version: qioqio_contract::CONTRACT_VERSION,
        daemon: Some(rt.build_info(false)),
    };
    respond_with(
        StatusCode::OK,
        serde_json::to_value(&health).unwrap_or_default(),
        cors,
    )
}

fn health_snapshot(rt: &Arc<DaemonRuntime>) -> HealthSnapshot {
    rt.health
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// upstream 展示状态（显式配置 + 缓存探测；auto/direct 本阶段不探测 →
/// disabled，绝不假报 ok）。
async fn upstream_state(rt: &Arc<DaemonRuntime>, snapshot: &HealthSnapshot) -> HealthState {
    let config = rt.config.read().await;
    match config.ports.parse_upstream() {
        Ok(UpstreamSpec::Explicit { host, port }) => {
            let fresh = snapshot
                .upstream_last_probe
                .is_some_and(|(_, at)| crate::events::now_unix_ms().saturating_sub(at) < 30_000);
            if !fresh {
                let ok = tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio::net::TcpStream::connect((host.as_str(), port)),
                )
                .await
                .is_ok_and(|result| result.is_ok());
                let mut health = rt
                    .health
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                health.upstream_last_probe = Some((ok, crate::events::now_unix_ms()));
                drop(health);
                return if ok {
                    HealthState::Ok
                } else {
                    HealthState::Down
                };
            }
            snapshot
                .upstream_last_probe
                .map_or(HealthState::Disabled, |(ok, _)| {
                    if ok {
                        HealthState::Ok
                    } else {
                        HealthState::Down
                    }
                })
        }
        _ => HealthState::Disabled,
    }
}

/// canonical RuntimeStatus（契约 §1.1）。
async fn runtime_status(rt: &Arc<DaemonRuntime>) -> RuntimeStatus {
    let config = rt.config.read().await;
    let snapshot = health_snapshot(rt);
    let bound = rt.resolved_ports_snapshot();
    let ports = &config.ports;
    let pid = Some(std::process::id());
    let frontend_port = if bound.frontend > 0 {
        bound.frontend
    } else {
        ports.frontend
    };
    let mitm_port = if bound.mitm > 0 {
        bound.mitm
    } else {
        ports.mitm
    };
    let upstream = upstream_state(rt, &snapshot).await;
    let watchdog_state = current_watchdog_health_state(rt, &snapshot);
    let external_change_flag = snapshot.phase == RuntimePhase::ExternalChange
        || rt
            .watchdog
            .lock()
            .ok()
            .is_some_and(|w| w.snapshot(watchdog_state).external_conflict_detected);
    RuntimeStatus {
        contract_version: qioqio_contract::CONTRACT_VERSION,
        gateway: snapshot.component(snapshot.gateway, ports.gateway, pid),
        frontend: snapshot.component(snapshot.frontend, frontend_port, pid),
        socks: snapshot.component(Some(HealthState::Disabled), ports.socks, None),
        mitm: snapshot.component(snapshot.mitm, mitm_port, pid),
        // 接管状态读 HealthSnapshot（t-takeover-apply；接管成功 → ok + 已
        // 接管服务；未接管 → disabled）。
        system_proxy: SystemProxyHealth {
            state: snapshot.system_proxy_state.unwrap_or(HealthState::Disabled),
            services: snapshot.system_proxy_services.clone(),
            external_change: if external_change_flag {
                Some(true)
            } else {
                None
            },
        },
        upstream: UpstreamHealth {
            state: upstream,
            url: explicit_upstream_display(ports),
        },
        internet: InternetHealth {
            state: HealthState::Disabled,
        },
        watchdog: WatchdogHealth {
            state: watchdog_state,
            pid: if matches!(watchdog_state, HealthState::Disabled) {
                None
            } else {
                Some(std::process::id())
            },
        },
        phase: snapshot.phase,
        daemon: Some(rt.build_info(true)),
    }
}

fn current_watchdog_health_state(
    rt: &Arc<DaemonRuntime>,
    snapshot: &HealthSnapshot,
) -> HealthState {
    if snapshot.phase == RuntimePhase::Stopped {
        return HealthState::Disabled;
    }
    if snapshot.phase == RuntimePhase::Failed {
        return HealthState::Down;
    }
    let conflict = snapshot.phase == RuntimePhase::ExternalChange
        || rt
            .watchdog
            .lock()
            .ok()
            .is_some_and(|w| w.snapshot(HealthState::Ok).external_conflict_detected);
    if conflict {
        HealthState::Degraded
    } else {
        HealthState::Ok
    }
}

fn explicit_upstream_display(ports: &PortsConfig) -> Option<String> {
    match ports.parse_upstream() {
        Ok(UpstreamSpec::Explicit { host, port }) => Some(format!("http://{host}:{port}")),
        _ => None,
    }
}

/// canonical AppConfig（契约 §3.1）。
async fn app_config(rt: &Arc<DaemonRuntime>) -> qioqio_contract::AppConfig {
    let config = rt.config.read().await;
    let settings = rt.settings.read().await;
    qioqio_contract::AppConfig {
        ports: config.ports.clone(),
        upstream: qioqio_contract::UpstreamSetting {
            url: config.ports.upstream.clone(),
        },
        ingress: settings.ingress.clone(),
        launch_at_login: config.launch_at_login,
    }
}

/// canonical AppSettings（ports/launchAtLogin 来自 config）。
async fn app_settings(rt: &Arc<DaemonRuntime>) -> qioqio_contract::AppSettings {
    // Keep lock order consistent with `app_config` (`config` -> `settings`) to avoid AB-BA deadlock.
    let config = rt.config.read().await;
    let settings = rt.settings.read().await;
    settings.to_app_settings(&config.ports, config.launch_at_login)
}

/// `PATCH /api/config`：校验 → 保存（原子 0600）→ 端口变更 409
/// `restart_required`（生效于下次启动；契约 §3.1）。
async fn patch_config(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let mut config = rt.config.write().await;
    let body = merge_partial_ports_body(body, &config.ports);
    let patch: ConfigPatch = match serde_json::from_value(body) {
        Ok(patch) => patch,
        Err(err) => {
            drop(config);
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(format!("invalid patch: {err}")),
                cors,
            );
        }
    };
    if let Some(ports) = &patch.ports
        && let Err(violations) = ports.validate()
    {
        drop(config);
        return error_response(
            StatusCode::BAD_REQUEST,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(violations_detail(&violations)),
            cors,
        );
    }
    let mut ports_changed = false;
    let mut upstream_changed = false;
    if let Some(ports) = &patch.ports
        && *ports != config.ports
    {
        upstream_changed = ports.upstream != config.ports.upstream;
        ports_changed = true;
        config.ports = ports.clone();
    }
    if let Some(launch) = patch.launch_at_login {
        config.launch_at_login = launch;
    }
    if let Err(err) = config.save(&rt.paths.config_file()) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
            cors,
        );
    }
    drop(config);
    if upstream_changed {
        let new_epoch = rt.upstream_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        rt.diagnostics.push(
            DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "upstream proxy configuration updated; established connections keep previous path",
            Some(format!(
                "upstream epoch incremented to {new_epoch}; restart daemon to bind new connections to updated upstream (established connections are not migrated)"
            )),
            Some(qioqio_contract::DiagnosticComponent::Upstream),
        );
    }
    rt.logger
        .info("config_patched", json!({"portsChanged": ports_changed}));
    if ports_changed {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::RESTART_REQUIRED)
                .with_detail("port change saved; restart the daemon to rebind listeners"),
            cors,
        );
    }
    let updated = app_config(rt).await;
    json_response(
        StatusCode::OK,
        serde_json::to_value(updated).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/experimental/babeltele`：读取实验性 BabelTele 按 Agent 模式配置与缓存统计。
fn get_babeltele(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snap = rt.babeltele.snapshot();
    json_response(
        StatusCode::OK,
        serde_json::to_value(snap).unwrap_or_default(),
        cors,
    )
}

/// `PATCH /api/experimental/babeltele`：更新单个或全部 Agent 的实验性 BabelTele 模式，
/// 并原子持久化到 `settings.json`（只影响新请求，不改变正在执行的请求）。
async fn patch_babeltele(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: BabelTeleConfigPatch = match serde_json::from_value(body) {
        Ok(patch) => patch,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(format!("invalid patch: {err}")),
                cors,
            );
        }
    };
    if patch.agent.is_none() && patch.agents.is_none() && patch.options.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            &ApiError::new(codes::INVALID_CONFIG)
                .with_detail("provide at least one of 'agent'+'mode', 'agents', or 'options'"),
            cors,
        );
    }
    if let Some(options) = &patch.options {
        let mut normalized = options.clone();
        if normalized.llm_min_segment_tokens == 0 {
            normalized.llm_min_segment_tokens = 2000;
        }
        rt.babeltele.set_options(normalized);
    }
    if let Some(agents) = &patch.agents {
        rt.babeltele.replace_agents(agents);
    }
    if let Some(agent) = &patch.agent {
        let trimmed = agent.trim();
        if trimmed.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail("agent key must not be empty"),
                cors,
            );
        }
        let Some(mode) = patch.mode else {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG)
                    .with_detail("'mode' is required when 'agent' is specified"),
                cors,
            );
        };
        rt.babeltele.set_agent_mode(trimmed, mode);
    }

    let snapshot = rt.babeltele.snapshot();
    {
        let mut settings = rt.settings.write().await;
        settings.babel_tele_agents = snapshot.agents.clone();
        settings.babel_tele_options = snapshot.options.clone();
        if let Err(err) = settings.save(&rt.paths.settings_file()) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    }
    rt.logger.info(
        "experimental_babeltele_updated",
        json!({
            "configuredAgents": snapshot.agents.len(),
            "mode": patch.mode,
            "backend": snapshot.options.compression_backend,
        }),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/fingerprints/profiles`：读取入站 JA4 观测画像、手工绑定与当前 QUIC 采集能力声明。
fn get_fingerprint_profiles(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snapshot = rt.attribution.snapshot();
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

/// `PUT /api/fingerprints/bindings`：新增或更新某个 JA4 的手工应用绑定并 0600 原子落盘。
fn put_fingerprint_binding(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let upsert: ManualBindingUpsert = match serde_json::from_value(body) {
        Ok(value) => value,
        Err(err) => return bad_request(&format!("invalid fingerprint binding body: {err}"), cors),
    };
    let now_ms = crate::events::now_unix_ms();
    match rt.attribution.upsert_binding(upsert, now_ms as f64) {
        Ok(snapshot) => {
            rt.logger.info(
                "fingerprint_binding_updated",
                json!({ "bindingsCount": snapshot.manual_bindings.len() }),
            );
            rt.bus.publish(
                "fingerprint_binding_updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "bindingsCount": snapshot.manual_bindings.len() }),
            );
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_default(),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

/// `DELETE /api/fingerprints/bindings/{ja4}`：撤销指定 JA4 的手工应用绑定。
fn delete_fingerprint_binding(
    rt: &Arc<DaemonRuntime>,
    ja4: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.attribution.remove_binding(ja4) {
        Ok(Some(snapshot)) => {
            rt.logger.info(
                "fingerprint_binding_removed",
                json!({ "ja4": ja4, "bindingsCount": snapshot.manual_bindings.len() }),
            );
            rt.bus.publish(
                "fingerprint_binding_removed",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "ja4": ja4, "bindingsCount": snapshot.manual_bindings.len() }),
            );
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_default(),
                cors,
            )
        }
        Ok(None) => not_found(cors),
        Err(err) => bad_request(&err, cors),
    }
}

/// `GET /api/fingerprints/egress`：读取 Egress TLS Profile 按目标配置与可用内置预设列表。
fn get_egress_tls(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snap = EgressTlsConfigSnapshot {
        profiles: rt.egress.snapshot(),
        available_presets: qioqio_gateway::AVAILABLE_EGRESS_PRESETS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(snap).unwrap_or_default(),
        cors,
    )
}

/// `PATCH /api/fingerprints/egress`：更新、替换或删除 Egress TLS Profile 绑定并原子落盘 `settings.json`。
async fn patch_egress_tls(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: EgressTlsConfigPatch = match serde_json::from_value(body) {
        Ok(patch) => patch,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(format!("invalid patch: {err}")),
                cors,
            );
        }
    };
    if patch.target.is_none() && patch.remove_target.is_none() && patch.profiles.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(
                "provide at least one of 'target'+'binding', 'removeTarget', or 'profiles'",
            ),
            cors,
        );
    }

    if let Some(profiles) = &patch.profiles {
        for (target, binding) in profiles {
            if target.trim().is_empty() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &ApiError::new(codes::INVALID_CONFIG)
                        .with_detail("egress target key must not be empty"),
                    cors,
                );
            }
            if let Err(reason) = qioqio_gateway::EgressTransportManager::validate_binding(binding) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &ApiError::new(codes::INVALID_CONFIG).with_detail(reason),
                    cors,
                );
            }
        }
    }
    if let Some(target) = &patch.target {
        if target.trim().is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail("target must not be empty"),
                cors,
            );
        }
        let Some(binding) = &patch.binding else {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG)
                    .with_detail("'binding' is required when 'target' is specified"),
                cors,
            );
        };
        if let Err(reason) = qioqio_gateway::EgressTransportManager::validate_binding(binding) {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(reason),
                cors,
            );
        }
    }

    if let Some(profiles) = &patch.profiles {
        rt.egress.replace_bindings(profiles);
    }
    if let Some(remove) = &patch.remove_target {
        rt.egress.remove_binding(remove);
    }
    if let (Some(target), Some(binding)) = (&patch.target, &patch.binding) {
        rt.egress.set_binding(target, binding.clone());
    }

    let snapshot = EgressTlsConfigSnapshot {
        profiles: rt.egress.snapshot(),
        available_presets: qioqio_gateway::AVAILABLE_EGRESS_PRESETS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };
    {
        let mut settings = rt.settings.write().await;
        settings.egress_tls_profiles = snapshot.profiles.clone();
        if let Err(err) = settings.save(&rt.paths.settings_file()) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    }
    rt.logger.info(
        "egress_tls_profiles_updated",
        json!({
            "configuredTargets": snapshot.profiles.len(),
        }),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/settings` / `PATCH /api/settings` 文档：
/// `PATCH /api/settings`。
///
/// 生效语义（t-settings-wire 如实披露）：gateway 侧超时窗口由
/// supervisor `start_runtime` 从 settings.timeout 派生（启动快照，
/// 见 `derive_timeouts`），本处理器只做「持久化 + 回显」，**不做热重载**
/// ——timeout（以及其他运行参数）改动在下次 daemon 启动时生效。
/// `settings_patched` 日志的 `gatewayAppliesOnNextStart` 字段标记本次
/// patch 是否触及该类参数（metadata-only）。
async fn patch_settings(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let current_ports = rt.config.read().await.ports.clone();
    let body = merge_partial_ports_body(body, &current_ports);
    let patch: SettingsPatch = match serde_json::from_value(body) {
        Ok(patch) => patch,
        Err(err) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(format!("invalid patch: {err}")),
                cors,
            );
        }
    };
    if let Some(ports) = &patch.ports
        && let Err(violations) = ports.validate()
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(violations_detail(&violations)),
            cors,
        );
    }
    if let Some(limit_mb) = patch.log_storage_limit_mb
        && !(MIN_LOG_STORAGE_LIMIT_MB..=MAX_LOG_STORAGE_LIMIT_MB).contains(&limit_mb)
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(format!(
                "logStorageLimitMb must be between {MIN_LOG_STORAGE_LIMIT_MB} and {MAX_LOG_STORAGE_LIMIT_MB}"
            )),
            cors,
        );
    }
    let mut settings = rt.settings.write().await;
    settings.apply_patch(&patch);
    if let Err(err) = settings.save(&rt.paths.settings_file()) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
            cors,
        );
    }
    let (new_limit_mb, new_retention) = (settings.log_storage_limit_mb, settings.log_retention);
    if patch.babel_tele_agents.is_some() {
        rt.babeltele.replace_agents(&settings.babel_tele_agents);
    }
    if patch.babel_tele_options.is_some() {
        rt.babeltele
            .set_options(settings.babel_tele_options.clone());
    }
    if patch.egress_tls_profiles.is_some() {
        rt.egress.replace_bindings(&settings.egress_tls_profiles);
    }
    drop(settings);
    if patch.log_storage_limit_mb.is_some() || patch.log_retention.is_some() {
        rt.requests.update_limits(new_limit_mb, new_retention);
    }
    if let Some(enabled) = patch.https_inspection {
        rt.plane.set_https_inspection(enabled);
    }
    if let Some(mode) = patch.traffic_mode {
        rt.plane.set_traffic_mode(mode);
    }
    // t-settings-wire：gateway 侧参数（timeout / storeBodies / devMode /
    // redact）都是 supervisor 启动快照，PATCH 后下次 daemon 启动生效
    // （无热重载）；披露进日志 metadata。
    let gateway_applies_on_next_start = patch.timeout.is_some()
        || patch.store_bodies.is_some()
        || patch.dev_mode.is_some()
        || patch.redact.is_some();
    let mut restart_required = false;
    let mut upstream_changed = false;
    if patch.ports.is_some() || patch.launch_at_login.is_some() {
        let mut config = rt.config.write().await;
        if let Some(ports) = &patch.ports
            && *ports != config.ports
        {
            upstream_changed = ports.upstream != config.ports.upstream;
            config.ports = ports.clone();
            restart_required = true;
        }
        if let Some(launch) = patch.launch_at_login {
            config.launch_at_login = launch;
        }
        if let Err(err) = config.save(&rt.paths.config_file()) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    }
    if upstream_changed {
        let new_epoch = rt.upstream_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        rt.diagnostics.push(
            DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "upstream proxy configuration updated; established connections keep previous path",
            Some(format!(
                "upstream epoch incremented to {new_epoch}; restart daemon to bind new connections to updated upstream"
            )),
            Some(qioqio_contract::DiagnosticComponent::Upstream),
        );
    }
    rt.bus.publish(
        "settings.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({
            "restartRequired": restart_required,
            "httpsInspection": patch.https_inspection,
            "trafficMode": patch.traffic_mode,
        }),
    );
    rt.logger.info(
        "settings_patched",
        json!({
            "restartRequired": restart_required,
            "gatewayAppliesOnNextStart": gateway_applies_on_next_start,
        }),
    );
    if restart_required {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::RESTART_REQUIRED)
                .with_detail("port change saved; restart the daemon to rebind listeners"),
            cors,
        );
    }
    let updated = app_settings(rt).await;
    json_response(
        StatusCode::OK,
        serde_json::to_value(updated).unwrap_or_default(),
        cors,
    )
}

fn violations_detail(violations: &[PortViolation]) -> String {
    violations
        .iter()
        .map(|v| format!("{}: {}", v.code, v.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `POST /api/shutdown`：202 后异步优雅停机（先回响应再触发）。
fn shutdown(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let runtime = Arc::clone(rt);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        runtime.request_shutdown();
    });
    respond_with(
        StatusCode::ACCEPTED,
        serde_json::to_value(ShutdownResponse {
            status: ShutdownStatus::ShuttingDown,
        })
        .unwrap_or_default(),
        cors,
    )
}

/// `GET /api/events`（SSE；15s 心跳；`Last-Event-ID` 续传；`?types=` 过滤）。
fn sse_response(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    headers: &HeaderMap,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let types_filter: Option<Vec<String>> = query_params(query)
        .into_iter()
        .find(|(key, _)| key == "types")
        .map(|(_, value)| {
            value
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect()
        });
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_event_seq);
    let start_seq = last_event_id.unwrap_or_else(|| rt.bus.current_seq());
    let bus = Arc::clone(&rt.bus);
    let heartbeat_every = rt.sse_heartbeat;
    let filter = types_filter;
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let passes = |stored: &StoredEvent| {
            filter
                .as_ref()
                .is_none_or(|types| types.contains(&stored.event.r#type))
        };
        for stored in bus.replay_after(start_seq) {
            if passes(&stored) && tx.send(frame(&stored)).await.is_err() {
                return;
            }
        }
        let mut live = bus.subscribe();
        let mut ticker = tokio::time::interval(heartbeat_every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await; // 第一次 tick 立即返回，丢弃。
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if tx.send(heartbeat()).await.is_err() {
                        return;
                    }
                }
                event = live.recv() => match event {
                    Ok(stored) => {
                        if passes(&stored) && tx.send(frame(&stored)).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // 慢消费者丢帧：如实注释提示（不伪造连续性）。
                        if tx.send(Bytes::from_static(b": lagged\n\n")).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    });
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/event-stream")
        .header(http::header::CACHE_CONTROL, "no-store")
        .header(
            qioqio_contract::CONTRACT_HEADER,
            qioqio_contract::CONTRACT_HEADER_VALUE,
        );
    if let Some(cors) = cors {
        for (name, value) in cors {
            builder = builder.header(name, value);
        }
    }
    builder.body(SseBody::new(rx).boxed_unsync()).unwrap()
}

fn parse_event_seq(raw: &str) -> Option<u64> {
    raw.trim()
        .strip_prefix("evt-")
        .or_else(|| Some(raw.trim()))
        .and_then(|text| text.parse().ok())
}

/// `POST|GET /api/diagnostics/checks`。
async fn diagnostics_checks(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let request: DiagnosticsCheckRequest = match body {
        Some(body) => match serde_json::from_value(body) {
            Ok(parsed) => parsed,
            Err(err) => return bad_request(&format!("invalid body: {err}"), cors),
        },
        None => DiagnosticsCheckRequest::default(),
    };
    let wanted: Vec<String> = request
        .checks
        .filter(|checks| !checks.is_empty())
        .unwrap_or_else(|| DEFAULT_CHECKS.iter().map(|s| (*s).to_string()).collect());
    let mut results = Vec::new();
    for id in wanted {
        let result = match id.as_str() {
            "ports" => check_ports(rt).await,
            "config_file" => check_config_file(rt).await,
            "ca" => check_ca(rt),
            "upstream" => check_upstream(rt).await,
            "system_proxy" => check_system_proxy(rt),
            "internet" => check_internet().await,
            other => DiagnosticsCheckResult {
                id: other.to_string(),
                ok: false,
                level: DiagnosticLevel::Warn,
                title: "unknown check id".to_string(),
                detail: None,
            },
        };
        results.push(result);
    }
    let response = DiagnosticsCheckResponse { results };
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or_default(),
        cors,
    )
}

fn check_system_proxy(rt: &Arc<DaemonRuntime>) -> DiagnosticsCheckResult {
    let snapshot = health_snapshot(rt);
    let wd_state = current_watchdog_health_state(rt, &snapshot);
    let watchdog = rt
        .watchdog
        .lock()
        .map(|w| w.snapshot(wd_state))
        .unwrap_or_default();
    if watchdog.external_conflict_detected || snapshot.phase == RuntimePhase::ExternalChange {
        return DiagnosticsCheckResult {
            id: "system_proxy".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            title: "system proxy externally modified (ownership yielded cleanly)".to_string(),
            detail: watchdog.last_action_reason,
        };
    }
    if rt.proxy_transaction.active_summary().is_some()
        || snapshot.system_proxy_state == Some(HealthState::Ok)
    {
        return DiagnosticsCheckResult {
            id: "system_proxy".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: format!(
                "system proxy active ({} services; anti-flap watchdog armed)",
                snapshot.system_proxy_services.len()
            ),
            detail: None,
        };
    }
    if rt.proxy.backend().is_none() {
        DiagnosticsCheckResult {
            id: "system_proxy".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "system proxy not taken over (services-only mode; journal & CAS ready)"
                .to_string(),
            detail: Some(
                "production OS backend is inactive unless explicitly invoked by user takeover"
                    .to_string(),
            ),
        }
    } else {
        DiagnosticsCheckResult {
            id: "system_proxy".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "system proxy backend wired and idle (snapshot/CAS recovery ready)".to_string(),
            detail: None,
        }
    }
}

/// `GET /api/network/compatibility`：汇聚 Watchdog、QUIC/JA4、TLS Pinning、上游共存与分平台能力矩阵。
async fn get_network_compatibility(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let h_snap = health_snapshot(rt);
    let wd_state = current_watchdog_health_state(rt, &h_snap);
    let watchdog = rt
        .watchdog
        .lock()
        .map(|w| w.snapshot(wd_state))
        .unwrap_or_default();
    let quic = rt.quic_observer.snapshot();
    let tls = TlsCompatibilitySnapshot {
        pinning_policy: "safe_passthrough_never_bypass_pinning".to_string(),
        available_egress_presets: qioqio_gateway::AVAILABLE_EGRESS_PRESETS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        egress_impersonation_modes: vec![
            "standard_native_rustls".to_string(),
            "observed_ingress_hint".to_string(),
            "explicit_profile".to_string(),
            "custom_tls_options".to_string(),
        ],
        handshake_failures: rt.tls_compat.snapshot(),
    };
    let config = rt.config.read().await;
    let configured_upstream = config.ports.upstream.clone();
    drop(config);
    let resolved_upstream = rt.resolved_upstream.read().await.display();
    let upstream = UpstreamCoexistenceStatus {
        configured_upstream,
        resolved_upstream,
        current_epoch: rt.upstream_epoch.load(Ordering::Acquire),
        established_connection_migration: "not_supported_new_connections_only".to_string(),
        loop_guard_ports: loop_guard_ports(rt).await,
        last_probe: rt.upstream_probe_diag.lock().ok().and_then(|g| g.clone()),
    };

    let snapshot = NetworkCompatibilitySnapshot {
        contract_version: qioqio_contract::CONTRACT_VERSION,
        watchdog,
        quic,
        tls,
        upstream,
        platform_matrix: qioqio_platform::platform_network_capabilities(),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

/// `POST /api/network/quic/inspect`：解密并分类 QUIC Initial 数据报（分离指纹状态与 passthrough_only MITM 状态）。
fn inspect_network_quic(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: QuicInspectRequest = match serde_json::from_value(body) {
        Ok(v) => v,
        Err(err) => return bad_request(&format!("invalid QUIC inspect request: {err}"), cors),
    };
    if req.datagrams_hex.len() > 16 {
        return bad_request("at most 16 datagrams may be inspected per call", cors);
    }
    let mut decoded: Vec<Vec<u8>> = Vec::with_capacity(req.datagrams_hex.len());
    for (idx, hex_str) in req.datagrams_hex.iter().enumerate() {
        match decode_hex_bytes(hex_str) {
            Ok(bytes) if bytes.len() <= 64 * 1024 => decoded.push(bytes),
            Ok(_) => {
                return bad_request(&format!("datagram #{idx} exceeds 64 KiB cap"), cors);
            }
            Err(reason) => {
                return bad_request(&format!("datagram #{idx} invalid hex: {reason}"), cors);
            }
        }
    }
    let refs: Vec<&[u8]> = decoded.iter().map(Vec::as_slice).collect();
    let outcome = rt.quic_observer.inspect_samples(&refs);
    json_response(
        StatusCode::OK,
        serde_json::to_value(outcome).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/network/quic`：查询实时 UDP/QUIC 安全透传中继状态与观测快照。
fn get_network_quic(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (running, listen_addr, upstream_addr) = {
        let listeners = rt
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match listeners.quic_relay.as_ref() {
            Some(handle) => (
                true,
                Some(handle.local_addr().to_string()),
                Some(handle.upstream_addr().to_string()),
            ),
            None => (false, None, None),
        }
    };
    let snapshot = rt.quic_observer.snapshot();
    json_response(
        StatusCode::OK,
        json!({
            "running": running,
            "listenAddr": listen_addr,
            "upstreamAddr": upstream_addr,
            "mitmStatus": "passthrough_only",
            "snapshot": snapshot,
        }),
        cors,
    )
}

/// `POST /api/network/quic/relay`：运行期启动或停止 UDP/QUIC 安全透传中继（只做环回 UDP 透传，不做 HTTP/3 MITM）。
async fn control_network_quic_relay(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    match action {
        "stop" => {
            let prev = rt
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .quic_relay
                .take();
            if let Some(handle) = prev {
                handle.shutdown();
            }
            let _ = rt.write_runtime_ports_file();
            rt.bus.publish(
                "quic.relay.changed",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "running": false }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "running": false,
                    "listenAddr": Value::Null,
                    "upstreamAddr": Value::Null,
                    "snapshot": rt.quic_observer.snapshot(),
                }),
                cors,
            )
        }
        "start" => {
            let Some(up_str) = body
                .get("upstream")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return bad_request("upstream SocketAddr is required for action=start", cors);
            };
            let upstream: std::net::SocketAddr = match up_str.parse() {
                Ok(addr) => addr,
                Err(err) => return bad_request(&format!("invalid upstream address: {err}"), cors),
            };
            let listen_str = body
                .get("listen")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("127.0.0.1:0");
            let listen: std::net::SocketAddr = match listen_str.parse() {
                Ok(addr) => addr,
                Err(err) => return bad_request(&format!("invalid listen address: {err}"), cors),
            };
            if !listen.ip().is_loopback() {
                return bad_request(
                    "QUIC relay Control API only allows loopback listen addresses (127.0.0.1 / ::1)",
                    cors,
                );
            }

            // 先停旧实例（锁外释放），再异步绑定新 UDP Socket。
            let prev = rt
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .quic_relay
                .take();
            if let Some(handle) = prev {
                handle.shutdown();
            }

            let handle = match qioqio_gateway::QuicPassthroughRelay::bind(
                listen,
                upstream,
                Arc::clone(&rt.quic_observer),
            )
            .await
            {
                Ok(h) => h,
                Err(err) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &ApiError::new(codes::INTERNAL)
                            .with_detail(format!("failed to bind QUIC relay: {err}")),
                        cors,
                    );
                }
            };
            let actual_listen = handle.local_addr().to_string();
            {
                let mut listeners = rt
                    .listeners
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                listeners.quic_relay = Some(handle);
            }
            let _ = rt.write_runtime_ports_file();
            rt.bus.publish(
                "quic.relay.changed",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "running": true, "listenAddr": actual_listen }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "running": true,
                    "listenAddr": actual_listen,
                    "upstreamAddr": upstream.to_string(),
                    "mitmStatus": "passthrough_only",
                    "snapshot": rt.quic_observer.snapshot(),
                }),
                cors,
            )
        }
        other => bad_request(
            &format!("unsupported action '{other}'; expected 'start' or 'stop'"),
            cors,
        ),
    }
}

/// `POST /api/network/upstream/probe`：主动探测指定或当前上游代理（HTTP CONNECT / SOCKS5 / 环路 / DNS / 不可达）。
async fn probe_network_upstream(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let explicit_raw = body
        .as_ref()
        .and_then(|v| v.get("upstream"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let (route, is_current) = if let Some(raw) = explicit_raw {
        match qioqio_gateway::UpstreamRoute::parse_probe_str(&raw) {
            Ok(parsed) => (parsed, false),
            Err(msg) => return bad_request(&msg, cors),
        }
    } else {
        (rt.resolved_upstream.read().await.clone(), true)
    };

    let service_ports = loop_guard_ports(rt).await;

    let connector = qioqio_gateway::upstream::UpstreamConnector::new(route, Duration::from_secs(3))
        .with_epoch(rt.upstream_epoch.load(Ordering::Acquire));
    let diag = connector.probe(&service_ports).await;

    if is_current && let Ok(mut guard) = rt.upstream_probe_diag.lock() {
        *guard = Some(diag.clone());
    }

    json_response(
        StatusCode::OK,
        serde_json::to_value(diag).unwrap_or_default(),
        cors,
    )
}

async fn loop_guard_ports(rt: &Arc<DaemonRuntime>) -> Vec<u16> {
    let mut ports: std::collections::BTreeSet<u16> = {
        let config = rt.config.read().await;
        config
            .ports
            .service_ports()
            .iter()
            .copied()
            .filter(|&p| p != 0)
            .collect()
    };
    let live = rt.resolved_ports_snapshot();
    for port in [live.frontend, live.mitm, live.control] {
        if port != 0 {
            ports.insert(port);
        }
    }
    ports.into_iter().collect()
}

fn decode_hex_bytes(raw: &str) -> std::result::Result<Vec<u8>, &'static str> {
    let clean: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let trimmed = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
        .unwrap_or(&clean);
    if !trimmed.len().is_multiple_of(2) {
        return Err("odd hex string length");
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for idx in (0..trimmed.len()).step_by(2) {
        let byte = u8::from_str_radix(&trimmed[idx..idx + 2], 16)
            .map_err(|_| "non-hex character encountered")?;
        out.push(byte);
    }
    Ok(out)
}

async fn check_ports(rt: &Arc<DaemonRuntime>) -> DiagnosticsCheckResult {
    let config = rt.config.read().await;
    match config.ports.validate() {
        Ok(()) => DiagnosticsCheckResult {
            id: "ports".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "port configuration valid".to_string(),
            detail: None,
        },
        Err(violations) => DiagnosticsCheckResult {
            id: "ports".to_string(),
            ok: false,
            level: DiagnosticLevel::Error,
            title: "port configuration invalid".to_string(),
            detail: Some(violations_detail(&violations)),
        },
    }
}

async fn check_config_file(rt: &Arc<DaemonRuntime>) -> DiagnosticsCheckResult {
    match crate::config::load_readonly(&rt.paths.config_file()) {
        Ok(_) => DiagnosticsCheckResult {
            id: "config_file".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "config file readable".to_string(),
            detail: None,
        },
        Err(err) => DiagnosticsCheckResult {
            id: "config_file".to_string(),
            ok: false,
            level: DiagnosticLevel::Error,
            title: "config file unreadable".to_string(),
            detail: Some(err.to_string()),
        },
    }
}

fn check_ca(rt: &Arc<DaemonRuntime>) -> DiagnosticsCheckResult {
    let store = rt.paths.ca_store();
    let missing = !store.cert_path().exists() || !store.key_path().exists();
    if missing {
        return DiagnosticsCheckResult {
            id: "ca".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            title: "CA material missing".to_string(),
            detail: Some(format!("expected under {}", store.dir().display())),
        };
    }
    match store.key_mode_is_private() {
        Ok(true) => DiagnosticsCheckResult {
            id: "ca".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "CA material present, key 0600".to_string(),
            detail: None,
        },
        Ok(false) => DiagnosticsCheckResult {
            id: "ca".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            title: "CA key permissions too open".to_string(),
            detail: Some(store.key_path().display().to_string()),
        },
        Err(err) => DiagnosticsCheckResult {
            id: "ca".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            title: "CA store audit failed".to_string(),
            detail: Some(err.to_string()),
        },
    }
}

async fn check_upstream(rt: &Arc<DaemonRuntime>) -> DiagnosticsCheckResult {
    let config = rt.config.read().await;
    match config.ports.parse_upstream() {
        Ok(UpstreamSpec::Explicit { host, port }) => {
            let reachable = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::net::TcpStream::connect((host.as_str(), port)),
            )
            .await
            .is_ok_and(|result| result.is_ok());
            if reachable {
                DiagnosticsCheckResult {
                    id: "upstream".to_string(),
                    ok: true,
                    level: DiagnosticLevel::Ok,
                    title: format!("upstream reachable at {host}:{port}"),
                    detail: None,
                }
            } else {
                DiagnosticsCheckResult {
                    id: "upstream".to_string(),
                    ok: false,
                    level: DiagnosticLevel::Error,
                    title: "upstream unreachable".to_string(),
                    detail: Some(format!("tcp connect to {host}:{port} failed or timed out")),
                }
            }
        }
        Ok(UpstreamSpec::Auto) => DiagnosticsCheckResult {
            id: "upstream".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            // t-upstream-scutil 后本检查仍是 config 级（不重复执行 scutil）：
            // 启动期已由 supervisor 经只读 scutil 解析，回退时留有
            // `upstream_auto_resolved_direct` 诊断；这里如实指路而非谎报。
            title: "upstream=auto resolved at startup (read-only scutil; failures fall back to direct)"
                .to_string(),
            detail: Some(
                "config-level check; the actual startup outcome is in the upstream_auto_resolved_direct diagnostic when a fallback happened"
                    .to_string(),
            ),
        },
        Ok(UpstreamSpec::Direct) => DiagnosticsCheckResult {
            id: "upstream".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "direct upstream (none)".to_string(),
            detail: None,
        },
        Err(violation) => DiagnosticsCheckResult {
            id: "upstream".to_string(),
            ok: false,
            level: DiagnosticLevel::Error,
            title: "upstream invalid".to_string(),
            detail: Some(format!("{}: {}", violation.code, violation.message)),
        },
    }
}

async fn check_internet() -> DiagnosticsCheckResult {
    let reachable = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect("1.1.1.1:443"),
    )
    .await
    .is_ok_and(|result| result.is_ok());
    if reachable {
        DiagnosticsCheckResult {
            id: "internet".to_string(),
            ok: true,
            level: DiagnosticLevel::Ok,
            title: "internet reachable".to_string(),
            detail: None,
        }
    } else {
        DiagnosticsCheckResult {
            id: "internet".to_string(),
            ok: false,
            level: DiagnosticLevel::Warn,
            title: "internet probe failed (tcp 1.1.1.1:443)".to_string(),
            detail: None,
        }
    }
}

/// `GET /api/requests`。
fn requests(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let params = query_params(query);
    let parse_u64 = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, v)| v.parse::<u64>().ok())
    };
    let limit = params
        .iter()
        .find(|(key, _)| key == "limit")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(50);
    let filter = RequestFilter {
        limit,
        since_id: param_str(&params, "sinceId"),
        agent_id: param_str(&params, "agentId"),
        endpoint_id: param_str(&params, "endpointId"),
        status: param_str(&params, "status")
            .and_then(|raw| serde_json::from_value::<RequestStatus>(Value::String(raw)).ok()),
        modified_only: params
            .iter()
            .find(|(key, _)| key == "modifiedOnly")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(false),
        model_only: params
            .iter()
            .find(|(key, _)| key == "modelOnly")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(false),
        exclude_passthrough: params
            .iter()
            .find(|(key, _)| key == "excludePassthrough")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(false),
        q: param_str(&params, "q"),
        from: parse_u64("from"),
        to: parse_u64("to"),
        provider: param_str(&params, "provider"),
        model: param_str(&params, "model"),
        protocol: param_str(&params, "protocol"),
        sort: param_str(&params, "sort"),
    };
    let (logs, next_since_id, total_matched) = rt.requests.query_filtered(&filter);
    // 列表只给元数据：正文与开发模式字段（devMode 下正文不截断）只在
    // `GET /api/requests/{id}`，避免列表载荷随行数线性膨胀。
    let enriched_meta: Vec<RequestLog> = logs
        .into_iter()
        .map(|mut log| {
            enrich_request_log(&mut log, &rt.models);
            log.without_payload()
        })
        .collect();
    let page = RequestsPage {
        requests: enriched_meta,
        next_since_id,
        total_matched: Some(total_matched),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(page).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/requests/{id}`：读取单条完整详情（按真实价格与会话补充元信息，透传连接不伪造正文）。
fn request_detail(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(mut log) = rt.requests.get(id) else {
        return not_found(cors);
    };
    enrich_request_log(&mut log, &rt.models);
    if log.status == RequestStatus::Tunnel
        || matches!(
            log.strategy,
            RequestStrategy::Passthrough | RequestStrategy::Bypass
        )
    {
        log.request_body = None;
        log.response_body = None;
    }
    json_response(
        StatusCode::OK,
        serde_json::to_value(log).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/usage`。
fn usage(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let params = query_params(query);
    let from = params
        .iter()
        .find(|(key, _)| key == "from")
        .and_then(|(_, v)| v.parse().ok());
    let to = params
        .iter()
        .find(|(key, _)| key == "to")
        .and_then(|(_, v)| v.parse().ok());
    let group_by = params
        .iter()
        .find(|(key, _)| key == "groupBy")
        .and_then(|(_, v)| serde_json::from_value::<UsageGroupBy>(Value::String(v.clone())).ok())
        .unwrap_or_default();
    let report = rt
        .requests
        .usage_with_pricing(from, to, group_by, &rt.models);
    json_response(
        StatusCode::OK,
        serde_json::to_value(report).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/sessions`：列出可追溯会话列表及用量统计。
fn sessions_list(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let params = query_params(query);
    let from = params
        .iter()
        .find(|(key, _)| key == "from")
        .and_then(|(_, v)| v.parse().ok());
    let to = params
        .iter()
        .find(|(key, _)| key == "to")
        .and_then(|(_, v)| v.parse().ok());
    let agent_id = param_str(&params, "agentId");
    let q = param_str(&params, "q");
    let limit = params
        .iter()
        .find(|(key, _)| key == "limit")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(50);
    let page = rt.requests.list_sessions(
        from,
        to,
        agent_id.as_deref(),
        q.as_deref(),
        limit,
        &rt.models,
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(page).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/sessions/{id}`：读取单会话关联请求时间线。
fn session_detail(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(detail) = rt.requests.get_session(id, &rt.models) else {
        return not_found(cors);
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(detail).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/storage/media/{sha256}`：读取已剥离的独立媒体附件（原始二进制）。
fn storage_media(
    rt: &Arc<DaemonRuntime>,
    sha256: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    if !crate::storage::is_valid_sha256_hex(sha256) {
        return bad_request("invalid media sha256", cors);
    }
    let Some((mime, bytes)) = rt.requests.read_media(sha256) else {
        return not_found(cors);
    };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(
            qioqio_contract::CONTRACT_HEADER,
            qioqio_contract::CONTRACT_HEADER_VALUE,
        )
        .header(http::header::CONTENT_TYPE, mime.as_str())
        .header(
            http::header::CACHE_CONTROL,
            "public, max-age=31536000, immutable",
        );
    if let Some(cors) = cors {
        for (name, value) in cors {
            builder = builder.header(name, value);
        }
    }
    builder.body(full_body(Bytes::from(bytes))).unwrap()
}

/// `GET /api/policy`：evaluator 输入快照（与数据面共享 PolicyPlane 唯一快照）。
fn policy_snapshot(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snap = rt.plane.snapshot();
    let rules_doc = snap.rules.to_document();
    let endpoints: Vec<Value> = snap
        .endpoints
        .endpoints()
        .iter()
        .map(|endpoint| {
            serde_json::to_value(
                endpoint.to_contract(qioqio_policy::defaults::BUILTIN_ENDPOINT_IDS),
            )
            .unwrap_or_default()
        })
        .collect();
    let providers: Vec<Value> = provider_views(rt);
    let snapshot = json!({
        "rules": serde_json::to_value(rules_doc).unwrap_or_default(),
        "endpoints": {"version": 1, "endpoints": endpoints},
        "providers": {"version": 1, "providers": providers},
        "bypass": serde_json::to_value(snap.bypass.bypass_snapshot()).unwrap_or_default(),
        "models": rt.models.selection_snapshot()
    });
    json_response(StatusCode::OK, snapshot, cors)
}

/// `POST /api/rules/dry-run`（唯一 PolicyEvaluator；无副作用）。
async fn dry_run(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let input: DryRunInput = match serde_json::from_value(body) {
        Ok(input) => input,
        Err(err) => return bad_request(&format!("invalid dry-run input: {err}"), cors),
    };
    let snap = rt.plane.snapshot();
    let evaluator =
        qioqio_policy::PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref())
            .with_traffic_mode(rt.plane.traffic_mode());
    let mut response = evaluator.dry_run(&snap.endpoints, &input, "", false);
    let maybe_group_id = response
        .primary
        .provider
        .as_deref()
        .and_then(|p| p.strip_prefix("group:"))
        .map(ToOwned::to_owned);
    if let Some(gid) = maybe_group_id {
        let exp = rt
            .routing
            .explain_route(
                crate::routing::ExplainRouteInput {
                    group_id: Some(gid),
                    matched_rule_id: response.primary.selected_rule_id.clone(),
                    agent_id: input.app_stable_key.clone(),
                    requested_model: response.primary.original_model.clone(),
                    use_intent: Some(false),
                    ..crate::routing::ExplainRouteInput::default()
                },
                &rt.plane,
                &rt.models,
                &rt.subscriptions,
                &rt.key_store,
                unix_seconds(),
            )
            .await;
        response.primary.routing_explanation = Some(exp.clone());
        if response.phases.request.selected_rule_id == response.primary.selected_rule_id {
            response.phases.request.routing_explanation = Some(exp);
        }
    }
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/providers`（无 key：只有 keyStored 布尔）。
fn provider_views(rt: &Arc<DaemonRuntime>) -> Vec<Value> {
    let Some(providers) = rt.plane.providers() else {
        return Vec::new();
    };
    providers
        .list()
        .iter()
        .map(|provider| serde_json::to_value(providers.to_contract(provider)).unwrap_or_default())
        .collect()
}

// ---------------------------------------------------------------------------
// Stage 02：Agent 发现 / 应用管理 / 未知进程处置 / Profiles / Console Launch
// ---------------------------------------------------------------------------

fn discovery_list(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    rt.scan_local_agents();
    let rules = rt.plane.rules();
    let apps = rt
        .agents
        .list_agents(&rules, rt.system_proxy_context.process.as_ref());
    json_response(StatusCode::OK, json!({ "applications": apps }), cors)
}

fn get_application(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let rules = rt.plane.rules();
    let Some(app) = rt
        .agents
        .get_agent(&id, &rules, rt.system_proxy_context.process.as_ref())
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("application '{id}' not found")),
            cors,
        );
    };
    json_response(StatusCode::OK, json!({ "application": app }), cors)
}

fn create_application(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let kind = body
        .get("kind")
        .and_then(|v| serde_json::from_value::<AgentKind>(v.clone()).ok())
        .unwrap_or(AgentKind::Custom);
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let bundle_id = body
        .get("bundleId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let endpoint = body
        .get("endpoint")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let site_url = body
        .get("siteUrl")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let site_domains = body
        .get("siteDomains")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let favicon_url = body
        .get("faviconUrl")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let site_adapter_id = body
        .get("siteAdapterId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let protocol_capability = body.get("protocolCapability").and_then(|v| {
        serde_json::from_value::<qioqio_contract::WebProtocolCapability>(v.clone()).ok()
    });
    let mitm_authorized = body
        .get("mitmAuthorized")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let capability_policy = body
        .get("capabilityPolicy")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let template_id = body
        .get("templateId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let rules = rt.plane.rules();
    match rt.agents.create_manual_agent_ext(
        crate::agents::ManualAgentInput {
            name,
            kind,
            path,
            bundle_id,
            endpoint,
            site_url,
            site_domains,
            favicon_url,
            site_adapter_id,
            protocol_capability,
            mitm_authorized,
            capability_policy,
            template_id,
        },
        &rules,
        rt.system_proxy_context.process.as_ref(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(app) => {
            rt.plane
                .update_web_targets(rt.agents.registered_web_targets());
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "agentId": app.id, "kind": app.kind }),
            );
            json_response(StatusCode::CREATED, json!({ "application": app }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_application(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let strategy = if let Some(raw_strategy) = body.get("strategy") {
        match serde_json::from_value::<Strategy>(raw_strategy.clone()) {
            Ok(parsed) => Some(parsed),
            Err(err) => return bad_request(&format!("invalid strategy: {err}"), cors),
        }
    } else if let Some(legacy_policy) = body.get("policy").and_then(Value::as_str) {
        match legacy_policy {
            "inherit" => Some(Strategy::Inherit),
            "bypass_llm" | "bypass_all" => Some(Strategy::Bypass),
            other => {
                return bad_request(&format!("unsupported legacy policy '{other}'"), cors);
            }
        }
    } else {
        None
    };

    let patch = crate::agents::AgentPatchInput {
        name: body
            .get("name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        pinned: body.get("pinned").and_then(Value::as_bool),
        hidden_from_dock: body.get("hiddenFromDock").and_then(Value::as_bool),
        strategy,
        capability_policy: body
            .get("capabilityPolicy")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        mitm_authorized: body.get("mitmAuthorized").and_then(Value::as_bool),
        site_url: body
            .get("siteUrl")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        site_domains: body
            .get("siteDomains")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            }),
    };
    let rules_path = rt.paths.rules_file();
    match rt.agents.patch_agent(
        &id,
        patch,
        &rt.plane,
        &rules_path,
        rt.system_proxy_context.process.as_ref(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(Some(app)) => {
            rt.plane
                .update_web_targets(rt.agents.registered_web_targets());
            let _ = rt.tool_runtime.cancel_disallowed_by_current_policy();
            rt.skill_runtime.invalidate_all();
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "agentId": app.id }),
            );
            json_response(StatusCode::OK, json!({ "application": app }), cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("application '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_application(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let rules_path = rt.paths.rules_file();
    match rt.agents.delete_agent(&id, &rt.plane, &rules_path) {
        Ok(true) => {
            rt.plane
                .update_web_targets(rt.agents.registered_web_targets());
            let _ = rt.tool_runtime.cancel_disallowed_by_current_policy();
            rt.skill_runtime.invalidate_all();
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "deletedAgentId": id }),
            );
            json_response(StatusCode::OK, json!({ "deleted": true }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("application '{id}' not found")),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn list_agent_templates(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let templates = rt.agents.list_templates();
    json_response(StatusCode::OK, json!({ "templates": templates }), cors)
}

fn list_observed_sites_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let sites = rt.agents.list_observed_sites(&rt.requests);
    json_response(StatusCode::OK, json!({ "sites": sites }), cors)
}

fn ignore_observed_site_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let raw_host = body
        .get("canonicalHost")
        .or_else(|| body.get("host"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let ignored = body
        .get("ignored")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    match rt.agents.set_observed_site_ignored(raw_host, ignored) {
        Ok(canonical_host) => {
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "canonicalHost": canonical_host, "ignored": ignored }),
            );
            json_response(
                StatusCode::OK,
                json!({ "ok": true, "canonicalHost": canonical_host, "ignored": ignored }),
                cors,
            )
        }
        Err(detail) if detail.contains("invalid") => bad_request(&detail, cors),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn inspect_agent_path_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let raw_path = body
        .as_ref()
        .and_then(|v| v.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let result = rt.agents.inspect_agent_path(raw_path);
    json_response(
        StatusCode::OK,
        serde_json::to_value(result).unwrap_or_default(),
        cors,
    )
}

fn apply_application_profile(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let profile_id = body
        .get("profileId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let rules_path = rt.paths.rules_file();
    match rt.agents.apply_profile(
        &id,
        profile_id,
        &rt.plane,
        &rules_path,
        rt.system_proxy_context.process.as_ref(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(Some(app)) => {
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "agentId": app.id, "profileId": app.active_profile_id }),
            );
            json_response(StatusCode::OK, json!({ "application": app }), cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("application '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn unknown_agents_list(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let list = rt.agents.list_unknown();
    json_response(
        StatusCode::OK,
        serde_json::to_value(list).unwrap_or_else(|_| Value::Array(Vec::new())),
        cors,
    )
}

fn ignore_unknown_agent(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let ignored = body
        .as_ref()
        .and_then(|v| v.get("ignored"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    match rt.agents.set_unknown_ignored(&id, ignored) {
        Ok(true) => {
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "unknownId": id, "ignored": ignored }),
            );
            json_response(StatusCode::OK, json!({ "ok": true }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("unknown process '{id}' not found")),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn convert_unknown_agent(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let name = body
        .as_ref()
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str);
    let kind = body
        .as_ref()
        .and_then(|v| v.get("kind"))
        .and_then(|v| serde_json::from_value::<AgentKind>(v.clone()).ok());
    let set_bypass = body
        .as_ref()
        .and_then(|v| v.get("bypass"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rules_path = rt.paths.rules_file();
    match rt.agents.convert_unknown(
        &id,
        name,
        kind,
        set_bypass,
        &rt.plane,
        &rules_path,
        rt.system_proxy_context.process.as_ref(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(Some(app)) => {
            rt.bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "agentId": app.id }),
            );
            json_response(StatusCode::OK, json!({ "application": app }), cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("unknown process '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn list_agent_profiles(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let profiles = rt.agents.list_profiles();
    json_response(StatusCode::OK, json!({ "profiles": profiles }), cors)
}

fn upsert_agent_profile(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let id = body.get("id").and_then(Value::as_str);
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let agent_id = body.get("agentId").and_then(Value::as_str);
    let description = body.get("description").and_then(Value::as_str);
    let Some(strategy_val) = body.get("strategy") else {
        return bad_request("profile requires a strategy object", cors);
    };
    let strategy: Strategy = match serde_json::from_value(strategy_val.clone()) {
        Ok(s) => s,
        Err(err) => return bad_request(&format!("invalid profile strategy: {err}"), cors),
    };
    match rt.agents.upsert_profile(
        id,
        name,
        agent_id,
        strategy,
        description,
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(profile) => json_response(StatusCode::CREATED, json!({ "profile": profile }), cors),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_agent_profile(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.agents.delete_profile(&id) {
        Ok(true) => json_response(StatusCode::OK, json!({ "deleted": true }), cors),
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("agent profile '{id}' not found")),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn launch_list(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let sessions = rt.launch.list(rt.system_proxy_context.process.as_ref());
    json_response(StatusCode::OK, json!({ "sessions": sessions }), cors)
}

fn launch_get(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(session) = rt.launch.get(&id, rt.system_proxy_context.process.as_ref()) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("launch session '{id}' not found")),
            cors,
        );
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(session).unwrap_or_default(),
        cors,
    )
}

async fn launch_start(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: crate::launch::LaunchRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid launch request: {err}"), cors),
    };
    let Some(deps) = rt.launch_deps().await else {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new("services_not_running")
                .with_detail("gateway listeners are not bound; cannot allocate launch proxy"),
            cors,
        );
    };
    match rt.launch.start(req, deps).await {
        Ok(session) => json_response(
            StatusCode::CREATED,
            serde_json::to_value(session).unwrap_or_default(),
            cors,
        ),
        Err(crate::launch::LaunchError::BadRequest(detail)) => bad_request(&detail, cors),
        Err(crate::launch::LaunchError::PermissionDenied(detail)) => error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new("permission_denied").with_detail(detail),
            cors,
        ),
        Err(crate::launch::LaunchError::GatewayUnavailable(detail)) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &ApiError::new("launch_pool_exhausted").with_detail(detail),
            cors,
        ),
        Err(crate::launch::LaunchError::Internal(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn launch_stop(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(session) = rt.launch.stop(&id, &rt.agents, &rt.bus) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("launch session '{id}' not found")),
            cors,
        );
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(session).unwrap_or_default(),
        cors,
    )
}

// ---------------------------------------------------------------------------
// Stage 03：Provider / Keychain / Model Catalog / Official Subscriptions
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProviderReq {
    id: String,
    #[serde(default)]
    name: String,
    base_url: String,
    #[serde(default = "default_provider_protocol")]
    protocol: qioqio_contract::ProviderProtocol,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    local: bool,
    #[serde(default = "default_provider_enabled")]
    enabled: bool,
    #[serde(default)]
    price: Option<(f64, f64)>,
    #[serde(default)]
    auth_type: Option<String>,
    #[serde(default)]
    config_source: Option<String>,
    #[serde(default)]
    discovered_models: Option<Vec<String>>,
    #[serde(default)]
    model_limits: qioqio_contract::ProviderModelLimits,
}

fn default_provider_protocol() -> qioqio_contract::ProviderProtocol {
    qioqio_contract::ProviderProtocol::OpenaiCompat
}

fn default_provider_enabled() -> bool {
    true
}

fn has_inline_secret_fields(body: &Value) -> bool {
    const SECRET_KEYS: &[&str] = &[
        "key",
        "apiKey",
        "accessToken",
        "refreshToken",
        "clientSecret",
        "idToken",
        "sessionToken",
    ];
    if SECRET_KEYS
        .iter()
        .any(|k| body.get(*k).is_some_and(|v| !v.is_null()))
    {
        return true;
    }
    if let Some(cfg) = body.get("adapterConfig").and_then(Value::as_object) {
        return cfg.keys().any(|k| {
            let norm = k.to_ascii_lowercase();
            matches!(
                norm.as_str(),
                "accesstoken"
                    | "access_token"
                    | "refreshtoken"
                    | "refresh_token"
                    | "idtoken"
                    | "id_token"
                    | "sessiontoken"
                    | "session_token"
                    | "clientsecret"
                    | "client_secret"
            )
        });
    }
    false
}

fn api_family_for_protocol(protocol: qioqio_contract::ProviderProtocol) -> &'static str {
    match protocol {
        qioqio_contract::ProviderProtocol::OpenaiCompat
        | qioqio_contract::ProviderProtocol::OpenaiChat
        | qioqio_contract::ProviderProtocol::OpenaiResponses => "openai",
        qioqio_contract::ProviderProtocol::Anthropic => "anthropic",
        qioqio_contract::ProviderProtocol::Gemini => "gemini",
    }
}

fn create_provider_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    if has_inline_secret_fields(&body) {
        return bad_request(
            "secret material must not be submitted here; use PUT /api/providers/{id}/key",
            cors,
        );
    }
    let req: CreateProviderReq = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid provider payload: {err}"), cors),
    };
    if is_forbidden_antigravity_value(&req.id)
        || is_forbidden_antigravity_value(&req.name)
        || is_forbidden_antigravity_value(&req.base_url)
    {
        return bad_request(
            "Antigravity reverse-proxy / provider creation is forbidden (AGENTS.md redline)",
            cors,
        );
    }
    let clean_discovered = req.discovered_models.and_then(|list| {
        let mut out = Vec::new();
        for m in list {
            let clean = m.trim();
            if !clean.is_empty() && !out.iter().any(|x| x == clean) {
                out.push(clean.to_string());
            }
        }
        (!out.is_empty()).then_some(out)
    });
    let meta = qioqio_policy::providers::ProviderMeta {
        id: req.id,
        name: req.name,
        base_url: req.base_url,
        protocol: req.protocol,
        hosts: req.hosts,
        enabled: req.enabled,
        local: req.local,
        price: req.price,
        auth_type: req.auth_type,
        config_source: req.config_source,
        discovered_models: clean_discovered,
        model_limits: req.model_limits,
        ..qioqio_policy::providers::ProviderMeta::default()
    };
    let now_ms = crate::events::now_unix_ms() as f64;
    match crate::providers::create_provider(meta, &rt.plane, &rt.paths.providers_file(), now_ms) {
        Ok(created) => {
            if let Some(ref mods) = created.discovered_models
                && !mods.is_empty()
            {
                rt.models.merge_discovered(
                    &created.id,
                    api_family_for_protocol(created.protocol),
                    mods,
                );
                rt.bus.publish(
                    "models.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    json!({ "providerId": created.id, "discoveredCount": mods.len() }),
                );
            }
            let view = rt
                .plane
                .providers()
                .map(|reg| serde_json::to_value(reg.to_contract(&created)).unwrap_or_default())
                .unwrap_or_default();
            rt.bus.publish(
                "provider.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "providerId": created.id, "action": "created" }),
            );
            json_response(StatusCode::CREATED, view, cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_provider_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    if has_inline_secret_fields(&body) {
        return bad_request(
            "secret material must be updated via PUT /api/providers/{id}/key",
            cors,
        );
    }
    let patch: crate::providers::ProviderPatchInput = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid provider patch: {err}"), cors),
    };
    let now_ms = crate::events::now_unix_ms() as f64;
    match crate::providers::patch_provider(
        &id,
        patch,
        &rt.plane,
        &rt.paths.providers_file(),
        now_ms,
    ) {
        Ok(Some(updated)) => {
            if let Some(ref mods) = updated.discovered_models
                && !mods.is_empty()
            {
                rt.models.merge_discovered(
                    &updated.id,
                    api_family_for_protocol(updated.protocol),
                    mods,
                );
            }
            let view = rt
                .plane
                .providers()
                .map(|reg| serde_json::to_value(reg.to_contract(&updated)).unwrap_or_default())
                .unwrap_or_default();
            rt.bus.publish(
                "provider.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "providerId": id, "action": "updated" }),
            );
            json_response(StatusCode::OK, view, cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("provider '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_provider_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let params = query_params(query);
    let force = param_str(&params, "force").is_some_and(|v| v == "true" || v == "1");
    match crate::providers::delete_provider(
        &id,
        force,
        &rt.plane,
        &rt.key_store,
        &rt.paths.providers_file(),
        &rt.paths.rules_file(),
    ) {
        Ok(()) => {
            rt.bus.publish(
                "provider.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "providerId": id, "action": "deleted", "force": force }),
            );
            json_response(StatusCode::OK, json!({ "ok": true, "id": id }), cors)
        }
        Err(crate::providers::ProviderDeleteError::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("provider '{id}' not found")),
            cors,
        ),
        Err(crate::providers::ProviderDeleteError::InUse(rule_ids)) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new("provider_in_use").with_detail(format!(
                "provider '{id}' is referenced by routing rules ({}); pass ?force=true to migrate or degrade them",
                rule_ids.join(", ")
            )),
            cors,
        ),
        Err(crate::providers::ProviderDeleteError::Storage(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn put_provider_key_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    if !rt
        .plane
        .providers()
        .is_some_and(|reg| reg.get(&id).is_some())
    {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("provider '{id}' not found")),
            cors,
        );
    }
    let Some(raw_key) = body
        .as_ref()
        .and_then(|v| v.get("key"))
        .and_then(Value::as_str)
    else {
        return bad_request("missing 'key' string in request body", cors);
    };
    if let Err(detail) = rt.key_store.set_key(&id, raw_key, unix_seconds()) {
        return bad_request(&detail, cors);
    }
    rt.bus.publish(
        "provider.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "providerId": id, "keyStored": true }),
    );
    no_content_response(cors)
}

fn delete_provider_key_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    if !rt
        .plane
        .providers()
        .is_some_and(|reg| reg.get(&id).is_some())
    {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("provider '{id}' not found")),
            cors,
        );
    }
    if let Err(detail) = rt.key_store.delete_key(&id) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.bus.publish(
        "provider.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "providerId": id, "keyStored": false }),
    );
    no_content_response(cors)
}

async fn test_provider_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(meta) = rt.plane.providers().and_then(|reg| reg.get(&id).cloned()) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("provider '{id}' not found")),
            cors,
        );
    };
    let wants_ping = body.as_ref().is_some_and(|v| {
        v.get("mode")
            .and_then(|m| m.as_str())
            .is_some_and(|m| m.eq_ignore_ascii_case("ping") || m.eq_ignore_ascii_case("chat"))
            || v.get("ping").and_then(Value::as_bool).unwrap_or(false)
    });
    let outcome = if wants_ping {
        let model = body
            .as_ref()
            .and_then(|v| v.get("model"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let base_url = body
            .as_ref()
            .and_then(|v| v.get("baseUrl").or_else(|| v.get("base_url")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let protocol = body
            .as_ref()
            .and_then(|v| v.get("protocol"))
            .and_then(|v| serde_json::from_value::<qioqio_contract::ProviderProtocol>(v.clone()).ok());
        crate::providers::ping_provider(
            &id,
            crate::providers::ProviderPingOptions {
                model,
                base_url,
                protocol,
            },
            &rt.plane,
            &rt.key_store,
            &rt.paths.providers_file(),
        )
        .await
    } else {
        crate::providers::probe_provider(
            &id,
            &rt.plane,
            &rt.key_store,
            &rt.paths.providers_file(),
        )
        .await
    };
    match outcome {
        Ok(result) => {
            if let Some(ref discovered) = result.discovered_models
                && !discovered.is_empty()
            {
                rt.models
                    .merge_discovered(&id, api_family_for_protocol(meta.protocol), discovered);
            }
            rt.bus.publish(
                "provider.tested",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "providerId": id,
                    "ok": result.ok,
                    "discoveredCount": result.discovered_models.as_ref().map_or(0, Vec::len),
                }),
            );
            json_response(
                StatusCode::OK,
                serde_json::to_value(result).unwrap_or_default(),
                cors,
            )
        }
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportLocalProvidersReq {
    scan_id: String,
    item_ids: Vec<String>,
}

async fn scan_local_providers_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (home_dir, probe_local) = if let Some(ref override_home) = rt.scan_home_override {
        (Some(override_home.clone()), false)
    } else if rt.ephemeral {
        (None, false)
    } else {
        (std::env::var_os("HOME").map(std::path::PathBuf::from), true)
    };
    let existing = rt.plane.providers();
    let self_ports = [
        rt.frontend_listener_port.load(Ordering::Relaxed),
        rt.control_port.load(Ordering::Relaxed),
    ];
    let scanned = crate::provider_discovery::scan_local_providers(
        home_dir.as_deref(),
        existing.as_deref(),
        probe_local,
        None,
        &self_ports,
    )
    .await;
    let res = rt.local_provider_scans.store(
        scanned,
        crate::provider_discovery::now_unix_rfc3339(),
    );
    json_response(StatusCode::OK, serde_json::to_value(res).unwrap_or_default(), cors)
}

fn import_local_providers_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: ImportLocalProvidersReq = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid local import payload: {err}"), cors),
    };
    let selected = match rt
        .local_provider_scans
        .get_selected(&req.scan_id, &req.item_ids)
    {
        Ok(items) => items,
        Err(err) => return bad_request(&err, cors),
    };

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let now_ms = now_secs * 1000.0;
    let mut imported = 0usize;
    let mut updated = 0usize;
    let mut failed = 0usize;
    let mut provider_ids = Vec::new();
    let mut errors = Vec::new();
    let mut models_updated = false;

    for item in selected {
        let target_url_key =
            crate::provider_discovery::normalize_url_key(&item.view.base_url);
        let reg_snapshot = rt.plane.providers();
        let existing_id = item
            .view
            .matched_provider_id
            .clone()
            .filter(|id| {
                reg_snapshot
                    .as_ref()
                    .and_then(|reg| reg.get(id))
                    .is_some()
            })
            .or_else(|| {
                reg_snapshot.as_ref().and_then(|reg| {
                    reg.list()
                        .into_iter()
                        .find(|p| {
                            crate::provider_discovery::normalize_url_key(&p.base_url)
                                == target_url_key
                        })
                        .map(|p| p.id.clone())
                })
            });

        let hosts = crate::providers::parse_http_url_full(&item.view.base_url)
            .map(|(h, _, _, _)| vec![h])
            .unwrap_or_default();

        if let Some(pid) = existing_id {
            let patch = crate::providers::ProviderPatchInput {
                name: Some(item.view.name.clone()),
                base_url: Some(item.view.base_url.clone()),
                protocol: Some(item.view.protocol),
                hosts: (!hosts.is_empty()).then_some(hosts),
                local: Some(item.view.local),
                enabled: Some(true),
                ..crate::providers::ProviderPatchInput::default()
            };
            match crate::providers::patch_provider(
                &pid,
                patch,
                &rt.plane,
                &rt.paths.providers_file(),
                now_ms,
            ) {
                Ok(Some(_)) => {
                    if let Some(ref secret) = item.api_key
                        && let Err(err) = rt.key_store.set_key(&pid, secret, now_secs)
                    {
                        errors.push(format!("{}: save key failed: {err}", item.view.name));
                    }
                    updated += 1;
                    provider_ids.push(pid.clone());
                    if !item.view.models.is_empty() {
                        rt.models.merge_discovered(
                            &pid,
                            api_family_for_protocol(item.view.protocol),
                            &item.view.models,
                        );
                        models_updated = true;
                    }
                }
                Ok(None) => {
                    failed += 1;
                    errors.push(format!("{}: provider '{pid}' disappeared", item.view.name));
                }
                Err(err) => {
                    failed += 1;
                    errors.push(format!("{}: {err}", item.view.name));
                }
            }
        } else {
            let new_id = unique_scanned_provider_id(
                &item.view.name,
                reg_snapshot.as_deref(),
                &provider_ids,
            );
            let meta = qioqio_policy::providers::ProviderMeta {
                id: new_id.clone(),
                name: item.view.name.clone(),
                base_url: item.view.base_url.clone(),
                protocol: item.view.protocol,
                hosts,
                enabled: true,
                local: item.view.local,
                auth_type: Some(
                    if item.view.local && item.api_key.is_none() {
                        "none"
                    } else {
                        "api_key"
                    }
                    .to_string(),
                ),
                config_source: Some(format!("local_scan:{}", item.view.source)),
                discovered_models: (!item.view.models.is_empty())
                    .then_some(item.view.models.clone()),
                ..qioqio_policy::providers::ProviderMeta::default()
            };
            match crate::providers::create_provider(
                meta,
                &rt.plane,
                &rt.paths.providers_file(),
                now_ms,
            ) {
                Ok(created) => {
                    if let Some(ref secret) = item.api_key
                        && let Err(err) = rt.key_store.set_key(&created.id, secret, now_secs)
                    {
                        errors.push(format!("{}: save key failed: {err}", item.view.name));
                    }
                    imported += 1;
                    provider_ids.push(created.id.clone());
                    if !item.view.models.is_empty() {
                        rt.models.merge_discovered(
                            &created.id,
                            api_family_for_protocol(item.view.protocol),
                            &item.view.models,
                        );
                        models_updated = true;
                    }
                }
                Err(err) => {
                    failed += 1;
                    errors.push(format!("{}: {err}", item.view.name));
                }
            }
        }
    }

    if imported + updated > 0 {
        rt.bus.publish(
            "provider.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({
                "action": "local_scan_import",
                "imported": imported,
                "updated": updated,
                "providerIds": provider_ids,
            }),
        );
    }
    if models_updated {
        rt.bus.publish(
            "models.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({ "action": "local_scan_import" }),
        );
    }

    let result = crate::provider_discovery::LocalProviderImportResult {
        imported,
        updated,
        skipped: 0,
        failed,
        provider_ids,
        errors,
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(result).unwrap_or_default(),
        cors,
    )
}

fn unique_scanned_provider_id(
    name: &str,
    reg: Option<&qioqio_policy::providers::ProviderRegistry>,
    pending_ids: &[String],
) -> String {
    let mut base = String::new();
    let mut prev_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            base.push('-');
            prev_dash = true;
        }
    }
    let slug = base.trim_matches('-');
    let root = if slug.is_empty() {
        "local-provider".to_string()
    } else {
        slug.chars().take(36).collect()
    };
    let in_use = |cand: &str| {
        reg.is_some_and(|r| r.get(cand).is_some()) || pending_ids.iter().any(|x| x == cand)
    };
    if !in_use(&root) {
        return root;
    }
    for idx in 2..=999 {
        let cand = format!("{root}-{idx}");
        if !in_use(&cand) {
            return cand;
        }
    }
    format!(
        "{root}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    )
}

fn put_models_selection_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    match rt.models.put_selection(&body, &rt.llm) {
        Ok(snapshot) => {
            rt.bus.publish(
                "models.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "selection" }),
            );
            json_response(StatusCode::OK, snapshot, cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_models_catalog_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let models_val = if body.is_array() {
        body
    } else if let Some(arr) = body.get("models") {
        arr.clone()
    } else {
        return bad_request("expected 'models' array in request body", cors);
    };
    let parsed: Vec<qioqio_contract::Model> = match serde_json::from_value(models_val) {
        Ok(list) => list,
        Err(err) => return bad_request(&format!("invalid model catalog entries: {err}"), cors),
    };
    match rt.models.replace_catalog(parsed) {
        Ok(models) => {
            rt.bus.publish(
                "models.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "catalog", "count": models.len() }),
            );
            json_response(StatusCode::OK, json!({ "models": models }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn upsert_model_catalog_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("model").cloned().unwrap_or(body);
    let model: qioqio_contract::Model = match serde_json::from_value(payload) {
        Ok(m) => m,
        Err(err) => return bad_request(&format!("invalid model entry: {err}"), cors),
    };
    match rt.models.upsert_model(model) {
        Ok(saved) => {
            rt.bus.publish(
                "models.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "upsert", "modelId": saved.id }),
            );
            json_response(StatusCode::CREATED, json!({ "model": saved }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_model_catalog_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.models.delete_model(&id) {
        Ok(true) => {
            rt.bus.publish(
                "models.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "delete", "modelId": id }),
            );
            json_response(StatusCode::OK, json!({ "ok": true, "id": id }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("model '{id}' not found")),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn create_subscription_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    if has_inline_secret_fields(&body) {
        return bad_request(
            "raw tokens must not be supplied when creating a subscription",
            cors,
        );
    }
    let input: crate::subscriptions::CreateSubscriptionInput = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid subscription payload: {err}"), cors),
    };
    if input
        .id
        .as_deref()
        .is_some_and(is_forbidden_antigravity_value)
        || input
            .adapter_id
            .as_deref()
            .is_some_and(is_forbidden_antigravity_value)
        || input
            .provider_id
            .as_deref()
            .is_some_and(is_forbidden_antigravity_value)
        || is_forbidden_antigravity_value(&input.label)
    {
        return bad_request(
            "Antigravity reverse-proxy / subscription creation is forbidden (AGENTS.md redline)",
            cors,
        );
    }
    match rt.subscriptions.create(input, unix_seconds()) {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "created" }),
            );
            json_response(StatusCode::CREATED, json!({ "subscription": acc }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_subscription_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    if has_inline_secret_fields(&body) {
        return bad_request("raw tokens cannot be patched", cors);
    }
    let patch: crate::subscriptions::PatchSubscriptionInput = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid subscription patch: {err}"), cors),
    };
    match rt.subscriptions.patch(&id, patch, unix_seconds()) {
        Ok(Some(acc)) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "patched" }),
            );
            json_response(StatusCode::OK, json!({ "subscription": acc }), cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("subscription '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn delete_subscription_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.subscriptions.revoke_and_delete(&id).await {
        Ok(true) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": id, "action": "deleted" }),
            );
            json_response(StatusCode::OK, json!({ "ok": true, "id": id }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("subscription '{id}' not found")),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

async fn start_subscription_auth_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.subscriptions.start_auth(&id, unix_seconds()).await {
        Ok(resp) => json_response(
            StatusCode::OK,
            serde_json::to_value(resp).unwrap_or_default(),
            cors,
        ),
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn import_subscription_tokens_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    if is_forbidden_antigravity_value(&id)
        || rt.subscriptions.get(&id, unix_seconds()).is_some_and(|acc| {
            is_forbidden_antigravity_value(&acc.adapter_id)
                || is_forbidden_antigravity_value(&acc.provider_id)
                || is_forbidden_antigravity_value(&acc.label)
        })
    {
        return bad_request(
            "Antigravity reverse-proxy / token import is forbidden (AGENTS.md redline)",
            cors,
        );
    }
    let Some(val) = body else {
        return bad_request("missing JSON body", cors);
    };
    let input: crate::subscriptions::CompleteAuthInput = match serde_json::from_value(val) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid import-tokens payload: {err}"), cors),
    };
    if input
        .direct_access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return bad_request("directAccessToken is required", cors);
    }
    match rt.subscriptions.complete_auth(&id, input, unix_seconds()).await {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": id, "action": "tokens_imported", "status": acc.auth_status }),
            );
            json_response(
                StatusCode::OK,
                json!({ "status": "completed", "subscription": acc }),
                cors,
            )
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn complete_subscription_auth_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    if let Some(ref val) = body
        && has_inline_secret_fields(val)
    {
        return bad_request(
            "direct token injection is forbidden; supply OAuth authorization code or deviceCode for official token exchange",
            cors,
        );
    }
    let input: crate::subscriptions::CompleteAuthInput = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(parsed) => parsed,
            Err(err) => return bad_request(&format!("invalid auth complete payload: {err}"), cors),
        },
        None => crate::subscriptions::CompleteAuthInput::default(),
    };
    match rt
        .subscriptions
        .complete_auth(&id, input, unix_seconds())
        .await
    {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "authenticated" }),
            );
            json_response(StatusCode::OK, json!({ "subscription": acc }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn refresh_subscription_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.subscriptions.refresh(&id, unix_seconds()).await {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "refreshed" }),
            );
            json_response(StatusCode::OK, json!({ "subscription": acc }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn discover_subscription_models_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.subscriptions.discover_models(&id, unix_seconds()).await {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "models_discovered" }),
            );
            json_response(StatusCode::OK, json!({ "subscription": acc }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) if detail.contains("disabled") || detail.contains("configuration") => {
            bad_request(&detail, cors)
        }
        Err(detail) => error_response(
            StatusCode::BAD_GATEWAY,
            &ApiError::new("upstream_error").with_detail(detail),
            cors,
        ),
    }
}

async fn refresh_subscription_quota_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.subscriptions.refresh_quota(&id, unix_seconds()).await {
        Ok(acc) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": acc.id, "action": "quota_refreshed" }),
            );
            json_response(StatusCode::OK, json!({ "subscription": acc }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) if detail.contains("disabled") || detail.contains("configuration") => {
            bad_request(&detail, cors)
        }
        Err(detail) => {
            rt.bus.publish(
                "subscription.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "subscriptionId": id, "action": "quota_error" }),
            );
            error_response(
                StatusCode::BAD_GATEWAY,
                &ApiError::new("upstream_error").with_detail(detail),
                cors,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Stage 04：Rules CRUD / Routing Groups / Intent Routing / Explainability
// ---------------------------------------------------------------------------

fn create_rule_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let rule: qioqio_policy::rules::RoutingRule = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid rule payload: {err}"), cors),
    };
    match crate::routing::create_rule(
        rule,
        &rt.plane,
        &rt.paths.rules_file(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(created) => {
            rt.bus.publish(
                "rules.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "ruleId": created.id, "action": "created" }),
            );
            json_response(StatusCode::CREATED, json!({ "rule": created }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_rule_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: qioqio_policy::rules::RulePatch = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid rule patch: {err}"), cors),
    };
    match crate::routing::patch_rule(
        &id,
        &patch,
        &rt.plane,
        &rt.paths.rules_file(),
        crate::events::now_unix_ms() as f64,
    ) {
        Ok(Some(updated)) => {
            rt.bus.publish(
                "rules.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "ruleId": id, "action": "updated" }),
            );
            json_response(StatusCode::OK, json!({ "rule": updated }), cors)
        }
        Ok(None) => {
            // 区分 agent 规则 inherit 删除 与 未知规则 404
            if id.starts_with("r-agent-") && matches!(patch.action, Some(Strategy::Inherit)) {
                rt.bus.publish(
                    "rules.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    json!({ "ruleId": id, "action": "deleted" }),
                );
                json_response(
                    StatusCode::OK,
                    json!({ "rule": Value::Null, "deleted": true }),
                    cors,
                )
            } else {
                error_response(
                    StatusCode::NOT_FOUND,
                    &ApiError::not_found(format!("rule '{id}' not found")),
                    cors,
                )
            }
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_rule_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match crate::routing::delete_rule(&id, &rt.plane, &rt.paths.rules_file()) {
        Ok(true) => {
            rt.bus.publish(
                "rules.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "ruleId": id, "action": "deleted" }),
            );
            json_response(
                StatusCode::OK,
                json!({ "rule": Value::Null, "deleted": true }),
                cors,
            )
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("rule '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

#[derive(serde::Deserialize)]
struct ReorderRulesReq {
    ids: Vec<String>,
}

fn reorder_rules_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: ReorderRulesReq = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid reorder payload: {err}"), cors),
    };
    match crate::routing::reorder_rules(&req.ids, &rt.plane, &rt.paths.rules_file()) {
        Ok(rules) => {
            rt.bus.publish(
                "rules.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "action": "reordered", "count": rules.len() }),
            );
            json_response(StatusCode::OK, json!({ "rules": rules }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn list_routing_groups_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (version, groups) = rt.routing.list_groups();
    json_response(
        StatusCode::OK,
        json!({ "version": version, "groups": groups }),
        cors,
    )
}

fn create_routing_group_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let group: qioqio_contract::RoutingGroup = match serde_json::from_value(body) {
        Ok(g) => g,
        Err(err) => return bad_request(&format!("invalid routing group payload: {err}"), cors),
    };
    match rt
        .routing
        .create_group(group, crate::events::now_unix_ms() as f64)
    {
        Ok((version, created)) => {
            rt.bus.publish(
                "routing.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "group", "groupId": created.id, "version": version }),
            );
            json_response(
                StatusCode::CREATED,
                json!({ "version": version, "group": created }),
                cors,
            )
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_routing_group_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: crate::routing::GroupPatchInput = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid routing group patch: {err}"), cors),
    };
    match rt
        .routing
        .patch_group(&id, patch, crate::events::now_unix_ms() as f64)
    {
        Ok(Some((version, group))) => {
            rt.bus.publish(
                "routing.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "group", "groupId": group.id, "version": version }),
            );
            json_response(
                StatusCode::OK,
                json!({ "version": version, "group": group }),
                cors,
            )
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("routing group '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_routing_group_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let params = query_params(query);
    let force = param_str(&params, "force").is_some_and(|v| v == "true" || v == "1");
    match rt
        .routing
        .delete_group(&id, force, &rt.plane, &rt.paths.rules_file())
    {
        Ok(version) => {
            rt.bus.publish(
                "routing.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "group_deleted", "groupId": id, "version": version }),
            );
            if force {
                rt.bus.publish(
                    "rules.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    json!({ "action": "group_cascade" }),
                );
            }
            json_response(StatusCode::OK, json!({ "ok": true, "version": version }), cors)
        }
        Err(crate::routing::GroupDeleteError::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("routing group '{id}' not found")),
            cors,
        ),
        Err(crate::routing::GroupDeleteError::InUse(refs)) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new("group_in_use").with_detail(format!(
                "routing group '{id}' is referenced by ({}); pass ?force=true to migrate or clean up references",
                refs.join(", ")
            )),
            cors,
        ),
        Err(crate::routing::GroupDeleteError::Storage(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn get_intent_routing_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (version, intent) = rt.routing.intent_snapshot();
    json_response(
        StatusCode::OK,
        json!({ "version": version, "intent": intent }),
        cors,
    )
}

fn put_intent_routing_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("intent").cloned().unwrap_or(body);
    let intent: qioqio_contract::IntentRouterConfig = match serde_json::from_value(payload) {
        Ok(cfg) => cfg,
        Err(err) => return bad_request(&format!("invalid intent router payload: {err}"), cors),
    };
    match rt.routing.put_intent_config(intent) {
        Ok((version, saved)) => {
            rt.bus.publish(
                "routing.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "kind": "intent", "version": version }),
            );
            json_response(
                StatusCode::OK,
                json!({ "version": version, "intent": saved }),
                cors,
            )
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn explain_routing_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let input: crate::routing::ExplainRouteInput = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(parsed) => parsed,
            Err(err) => return bad_request(&format!("invalid explain payload: {err}"), cors),
        },
        None => crate::routing::ExplainRouteInput::default(),
    };
    let explanation = rt
        .routing
        .explain_route(
            input,
            &rt.plane,
            &rt.models,
            &rt.subscriptions,
            &rt.key_store,
            unix_seconds(),
        )
        .await;
    json_response(
        StatusCode::OK,
        serde_json::to_value(explanation).unwrap_or_default(),
        cors,
    )
}

// ---------------------------------------------------------------------------
// Stage 05：Session Affinity 清理 / 熔断健康 / Failover 模拟

fn routing_health_handler(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let now_secs = query_params(query)
        .into_iter()
        .find(|(k, _)| k == "nowSecs")
        .and_then(|(_, v)| v.parse::<f64>().ok())
        .unwrap_or_else(unix_seconds);
    let (circuits, active_sessions) = rt.routing.circuit_snapshots(now_secs);
    json_response(
        StatusCode::OK,
        json!({
            "circuits": circuits,
            "activeSessions": active_sessions,
            "nowSecs": now_secs,
        }),
        cors,
    )
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClearSessionsBody {
    #[serde(default)]
    session_id: Option<String>,
}

fn clear_routing_sessions_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: ClearSessionsBody = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(parsed) => parsed,
            Err(err) => {
                return bad_request(&format!("invalid clear sessions payload: {err}"), cors);
            }
        },
        None => ClearSessionsBody::default(),
    };
    let cleared = rt.routing.clear_sessions(payload.session_id.as_deref());
    let (_, active_sessions) = rt.routing.circuit_snapshots(unix_seconds());
    rt.bus.publish(
        "routing.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "kind": "sessions_cleared", "cleared": cleared }),
    );
    json_response(
        StatusCode::OK,
        json!({ "cleared": cleared, "activeSessions": active_sessions }),
        cors,
    )
}

fn simulate_failover_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let input: crate::routing::SimulateFailoverInput = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_request(&format!("invalid simulate failover payload: {err}"), cors),
    };
    let explanation = rt.routing.simulate_failover(
        input,
        &rt.plane,
        &rt.models,
        &rt.subscriptions,
        unix_seconds(),
    );
    if !explanation.attempts.is_empty() {
        rt.bus.publish(
            "routing.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({
                "kind": "failover_simulated",
                "groupId": explanation.group_id,
                "failoverUsed": explanation.failover_used
            }),
        );
    }
    json_response(
        StatusCode::OK,
        serde_json::to_value(explanation).unwrap_or_default(),
        cors,
    )
}

// ---------------------------------------------------------------------------
// Stage 06：Gateway Middleware 与 Lifecycle Hooks CRUD / 预览 / 测试触发

fn list_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (version, middlewares) = rt.extensions.list_middleware();
    json_response(
        StatusCode::OK,
        json!({ "version": version, "middlewares": middlewares }),
        cors,
    )
}

fn upsert_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("middleware").cloned().unwrap_or(body);
    let spec: qioqio_contract::MiddlewareSpec = match serde_json::from_value(payload) {
        Ok(s) => s,
        Err(err) => return bad_request(&format!("invalid middleware payload: {err}"), cors),
    };
    match rt.extensions.upsert_middleware(spec, unix_seconds()) {
        Ok((version, saved)) => {
            rt.bus.publish(
                "middleware.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "middlewareId": saved.id, "version": version, "action": "upserted" }),
            );
            json_response(
                StatusCode::CREATED,
                json!({ "version": version, "middleware": saved }),
                cors,
            )
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: crate::extensions::MiddlewarePatchInput = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid middleware patch: {err}"), cors),
    };
    match rt.extensions.patch_middleware(&id, patch, unix_seconds()) {
        Ok(Some((version, saved))) => {
            rt.bus.publish(
                "middleware.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "middlewareId": saved.id, "version": version, "action": "updated" }),
            );
            json_response(
                StatusCode::OK,
                json!({ "version": version, "middleware": saved }),
                cors,
            )
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("middleware '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.extensions.delete_middleware(&id) {
        Ok(Some(version)) => {
            rt.bus.publish(
                "middleware.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "middlewareId": id, "version": version, "action": "deleted" }),
            );
            json_response(
                StatusCode::OK,
                json!({ "ok": true, "version": version }),
                cors,
            )
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("middleware '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderMiddlewareBody {
    #[serde(default, alias = "orderedIds")]
    ids: Vec<String>,
}

fn reorder_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let parsed: ReorderMiddlewareBody = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid reorder payload: {err}"), cors),
    };
    match rt
        .extensions
        .reorder_middleware(&parsed.ids, unix_seconds())
    {
        Ok((version, middlewares)) => {
            rt.bus.publish(
                "middleware.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "version": version, "action": "reordered" }),
            );
            json_response(
                StatusCode::OK,
                json!({ "version": version, "middlewares": middlewares }),
                cors,
            )
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn preview_middleware_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let input: crate::extensions::MiddlewarePreviewInput = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(parsed) => parsed,
            Err(err) => return bad_request(&format!("invalid preview payload: {err}"), cors),
        },
        None => crate::extensions::MiddlewarePreviewInput::default(),
    };
    let result = rt.extensions.preview_middleware(input).await;
    json_response(
        StatusCode::OK,
        serde_json::to_value(result).unwrap_or_default(),
        cors,
    )
}

fn list_hooks_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let (hooks, recent_deliveries, stats) = rt.extensions.list_hooks();
    json_response(
        StatusCode::OK,
        json!({
            "hooks": hooks,
            "recentDeliveries": recent_deliveries,
            "stats": stats,
        }),
        cors,
    )
}

fn upsert_hook_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("hook").cloned().unwrap_or(body);
    let spec: qioqio_contract::GatewayHookSpec = match serde_json::from_value(payload) {
        Ok(s) => s,
        Err(err) => return bad_request(&format!("invalid hook payload: {err}"), cors),
    };
    match rt.extensions.upsert_hook(spec, unix_seconds()) {
        Ok(saved) => {
            rt.bus.publish(
                "hooks.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "hookId": saved.id, "action": "upserted" }),
            );
            json_response(StatusCode::CREATED, json!({ "hook": saved }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn patch_hook_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let patch: crate::extensions::HookPatchInput = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid hook patch: {err}"), cors),
    };
    match rt.extensions.patch_hook(&id, patch, unix_seconds()) {
        Ok(Some(saved)) => {
            rt.bus.publish(
                "hooks.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "hookId": saved.id, "action": "updated" }),
            );
            json_response(StatusCode::OK, json!({ "hook": saved }), cors)
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("hook '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn delete_hook_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.extensions.delete_hook(&id) {
        Ok(true) => {
            rt.bus.publish(
                "hooks.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "hookId": id, "action": "deleted" }),
            );
            json_response(StatusCode::OK, json!({ "ok": true }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("hook '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn test_hook_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let input: crate::extensions::HookTestInput = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(parsed) => parsed,
            Err(err) => return bad_request(&format!("invalid hook test payload: {err}"), cors),
        },
        None => crate::extensions::HookTestInput::default(),
    };
    let deliveries = rt.extensions.test_hook(input).await;
    json_response(StatusCode::OK, json!({ "deliveries": deliveries }), cors)
}

// ---------------------------------------------------------------------------
// Stage 07：Plugin System 与外部 MCP 配置适配（严禁自建工具执行运行时）

async fn publish_plugin_change(rt: &Arc<DaemonRuntime>, plugin_id: &str, action: &str) {
    rt.bus.publish(
        "plugins.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "pluginId": plugin_id, "action": action }),
    );
    rt.bus.publish(
        "middleware.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "source": "plugin", "pluginId": plugin_id }),
    );
    rt.bus.publish(
        "hooks.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "source": "plugin", "pluginId": plugin_id }),
    );
    if matches!(action, "disabled" | "uninstalled") {
        let _ = rt.tool_runtime.cancel_for_capability(plugin_id);
    }
    let _ = rt.scan_and_sync_capabilities().await;
    rt.bus.publish(
        "capabilities.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "source": "plugin", "pluginId": plugin_id, "action": action }),
    );
}

fn list_plugins_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    json_response(
        StatusCode::OK,
        json!({
            "apiVersion": qioqio_contract::PLUGIN_API_VERSION,
            "qioqioVersion": crate::plugins::QIOQIO_HOST_VERSION,
            "plugins": rt.plugins.list_plugins(),
            "externalMcpServers": rt.plugins.list_external_mcp(),
            "mcpBoundaryNote": "External MCP adapter manages external client configurations only; QioQio does not host or execute built-in MCP tools.",
        }),
        cors,
    )
}

fn validate_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("manifest").cloned().unwrap_or(body);
    let manifest: qioqio_contract::PluginManifest = match serde_json::from_value(payload) {
        Ok(m) => m,
        Err(err) => return bad_request(&format!("invalid plugin manifest: {err}"), cors),
    };
    let validation = rt.plugins.validate_manifest(&manifest);
    json_response(
        StatusCode::OK,
        serde_json::to_value(validation).unwrap_or_default(),
        cors,
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallPluginBody {
    manifest: qioqio_contract::PluginManifest,
    #[serde(default)]
    config: Option<Value>,
}

async fn install_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let (manifest, cfg) = if body.get("manifest").is_some() {
        match serde_json::from_value::<InstallPluginBody>(body) {
            Ok(parsed) => (parsed.manifest, parsed.config.unwrap_or_else(|| json!({}))),
            Err(err) => return bad_request(&format!("invalid install payload: {err}"), cors),
        }
    } else {
        match serde_json::from_value::<qioqio_contract::PluginManifest>(body) {
            Ok(m) => (m, json!({})),
            Err(err) => return bad_request(&format!("invalid plugin manifest: {err}"), cors),
        }
    };
    match rt.plugins.install(manifest, cfg, unix_seconds()) {
        Ok(plugin) => {
            publish_plugin_change(rt, &plugin.manifest.plugin_id, "installed").await;
            json_response(StatusCode::CREATED, json!({ "plugin": plugin }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn enable_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.plugins.enable(&id, &rt.extensions, unix_seconds()) {
        Ok(plugin) => {
            publish_plugin_change(rt, &id, "enabled").await;
            json_response(StatusCode::OK, json!({ "plugin": plugin }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn disable_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.plugins.disable(&id, &rt.extensions, unix_seconds()) {
        Ok(plugin) => {
            publish_plugin_change(rt, &id, "disabled").await;
            json_response(StatusCode::OK, json!({ "plugin": plugin }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn configure_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let cfg = body.get("config").cloned().unwrap_or(body);
    match rt
        .plugins
        .configure(&id, cfg, &rt.extensions, unix_seconds())
    {
        Ok(plugin) => {
            publish_plugin_change(rt, &id, "configured").await;
            json_response(StatusCode::OK, json!({ "plugin": plugin }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePluginBody {
    manifest: qioqio_contract::PluginManifest,
    #[serde(default)]
    config: Option<Value>,
    #[serde(default)]
    simulate_failure: bool,
}

async fn update_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let parsed: UpdatePluginBody = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid update payload: {err}"), cors),
    };
    match rt.plugins.update(
        &id,
        parsed.manifest,
        parsed.config,
        parsed.simulate_failure,
        &rt.extensions,
        unix_seconds(),
    ) {
        Ok(outcome) => {
            publish_plugin_change(
                rt,
                &id,
                if outcome.rolled_back {
                    "rolled_back"
                } else {
                    "updated"
                },
            )
            .await;
            json_response(
                StatusCode::OK,
                serde_json::to_value(outcome).unwrap_or_default(),
                cors,
            )
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn rollback_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.plugins.rollback(&id, &rt.extensions, unix_seconds()) {
        Ok(plugin) => {
            publish_plugin_change(rt, &id, "rolled_back").await;
            json_response(StatusCode::OK, json!({ "plugin": plugin }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn delete_plugin_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.plugins.uninstall(&id, &rt.extensions) {
        Ok(()) => {
            publish_plugin_change(rt, &id, "uninstalled").await;
            json_response(StatusCode::OK, json!({ "ok": true }), cors)
        }
        Err(detail) if detail.contains("not found") => {
            error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

fn list_external_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    json_response(
        StatusCode::OK,
        json!({ "servers": rt.plugins.list_external_mcp() }),
        cors,
    )
}

async fn upsert_external_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("server").cloned().unwrap_or(body);
    let cfg: qioqio_contract::ExternalMcpServerConfig = match serde_json::from_value(payload) {
        Ok(c) => c,
        Err(err) => return bad_request(&format!("invalid external mcp config: {err}"), cors),
    };
    match rt.plugins.upsert_external_mcp(cfg, unix_seconds()) {
        Ok(saved) => {
            rt.bus.publish(
                "plugins.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "externalMcpId": saved.id, "action": "upserted" }),
            );
            let _ = rt.scan_and_sync_capabilities().await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "externalMcpId": saved.id, "action": "upserted" }),
            );
            json_response(StatusCode::CREATED, json!({ "server": saved }), cors)
        }
        Err(detail) => bad_request(&detail, cors),
    }
}

async fn delete_external_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    match rt.plugins.delete_external_mcp(&id) {
        Ok(true) => {
            rt.mcp_client.disconnect(&id).await;
            rt.bus.publish(
                "plugins.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "externalMcpId": id, "action": "deleted" }),
            );
            let _ = rt.scan_and_sync_capabilities().await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "externalMcpId": id, "action": "deleted" }),
            );
            json_response(StatusCode::OK, json!({ "ok": true }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("external mcp '{id}' not found")),
            cors,
        ),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn get_capabilities_snapshot_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let current = rt.capabilities.snapshot();
    let snapshot = if current.last_scanned_at == 0 {
        rt.scan_capabilities()
    } else {
        current
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

async fn scan_capabilities_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    rt.scan_local_agents();
    let outcome = rt.scan_and_sync_capabilities().await;
    let snapshot = outcome.snapshot;
    rt.bus.publish(
        "capabilities.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({
            "action": "scan",
            "lastScannedAt": snapshot.last_scanned_at,
            "capabilityRevision": snapshot.capability_revision,
            "catalogChanged": outcome.catalog_changed,
        }),
    );
    rt.bus.publish(
        "agent.seen",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "action": "scan" }),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(snapshot).unwrap_or_default(),
        cors,
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GovernanceUpdatePayload {
    governance: crate::capabilities::CapabilityGovernanceState,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    event: Option<crate::capabilities::CapabilityActivityEvent>,
}

async fn put_capabilities_governance_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let (gov, expected_revision, ev) = if body.get("governance").is_some() {
        match serde_json::from_value::<GovernanceUpdatePayload>(body) {
            Ok(parsed) => (parsed.governance, parsed.expected_revision, parsed.event),
            Err(err) => return bad_request(&format!("invalid governance payload: {err}"), cors),
        }
    } else {
        match serde_json::from_value::<crate::capabilities::CapabilityGovernanceState>(body) {
            Ok(g) => (g, None, None),
            Err(err) => return bad_request(&format!("invalid governance state: {err}"), cors),
        }
    };
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capabilities
        .update_governance_checked(gov, expected_revision, ev, now_ms)
    {
        Ok((saved, outcome)) => {
            rt.capability_sync.on_capability_outcome(&outcome).await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "governance_updated",
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "governance": saved,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                    "snapshot": outcome.snapshot,
                }),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::RevisionConflict { expected, current }) => {
            error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(format!(
                    "capabilities governance revision conflict: expected {expected}, current {current}"
                )),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::Validation(detail)) => {
            bad_request(&detail, cors)
        }
        Err(crate::capabilities::CapabilityUpdateError::Storage(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn get_capabilities_updates_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let cap_snap = rt.capabilities.snapshot();
    let plugins = rt.plugins.list_plugins();
    let upd = rt.capability_updates.snapshot(&cap_snap, &plugins);
    json_response(
        StatusCode::OK,
        serde_json::to_value(upd).unwrap_or_default(),
        cors,
    )
}

#[derive(Debug, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CheckUpdatesPayload {
    target_kind: Option<String>,
    target_id: Option<String>,
}

async fn check_capabilities_updates_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: CheckUpdatesPayload = body
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let cap_snap = rt.capabilities.snapshot();
    let plugins = rt.plugins.list_plugins();
    let upstream_route = rt.resolved_upstream.read().await.clone();
    let filter = match (
        payload.target_kind.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        payload.target_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(k), Some(id)) => Some((k, id)),
        _ => None,
    };
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capability_updates
        .check_updates(&cap_snap, &plugins, &upstream_route, filter, now_ms)
        .await
    {
        Ok(upd) => json_response(
            StatusCode::OK,
            serde_json::to_value(upd).unwrap_or_default(),
            cors,
        ),
        Err(err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(err),
            cors,
        ),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyUpdatePayload {
    target_kind: String,
    target_id: String,
}

async fn apply_capability_update_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: ApplyUpdatePayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid apply update payload: {err}"), cors),
    };
    let cap_snap = rt.capabilities.snapshot();
    let upstream_route = rt.resolved_upstream.read().await.clone();
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capability_updates
        .apply_update(
            payload.target_kind.trim(),
            payload.target_id.trim(),
            &cap_snap,
            &rt.plugins,
            &rt.extensions,
            &rt.skill_runtime,
            &upstream_route,
            now_ms,
        )
        .await
    {
        Ok(res) => {
            let outcome = rt.scan_and_sync_capabilities().await;
            let plugins = rt.plugins.list_plugins();
            let updates = rt
                .capability_updates
                .snapshot(&outcome.snapshot, &plugins);
            if payload.target_kind.trim() == "plugin" {
                rt.bus.publish(
                    "plugins.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    json!({ "action": "updated", "pluginId": payload.target_id }),
                );
            }
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "action": "capability_updated" }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": res.ok,
                    "installedAsQioqioCopy": res.installed_as_qioqio_copy,
                    "path": res.path,
                    "pluginOutcome": res.plugin_outcome,
                    "error": res.error,
                    "snapshot": outcome.snapshot,
                    "updates": updates,
                }),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

async fn apply_all_capability_updates_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let initial_cap = rt.capabilities.snapshot();
    let initial_plugins = rt.plugins.list_plugins();
    let current = rt
        .capability_updates
        .snapshot(&initial_cap, &initial_plugins);
    let upstream_route = rt.resolved_upstream.read().await.clone();
    let targets: Vec<(String, String)> = current
        .items
        .into_iter()
        .filter(|it| it.status == "update_available" && it.managed_by_qioqio)
        .map(|it| (it.target_kind, it.target_id))
        .collect();

    let mut results = Vec::new();
    let mut updated_count = 0usize;
    let mut failed_count = 0usize;
    let mut any_plugin = false;

    for (kind, id) in targets {
        let now_ms = crate::events::now_unix_ms();
        match rt
            .capability_updates
            .apply_update(
                &kind,
                &id,
                &initial_cap,
                &rt.plugins,
                &rt.extensions,
                &rt.skill_runtime,
                &upstream_route,
                now_ms,
            )
            .await
        {
            Ok(res) => {
                if res.ok {
                    updated_count += 1;
                    if kind == "plugin" {
                        any_plugin = true;
                    }
                } else {
                    failed_count += 1;
                }
                results.push(res);
            }
            Err(err) => {
                failed_count += 1;
                results.push(crate::capability_updates::ApplyCapabilityUpdateResult {
                    ok: false,
                    target_kind: kind,
                    target_id: id,
                    installed_as_qioqio_copy: false,
                    path: None,
                    plugin_outcome: None,
                    error: Some(err),
                });
            }
        }
    }

    let outcome = rt.scan_and_sync_capabilities().await;
    let plugins = rt.plugins.list_plugins();
    let updates = rt
        .capability_updates
        .snapshot(&outcome.snapshot, &plugins);
    if updated_count > 0 {
        if any_plugin {
            rt.bus.publish(
                "plugins.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "action": "batch_updated", "count": updated_count }),
            );
        }
        rt.bus.publish(
            "capabilities.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({ "action": "batch_updated", "count": updated_count }),
        );
    }

    json_response(
        StatusCode::OK,
        json!({
            "ok": failed_count == 0,
            "updatedCount": updated_count,
            "failedCount": failed_count,
            "results": results,
            "snapshot": outcome.snapshot,
            "updates": updates,
        }),
        cors,
    )
}

fn put_capability_update_config_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let cfg: crate::capability_updates::CapabilityUpdateConfig =
        match serde_json::from_value(body) {
            Ok(c) => c,
            Err(err) => return bad_request(&format!("invalid update config: {err}"), cors),
        };
    match rt.capability_updates.update_config(cfg) {
        Ok(saved) => {
            let cap_snap = rt.capabilities.snapshot();
            let plugins = rt.plugins.list_plugins();
            let updates = rt.capability_updates.snapshot(&cap_snap, &plugins);
            json_response(
                StatusCode::OK,
                json!({ "config": saved, "updates": updates }),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

fn upsert_capability_upstream_source_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let spec: crate::capability_updates::UpstreamSourceSpec = match serde_json::from_value(body) {
        Ok(s) => s,
        Err(err) => return bad_request(&format!("invalid upstream source payload: {err}"), cors),
    };
    match rt.capability_updates.upsert_custom_source(spec) {
        Ok(saved) => {
            let cap_snap = rt.capabilities.snapshot();
            let plugins = rt.plugins.list_plugins();
            let updates = rt.capability_updates.snapshot(&cap_snap, &plugins);
            json_response(
                StatusCode::OK,
                json!({ "source": saved, "updates": updates }),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

fn delete_capability_upstream_source_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.capability_updates.delete_custom_source(id) {
        Ok(()) => {
            let cap_snap = rt.capabilities.snapshot();
            let plugins = rt.plugins.list_plugins();
            let updates = rt.capability_updates.snapshot(&cap_snap, &plugins);
            json_response(
                StatusCode::OK,
                json!({ "ok": true, "updates": updates }),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

fn bind_skill_upstream_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let input: crate::capability_updates::BindSkillUpstreamInput =
        match serde_json::from_value(body) {
            Ok(p) => p,
            Err(err) => return bad_request(&format!("invalid bind upstream payload: {err}"), cors),
        };
    let cap_snap = rt.capabilities.snapshot();
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capability_updates
        .bind_qioqio_skill_upstream(input, &cap_snap, now_ms)
    {
        Ok(_) => {
            let plugins = rt.plugins.list_plugins();
            let updates = rt.capability_updates.snapshot(&cap_snap, &plugins);
            json_response(
                StatusCode::OK,
                json!({ "ok": true, "updates": updates }),
                cors,
            )
        }
        Err(err) => bad_request(&err, cors),
    }
}

async fn post_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let incoming_sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok());
    let agent_id = headers
        .get("x-qioqio-agent-id")
        .and_then(|v| v.to_str().ok());
    let site_domain = headers
        .get("x-qioqio-site-domain")
        .and_then(|v| v.to_str().ok());
    let reply = rt
        .mcp_server
        .handle_post(incoming_sid, agent_id, site_domain, body)
        .await;

    let mut builder = Response::builder()
        .status(reply.status)
        .header("Mcp-Session-Id", reply.session_id)
        .header(
            "X-QioQio-Capability-Revision",
            reply.capability_revision.to_string(),
        );
    if let Some(cors_hdrs) = cors {
        for (name, val) in cors_hdrs {
            builder = builder.header(name, val);
        }
    }
    match reply.body {
        Some(json_val) => {
            let bytes = Bytes::from(serde_json::to_vec(&json_val).unwrap_or_default());
            builder
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(full_body(bytes))
                .unwrap()
        }
        None => builder.body(full_body(Bytes::new())).unwrap(),
    }
}

fn get_mcp_sse_handler(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let incoming_sid = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(sid) = incoming_sid else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "missing_mcp_session_id" }),
            cors,
        );
    };
    let agent_id = headers
        .get("x-qioqio-agent-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let site_domain = headers
        .get("x-qioqio-site-domain")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Err((status, msg)) = rt
        .mcp_server
        .validate_session_headers(sid, agent_id, site_domain)
    {
        return json_response(status, json!({ "error": msg }), cors);
    }

    let mut live = rt.bus.subscribe_background();
    let heartbeat_every = rt.sse_heartbeat;
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        if tx
            .send(Bytes::from_static(b": connected\n\n"))
            .await
            .is_err()
        {
            return;
        }
        let mut ticker = tokio::time::interval(heartbeat_every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if tx.send(heartbeat()).await.is_err() {
                        return;
                    }
                }
                ev = live.rx.recv() => match ev {
                    Ok(stored) => {
                        if stored.event.r#type == "capabilities.updated" {
                            let frame = Bytes::from_static(
                                b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/resources/list_changed\"}\n\n",
                            );
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let frame = Bytes::from_static(
                            b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/resources/list_changed\"}\n\n",
                        );
                        if tx.send(frame).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    });

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/event-stream")
        .header(http::header::CACHE_CONTROL, "no-store")
        .header("Mcp-Session-Id", sid)
        .header(
            qioqio_contract::CONTRACT_HEADER,
            qioqio_contract::CONTRACT_HEADER_VALUE,
        );
    if let Some(cors_hdrs) = cors {
        for (name, val) in cors_hdrs {
            builder = builder.header(name, val);
        }
    }
    builder.body(SseBody::new(rx).boxed_unsync()).unwrap()
}

fn delete_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    headers: &HeaderMap,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let closed = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|sid| rt.mcp_server.close_session(sid));
    respond_with(StatusCode::OK, json!({ "closed": closed }), cors)
}

fn get_mcp_client_snippets_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let port = rt.control_port.load(std::sync::atomic::Ordering::Acquire);
    let body = crate::mcp_server::McpServerState::client_snippets(port, rt.paths.home());
    json_response(StatusCode::OK, body, cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityTogglePayload {
    kind: String,
    id: String,
    enabled: bool,
}

async fn toggle_capability_item_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: CapabilityTogglePayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid toggle payload: {err}"), cors),
    };
    if payload.id.trim().is_empty() {
        return bad_request("id cannot be empty", cors);
    }
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capabilities
        .set_item_enabled(&payload.kind, &payload.id, payload.enabled, now_ms)
    {
        Ok((saved, outcome)) => {
            rt.capability_sync.on_capability_outcome(&outcome).await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "toggle",
                    "kind": payload.kind,
                    "id": payload.id,
                    "enabled": payload.enabled,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "governance": saved,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                    "snapshot": outcome.snapshot,
                }),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::Validation(detail)) => {
            bad_request(&detail, cors)
        }
        Err(crate::capabilities::CapabilityUpdateError::RevisionConflict { expected, current }) => {
            error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(format!(
                    "capabilities revision conflict: expected {expected}, current {current}"
                )),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::Storage(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn get_capabilities_deltas_handler(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let since = query_params(query)
        .iter()
        .find(|(name, _)| name == "since")
        .and_then(|(_, val)| val.parse::<u64>().ok())
        .unwrap_or(0);
    let (revision, deltas) = rt.capabilities.deltas_since(since);
    json_response(
        StatusCode::OK,
        json!({
            "capabilityRevision": revision,
            "deltas": deltas,
        }),
        cors,
    )
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CapabilitySkillSearchPayload {
    query: String,
    limit: Option<usize>,
    callable_only: Option<bool>,
}

fn search_capabilities_skills_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: CapabilitySkillSearchPayload = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(p) => p,
            Err(err) => return bad_request(&format!("invalid skill search payload: {err}"), cors),
        },
        None => CapabilitySkillSearchPayload::default(),
    };
    let skills = rt.skill_runtime.search_skills(
        &payload.query,
        payload.limit.unwrap_or(20),
        payload.callable_only.unwrap_or(false),
    );
    json_response(StatusCode::OK, json!({ "skills": skills }), cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillIdPayload {
    skill_id: String,
}

fn describe_capability_skill_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: SkillIdPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid describe payload: {err}"), cors),
    };
    if payload.skill_id.trim().is_empty() {
        return bad_request("skillId cannot be empty", cors);
    }
    match rt.skill_runtime.describe_skill(&payload.skill_id) {
        Ok(skill) => json_response(StatusCode::OK, json!({ "skill": skill }), cors),
        Err(detail) => error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillLoadPayload {
    skill_id: String,
    #[serde(default)]
    reference_path: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    site_domain: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    wait_for_approval: Option<bool>,
}

fn approval_mode_from_flag(wait_for_approval: Option<bool>) -> crate::approvals::ApprovalMode {
    let timeout = std::time::Duration::from_millis(crate::approvals::DEFAULT_APPROVAL_TIMEOUT_MS);
    match wait_for_approval {
        Some(true) => crate::approvals::ApprovalMode::WaitForDecision { timeout },
        Some(false) => crate::approvals::ApprovalMode::FailClosed,
        None => crate::approvals::ApprovalMode::Auto { timeout },
    }
}

async fn load_capability_skill_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: SkillLoadPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid load payload: {err}"), cors),
    };
    if payload.skill_id.trim().is_empty() {
        return bad_request("skillId cannot be empty", cors);
    }
    let mode = approval_mode_from_flag(payload.wait_for_approval);
    match rt
        .skill_runtime
        .load_skill_checked(
            &payload.skill_id,
            payload.reference_path.as_deref(),
            payload.agent_id.as_deref(),
            payload.site_domain.as_deref(),
            payload.session_id.as_deref(),
            mode,
        )
        .await
    {
        Ok(loaded) => json_response(StatusCode::OK, json!({ "loaded": loaded }), cors),
        Err(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("invalid reference")
                || lower.contains("must be relative")
                || lower.contains("traversal")
                || lower.contains("empty reference")
                || lower.contains("escapes package root")
                || lower.contains("not accessible")
                || lower.contains("not a regular file")
                || lower.contains("no directory package root")
            {
                bad_request(&msg, cors)
            } else if lower.contains("not found") {
                error_response(StatusCode::NOT_FOUND, &ApiError::not_found(msg), cors)
            } else {
                error_response(
                    StatusCode::FORBIDDEN,
                    &ApiError::new(codes::UNAUTHORIZED).with_detail(msg),
                    cors,
                )
            }
        }
    }
}

async fn upsert_qioqio_skill_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let input: crate::skill_runtime::QioqioSkillWriteInput = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid qioqio skill payload: {err}"), cors),
    };
    let slug = input.slug.clone();
    match rt.skill_runtime.create_or_update_qioqio_skill(input) {
        Ok(path) => {
            rt.skill_runtime.invalidate_all();
            let outcome = rt.scan_and_sync_capabilities().await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "qioqio_skill_upsert",
                    "slug": slug,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "path": path.display().to_string(),
                    "snapshot": outcome.snapshot,
                }),
                cors,
            )
        }
        Err(msg) => bad_request(&msg, cors),
    }
}

async fn delete_qioqio_skill_handler(
    rt: &Arc<DaemonRuntime>,
    slug: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.skill_runtime.delete_qioqio_skill(slug) {
        Ok(()) => {
            rt.skill_runtime.invalidate_all();
            let outcome = rt.scan_and_sync_capabilities().await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "qioqio_skill_delete",
                    "slug": slug,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "snapshot": outcome.snapshot,
                }),
                cors,
            )
        }
        Err(msg) => {
            if msg.to_ascii_lowercase().contains("not found") {
                error_response(StatusCode::NOT_FOUND, &ApiError::not_found(msg), cors)
            } else {
                bad_request(&msg, cors)
            }
        }
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CapabilityToolSearchPayload {
    query: String,
    callable_only: Option<bool>,
    limit: Option<usize>,
}

fn search_capabilities_tools_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: CapabilityToolSearchPayload = match body {
        Some(val) => match serde_json::from_value(val) {
            Ok(p) => p,
            Err(err) => return bad_request(&format!("invalid tool search payload: {err}"), cors),
        },
        None => CapabilityToolSearchPayload::default(),
    };
    let q = payload.query.trim().to_ascii_lowercase();
    let callable_only = payload.callable_only.unwrap_or(false);
    let cap = payload.limit.unwrap_or(50).clamp(1, 200);
    let snap = rt.capabilities.snapshot();
    let tools: Vec<_> = snap
        .tools
        .into_iter()
        .filter(|t| !callable_only || (t.has_handler && t.callable))
        .filter(|t| {
            if q.is_empty() {
                return true;
            }
            t.name.to_ascii_lowercase().contains(&q)
                || t.id.to_ascii_lowercase().contains(&q)
                || t.description.to_ascii_lowercase().contains(&q)
                || t.source.to_ascii_lowercase().contains(&q)
        })
        .take(cap)
        .collect();
    json_response(StatusCode::OK, json!({ "tools": tools }), cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolIdPayload {
    tool_id: String,
}

fn schema_capability_tool_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: ToolIdPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid tool schema payload: {err}"), cors),
    };
    if payload.tool_id.trim().is_empty() {
        return bad_request("toolId cannot be empty", cors);
    }
    let snap = rt.capabilities.snapshot();
    let found = snap
        .tools
        .into_iter()
        .find(|t| t.id == payload.tool_id || t.name == payload.tool_id);
    match found {
        Some(tool) => json_response(StatusCode::OK, json!({ "tool": tool }), cors),
        None => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("tool '{}' not found", payload.tool_id)),
            cors,
        ),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteToolPayload {
    tool_id: String,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    site_domain: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    wait_for_approval: Option<bool>,
}

async fn execute_capability_tool_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: ExecuteToolPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid tool execute payload: {err}"), cors),
    };
    if payload.tool_id.trim().is_empty() {
        return bad_request("toolId cannot be empty", cors);
    }
    let mode = approval_mode_from_flag(payload.wait_for_approval);
    let result = rt
        .tool_runtime
        .execute_tool_with_options(
            &payload.tool_id,
            payload.args.unwrap_or_else(|| json!({})),
            payload.session_id.as_deref(),
            payload.agent_id.as_deref(),
            payload.site_domain.as_deref(),
            payload.timeout_ms,
            None,
            mode,
        )
        .await;
    json_response(StatusCode::OK, json!({ "result": result }), cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelToolPayload {
    execution_id: String,
}

fn cancel_capability_tool_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: CancelToolPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid cancel payload: {err}"), cors),
    };
    if payload.execution_id.trim().is_empty() {
        return bad_request("executionId cannot be empty", cors);
    }
    let cancelled = rt.tool_runtime.cancel_execution(&payload.execution_id);
    json_response(StatusCode::OK, json!({ "cancelled": cancelled }), cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelSessionPayload {
    session_id: String,
    #[serde(default)]
    reason: Option<String>,
}

fn cancel_capability_session_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: CancelSessionPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid session cancel payload: {err}"), cors),
    };
    let session_id = payload.session_id.trim();
    if session_id.is_empty() {
        return bad_request("sessionId cannot be empty", cors);
    }
    let reason = payload
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("stopped_by_user");
    let cancelled = rt.tool_runtime.cancel_for_session(session_id, reason);
    let snapshot = rt.tool_runtime.approvals().snapshot();
    let active = rt.tool_runtime.active_executions();
    json_response(
        StatusCode::OK,
        json!({
            "cancelled": cancelled,
            "snapshot": snapshot,
            "active": active,
        }),
        cors,
    )
}

fn capability_update_error_response(
    err: crate::capabilities::CapabilityUpdateError,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match err {
        crate::capabilities::CapabilityUpdateError::RevisionConflict { expected, current } => {
            error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(format!(
                    "capabilities governance revision conflict: expected {expected}, current {current}"
                )),
                cors,
            )
        }
        crate::capabilities::CapabilityUpdateError::Validation(detail) => bad_request(&detail, cors),
        crate::capabilities::CapabilityUpdateError::Storage(detail) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PickWorkspacePayload {
    session_id: Option<String>,
    persist: Option<bool>,
    prompt: Option<String>,
}

async fn pick_capability_workspace_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: PickWorkspacePayload = match body {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(err) => return bad_request(&format!("invalid pick workspace payload: {err}"), cors),
        },
        None => PickWorkspacePayload::default(),
    };
    let prompt = payload.prompt;
    let picked = match tokio::task::spawn_blocking(move || {
        crate::local_tools::pick_workspace_directory_native(prompt.as_deref())
    })
    .await
    {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => return bad_request(&err, cors),
        Err(err) => return bad_request(&format!("workspace picker task failed: {err}"), cors),
    };

    let Some(raw_path) = picked else {
        return json_response(
            StatusCode::OK,
            json!({
                "cancelled": true,
                "path": Value::Null,
                "workspaceRoots": rt.capabilities.workspace_roots(),
            }),
            cors,
        );
    };

    let canon = match std::fs::canonicalize(&raw_path) {
        Ok(p) if p.is_dir() => p.to_string_lossy().to_string(),
        _ => raw_path,
    };
    if crate::local_tools::is_forbidden_grant_root(std::path::Path::new(&canon)) {
        return bad_request("forbidden workspace root directory", cors);
    }

    if payload.persist.unwrap_or(true) {
        if let Err(err) = rt
            .capabilities
            .add_workspace_root(&canon, crate::events::now_unix_ms())
        {
            return capability_update_error_response(err, cors);
        }
        let snap = rt.capabilities.snapshot();
        rt.bus.publish(
            "capabilities.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({
                "action": "workspace_root_picked",
                "path": canon,
                "capabilityRevision": snap.capability_revision,
            }),
        );
    }

    if let Some(sid) = payload
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rt.tool_runtime.set_session_workspace(sid, Some(&canon));
    }

    json_response(
        StatusCode::OK,
        json!({
            "cancelled": false,
            "path": canon,
            "workspaceRoots": rt.capabilities.workspace_roots(),
        }),
        cors,
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionWorkspacePayload {
    session_id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    persist: Option<bool>,
}

fn set_capability_session_workspace_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    is_extension: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: SetSessionWorkspacePayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => {
            return bad_request(
                &format!("invalid session workspace payload: {err}"),
                cors,
            );
        }
    };
    let sid = payload.session_id.trim();
    if sid.is_empty() {
        return bad_request("sessionId cannot be empty", cors);
    }

    let Some(raw) = payload
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        rt.tool_runtime.set_session_workspace(sid, None);
        return json_response(
            StatusCode::OK,
            json!({
                "sessionId": sid,
                "path": Value::Null,
                "workspaceRoots": rt.capabilities.workspace_roots(),
            }),
            cors,
        );
    };

    let Ok(canon_path) = std::fs::canonicalize(raw) else {
        return bad_request(&format!("directory '{raw}' does not exist"), cors);
    };
    if !canon_path.is_dir() {
        return bad_request(&format!("path '{}' is not a directory", canon_path.display()), cors);
    }
    if crate::local_tools::is_forbidden_grant_root(&canon_path) {
        return bad_request("forbidden workspace root directory", cors);
    }
    let clean = canon_path.to_string_lossy().to_string();

    if payload.persist.unwrap_or(false) {
        if is_extension {
            return error_response(
                StatusCode::FORBIDDEN,
                &ApiError::new("forbidden")
                    .with_detail("browser extension cannot persist global workspace roots"),
                cors,
            );
        }
        if let Err(err) = rt
            .capabilities
            .add_workspace_root(&clean, crate::events::now_unix_ms())
        {
            return capability_update_error_response(err, cors);
        }
        let snap = rt.capabilities.snapshot();
        rt.bus.publish(
            "capabilities.updated",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            json!({
                "action": "session_workspace_persisted",
                "path": clean,
                "capabilityRevision": snap.capability_revision,
            }),
        );
    } else {
        let allowed = rt
            .capabilities
            .workspace_roots()
            .into_iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .any(|r| canon_path.starts_with(r));
        if !allowed {
            return bad_request(
                "directory is not in workspace roots; pass persist=true to authorize it",
                cors,
            );
        }
    }

    rt.tool_runtime.set_session_workspace(sid, Some(&clean));
    json_response(
        StatusCode::OK,
        json!({
            "sessionId": sid,
            "path": clean,
            "workspaceRoots": rt.capabilities.workspace_roots(),
        }),
        cors,
    )
}

fn list_capability_tool_executions_handler(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let limit = usize::try_from(query_u32(query, "limit", 50).clamp(1, 200)).unwrap_or(50);
    let active = rt.tool_runtime.active_executions();
    let recent = rt.tool_runtime.recent_executions(limit);
    json_response(
        StatusCode::OK,
        json!({
            "active": active,
            "recent": recent,
        }),
        cors,
    )
}

fn list_capability_approvals_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snap = rt.tool_runtime.approvals().snapshot();
    json_response(
        StatusCode::OK,
        serde_json::to_value(snap).unwrap_or_default(),
        cors,
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecideApprovalPayload {
    decision: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn decide_capability_approval_handler(
    rt: &Arc<DaemonRuntime>,
    approval_id: &str,
    body: Option<Value>,
    is_extension: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: DecideApprovalPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid approval decision payload: {err}"), cors),
    };
    let normalized = payload.decision.trim().to_ascii_lowercase();
    let kind = match normalized.as_str() {
        "allow_once" | "allowonce" | "allow" => crate::approvals::ApprovalDecisionKind::AllowOnce,
        "allow_session" | "allowsession" => crate::approvals::ApprovalDecisionKind::AllowSession,
        "allow_persist" | "allowpersist" => crate::approvals::ApprovalDecisionKind::AllowPersist,
        "deny_once" | "denyonce" | "deny" => crate::approvals::ApprovalDecisionKind::DenyOnce,
        "deny_persist" | "denypersist" => crate::approvals::ApprovalDecisionKind::DenyPersist,
        other => {
            return bad_request(&format!("unsupported approval decision '{other}'"), cors);
        }
    };
    if is_extension
        && matches!(
            kind,
            crate::approvals::ApprovalDecisionKind::AllowPersist
                | crate::approvals::ApprovalDecisionKind::DenyPersist
        )
    {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new("forbidden")
                .with_detail("browser extension cannot persist approval rules; use allow_once or deny_once"),
            cors,
        );
    }
    match rt
        .tool_runtime
        .approvals()
        .decide(approval_id, kind, payload.reason)
    {
        Ok(rec) => {
            if matches!(
                kind,
                crate::approvals::ApprovalDecisionKind::AllowPersist
                    | crate::approvals::ApprovalDecisionKind::DenyPersist
            ) {
                let _ = rt.tool_runtime.cancel_disallowed_by_current_policy();
                let snap = rt.capabilities.snapshot();
                rt.bus.publish(
                    "capabilities.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    json!({
                        "action": "approval_persisted",
                        "capabilityKind": rec.capability_kind,
                        "capabilityId": rec.capability_id,
                        "capabilityRevision": snap.capability_revision,
                    }),
                );
            }
            let snapshot = rt.tool_runtime.approvals().snapshot();
            json_response(
                StatusCode::OK,
                json!({
                    "approval": rec,
                    "snapshot": snapshot,
                }),
                cors,
            )
        }
        Err(detail) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(detail),
            cors,
        ),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CancelApprovalPayload {
    reason: Option<String>,
}

fn cancel_capability_approval_handler(
    rt: &Arc<DaemonRuntime>,
    approval_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let payload: CancelApprovalPayload = body
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let reason = payload
        .reason
        .unwrap_or_else(|| "approval cancelled via API".into());
    match rt.tool_runtime.approvals().cancel(approval_id, &reason) {
        Ok(rec) => json_response(
            StatusCode::OK,
            json!({
                "approval": rec,
                "snapshot": rt.tool_runtime.approvals().snapshot(),
            }),
            cors,
        ),
        Err(detail) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(detail),
            cors,
        ),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpAuthorizePayload {
    authorized: bool,
}

async fn authorize_capability_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: McpAuthorizePayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid authorize payload: {err}"), cors),
    };
    let now_ms = crate::events::now_unix_ms();
    match rt
        .capabilities
        .set_mcp_authorized(server_id, payload.authorized, now_ms)
    {
        Ok((_gov, outcome)) => {
            rt.capability_sync.on_capability_outcome(&outcome).await;
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "mcp_authorize",
                    "serverId": server_id,
                    "authorized": payload.authorized,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "catalogChanged": outcome.catalog_changed,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "authorized": payload.authorized,
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "snapshot": outcome.snapshot,
                }),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::Validation(detail)) => {
            if detail.to_ascii_lowercase().contains("not found") {
                error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
            } else {
                bad_request(&detail, cors)
            }
        }
        Err(crate::capabilities::CapabilityUpdateError::RevisionConflict { expected, current }) => {
            error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::TRANSACTION_CONFLICT).with_detail(format!(
                    "capabilities revision conflict: expected {expected}, current {current}"
                )),
                cors,
            )
        }
        Err(crate::capabilities::CapabilityUpdateError::Storage(detail)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        ),
    }
}

fn mcp_connect_error_response(
    detail: String,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("not found") {
        error_response(StatusCode::NOT_FOUND, &ApiError::not_found(detail), cors)
    } else if lower.contains("not authorized")
        || lower.contains("disabled")
        || lower.contains("denied")
        || lower.contains("blocked")
    {
        error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::UNAUTHORIZED).with_detail(detail),
            cors,
        )
    } else {
        error_response(
            StatusCode::BAD_GATEWAY,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        )
    }
}

async fn connect_capability_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.mcp_client.connect(server_id).await {
        Ok(server) => {
            let snapshot = rt.capabilities.snapshot();
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "mcp_connect",
                    "serverId": server_id,
                    "capabilityRevision": snapshot.capability_revision,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "server": server,
                    "snapshot": snapshot,
                }),
                cors,
            )
        }
        Err(detail) => mcp_connect_error_response(detail, cors),
    }
}

async fn disconnect_capability_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    rt.mcp_client.disconnect(server_id).await;
    let snapshot = rt.capabilities.snapshot();
    rt.bus.publish(
        "capabilities.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({
            "action": "mcp_disconnect",
            "serverId": server_id,
            "capabilityRevision": snapshot.capability_revision,
        }),
    );
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "snapshot": snapshot,
        }),
        cors,
    )
}

async fn refresh_capability_mcp_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.mcp_client.refresh_server(server_id).await {
        Ok(server) => {
            let snapshot = rt.capabilities.snapshot();
            rt.bus.publish(
                "capabilities.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "action": "mcp_refresh",
                    "serverId": server_id,
                    "capabilityRevision": snapshot.capability_revision,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "server": server,
                    "snapshot": snapshot,
                }),
                cors,
            )
        }
        Err(detail) => mcp_connect_error_response(detail, cors),
    }
}

fn get_capability_mcp_secrets_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let summary = rt.mcp_client.server_secrets_summary(server_id);
    json_response(StatusCode::OK, json!({ "summary": summary }), cors)
}

fn put_capability_mcp_secrets_handler(
    rt: &Arc<DaemonRuntime>,
    server_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let entry: crate::mcp_client::McpServerSecretsEntry = match serde_json::from_value(body) {
        Ok(e) => e,
        Err(err) => return bad_request(&format!("invalid mcp secrets payload: {err}"), cors),
    };
    match rt.mcp_client.set_server_secrets(server_id, entry) {
        Ok(summary) => json_response(StatusCode::OK, json!({ "summary": summary }), cors),
        Err(detail) => bad_request(&detail, cors),
    }
}

fn percent_decode_path(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = bytes.get(index + 1..index + 3);
                match hex.and_then(|pair| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                }) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

// ---------------------------------------------------------------------------
// 端口部分合并 / Endpoints CRUD / Bypass CRUD / Ingress / Onboarding / Test Request
// ---------------------------------------------------------------------------

fn merge_partial_ports_body(
    mut body: Value,
    current_ports: &qioqio_contract::PortsConfig,
) -> Value {
    let Some(body_obj) = body.as_object_mut() else {
        return body;
    };
    let Some(ports_val) = body_obj.get("ports") else {
        return body;
    };
    let Some(patch_obj) = ports_val.as_object() else {
        return body;
    };
    let mut base = serde_json::to_value(current_ports).unwrap_or(Value::Null);
    if let Some(base_obj) = base.as_object_mut() {
        for (k, v) in patch_obj {
            base_obj.insert(k.clone(), v.clone());
        }
        body_obj.insert("ports".to_string(), Value::Object(base_obj.clone()));
    }
    body
}

fn persist_endpoints_doc(
    rt: &Arc<DaemonRuntime>,
    reg: &qioqio_policy::EndpointRegistry,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&reg.to_document())
        .map_err(|err| format!("serialize endpoints failed: {err}"))?;
    crate::paths::write_private_atomic(&rt.paths.endpoints_file(), &bytes)
        .map_err(|err| format!("persist endpoints failed: {err}"))
}

fn list_endpoints_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let reg = rt.plane.endpoints();
    json_response(
        StatusCode::OK,
        json!({
            "version": 1,
            "endpoints": reg.to_contract(),
        }),
        cors,
    )
}

fn put_endpoints_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let raw_list = body.get("endpoints").cloned().unwrap_or(body);
    let items: Vec<qioqio_contract::EndpointConfig> = match serde_json::from_value(raw_list) {
        Ok(list) => list,
        Err(err) => return bad_request(&format!("invalid endpoints array: {err}"), cors),
    };
    let mut next = (*rt.plane.endpoints()).clone();
    if let Err(err) = next.replace_from_contract(&items) {
        return bad_request(&err.to_string(), cors);
    }
    if let Err(detail) = persist_endpoints_doc(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    let out = next.to_contract();
    rt.plane.update_endpoints(next);
    rt.bus.publish(
        "endpoints.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "action": "replaced", "count": out.len() }),
    );
    json_response(
        StatusCode::OK,
        json!({ "version": 1, "endpoints": out }),
        cors,
    )
}

fn create_endpoint_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload = body.get("endpoint").cloned().unwrap_or(body);
    let mut cfg: qioqio_contract::EndpointConfig = match serde_json::from_value(payload) {
        Ok(c) => c,
        Err(err) => return bad_request(&format!("invalid endpoint payload: {err}"), cors),
    };
    cfg.custom = true;
    let mut next = (*rt.plane.endpoints()).clone();
    let created = match next.upsert_from_contract(&cfg) {
        Ok(c) => c,
        Err(err) => return bad_request(&err.to_string(), cors),
    };
    if let Err(detail) = persist_endpoints_doc(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_endpoints(next);
    rt.bus.publish(
        "endpoints.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "endpointId": created.id, "action": "upserted" }),
    );
    json_response(
        StatusCode::CREATED,
        serde_json::to_value(created).unwrap_or_default(),
        cors,
    )
}

fn patch_endpoint_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let mut next = (*rt.plane.endpoints()).clone();
    match next.patch_from_value(&id, &body) {
        Ok(Some(updated)) => {
            if let Err(detail) = persist_endpoints_doc(rt, &next) {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ApiError::new(codes::INTERNAL).with_detail(detail),
                    cors,
                );
            }
            rt.plane.update_endpoints(next);
            rt.bus.publish(
                "endpoints.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "endpointId": id, "action": "patched" }),
            );
            json_response(
                StatusCode::OK,
                serde_json::to_value(updated).unwrap_or_default(),
                cors,
            )
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("endpoint '{id}' not found")),
            cors,
        ),
        Err(err) => bad_request(&err.to_string(), cors),
    }
}

fn delete_endpoint_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let mut next = (*rt.plane.endpoints()).clone();
    match next.delete_custom(&id) {
        Ok(true) => {
            if let Err(detail) = persist_endpoints_doc(rt, &next) {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ApiError::new(codes::INTERNAL).with_detail(detail),
                    cors,
                );
            }
            rt.plane.update_endpoints(next);
            rt.bus.publish(
                "endpoints.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "endpointId": id, "action": "deleted" }),
            );
            json_response(StatusCode::OK, json!({ "deleted": true }), cors)
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("endpoint '{id}' not found")),
            cors,
        ),
        Err(err) => error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(err.to_string()),
            cors,
        ),
    }
}

fn persist_custom_protocols_doc(
    rt: &Arc<DaemonRuntime>,
    reg: &qioqio_policy::CustomProtocolRegistry,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&reg.to_document())
        .map_err(|err| format!("serialize custom-protocols failed: {err}"))?;
    crate::paths::write_private_atomic(&rt.paths.custom_protocols_file(), &bytes)
        .map_err(|err| format!("persist custom-protocols failed: {err}"))
}

fn sync_custom_protocol_endpoints(
    rt: &Arc<DaemonRuntime>,
    specs: &[qioqio_policy::CustomProtocolSpec],
) -> Result<usize, String> {
    if specs.is_empty() {
        return Ok(0);
    }
    let mut endpoints = (*rt.plane.endpoints()).clone();
    let builtin_ids = endpoints.builtin_ids();
    let mut synced = 0usize;
    for spec in specs {
        let rule = spec.to_endpoint_rule();
        let cfg = rule.to_contract(&builtin_ids);
        endpoints
            .upsert_from_contract(&cfg)
            .map_err(|err| format!("sync endpoint for '{}' failed: {err}", spec.id))?;
        synced += 1;
    }
    persist_endpoints_doc(rt, &endpoints)?;
    rt.plane.update_endpoints(endpoints);
    rt.bus.publish(
        "endpoints.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "action": "synced_from_custom_protocols", "count": synced }),
    );
    Ok(synced)
}

fn list_custom_protocols_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let reg = rt.plane.custom_protocols();
    json_response(
        StatusCode::OK,
        json!({
            "version": 1,
            "schema": qioqio_policy::CUSTOM_PROTOCOL_SCHEMA,
            "protocols": reg.protocols(),
            "template": qioqio_policy::CustomProtocolRegistry::builtin_template(),
        }),
        cors,
    )
}

fn upsert_custom_protocol_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let sync_endpoint = body
        .get("syncEndpoint")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let payload = body.get("protocol").cloned().unwrap_or(body);
    let parsed: qioqio_policy::CustomProtocolSpec = match serde_json::from_value(payload) {
        Ok(spec) => spec,
        Err(err) => return bad_request(&format!("invalid custom protocol payload: {err}"), cors),
    };
    let mut next = (*rt.plane.custom_protocols()).clone();
    let saved = match next.upsert(parsed) {
        Ok(spec) => spec,
        Err(err) => return bad_request(&err.to_string(), cors),
    };
    if let Err(detail) = persist_custom_protocols_doc(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_custom_protocols(next);
    let endpoints_synced = if sync_endpoint {
        match sync_custom_protocol_endpoints(rt, std::slice::from_ref(&saved)) {
            Ok(n) => n,
            Err(detail) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ApiError::new(codes::INTERNAL).with_detail(detail),
                    cors,
                );
            }
        }
    } else {
        0
    };
    rt.bus.publish(
        "custom_protocols.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "protocolId": saved.id, "action": "upserted", "endpointsSynced": endpoints_synced }),
    );
    json_response(
        StatusCode::OK,
        json!({
            "version": 1,
            "protocol": saved,
            "endpointsSynced": endpoints_synced,
        }),
        cors,
    )
}

fn import_custom_protocols_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let sync_endpoints = body
        .get("syncEndpoints")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let specs = if let Some(raw_str) = body.get("json").and_then(Value::as_str) {
        match qioqio_policy::CustomProtocolRegistry::parse_import_json(raw_str) {
            Ok(list) => list,
            Err(err) => return bad_request(&err.to_string(), cors),
        }
    } else {
        match qioqio_policy::CustomProtocolRegistry::parse_import_value(&body) {
            Ok(list) => list,
            Err(err) => return bad_request(&err.to_string(), cors),
        }
    };
    let mut next = (*rt.plane.custom_protocols()).clone();
    let mut imported = Vec::with_capacity(specs.len());
    for spec in specs {
        match next.upsert(spec) {
            Ok(saved) => imported.push(saved),
            Err(err) => return bad_request(&err.to_string(), cors),
        }
    }
    if let Err(detail) = persist_custom_protocols_doc(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_custom_protocols(next);
    let endpoints_synced = if sync_endpoints {
        match sync_custom_protocol_endpoints(rt, &imported) {
            Ok(n) => n,
            Err(detail) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ApiError::new(codes::INTERNAL).with_detail(detail),
                    cors,
                );
            }
        }
    } else {
        0
    };
    rt.bus.publish(
        "custom_protocols.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "action": "imported", "imported": imported.len(), "endpointsSynced": endpoints_synced }),
    );
    json_response(
        StatusCode::OK,
        json!({
            "version": 1,
            "imported": imported.len(),
            "protocols": imported,
            "endpointsSynced": endpoints_synced,
        }),
        cors,
    )
}

fn delete_custom_protocol_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let params = query_params(query);
    let remove_endpoint = params
        .iter()
        .any(|(k, v)| k == "removeEndpoint" && (v == "true" || v == "1"));
    let mut next = (*rt.plane.custom_protocols()).clone();
    if !next.delete(&id) {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("custom protocol '{id}' not found")),
            cors,
        );
    }
    if let Err(detail) = persist_custom_protocols_doc(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_custom_protocols(next);
    let mut endpoint_removed = false;
    if remove_endpoint {
        let mut endpoints = (*rt.plane.endpoints()).clone();
        if let Ok(true) = endpoints.delete_custom(&id)
            && persist_endpoints_doc(rt, &endpoints).is_ok()
        {
            rt.plane.update_endpoints(endpoints);
            endpoint_removed = true;
            rt.bus.publish(
                "endpoints.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "endpointId": id, "action": "deleted" }),
            );
        }
    }
    rt.bus.publish(
        "custom_protocols.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "protocolId": id, "action": "deleted", "endpointRemoved": endpoint_removed }),
    );
    json_response(
        StatusCode::OK,
        json!({ "deleted": true, "endpointRemoved": endpoint_removed }),
        cors,
    )
}

fn persist_bypass_docs(
    rt: &Arc<DaemonRuntime>,
    bypass: &qioqio_policy::BypassConfig,
) -> Result<(), String> {
    let policy_bytes = serde_json::to_vec_pretty(&bypass.to_policy_document())
        .map_err(|err| format!("serialize policy.json failed: {err}"))?;
    crate::paths::write_private_atomic(&rt.paths.policy_file(), &policy_bytes)
        .map_err(|err| format!("persist policy.json failed: {err}"))?;
    let overrides_bytes = serde_json::to_vec_pretty(bypass.overrides())
        .map_err(|err| format!("serialize overrides.json failed: {err}"))?;
    crate::paths::write_private_atomic(&rt.paths.overrides_file(), &overrides_bytes)
        .map_err(|err| format!("persist overrides.json failed: {err}"))
}

fn list_bypass_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let snap = rt.plane.bypass().bypass_snapshot();
    json_response(
        StatusCode::OK,
        serde_json::to_value(snap).unwrap_or_default(),
        cors,
    )
}

fn put_bypass_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let snap: qioqio_contract::BypassSnapshot = match serde_json::from_value(body) {
        Ok(s) => s,
        Err(err) => return bad_request(&format!("invalid bypass snapshot: {err}"), cors),
    };
    let mut next = (*rt.plane.bypass()).clone();
    if let Err(err) = next.replace_snapshot(&snap) {
        return bad_request(&err.to_string(), cors);
    }
    if let Err(detail) = persist_bypass_docs(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    let out = next.bypass_snapshot();
    rt.plane.update_bypass(next);
    rt.bus.publish(
        "bypass.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "action": "replaced" }),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(out).unwrap_or_default(),
        cors,
    )
}

fn create_bypass_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let rule: qioqio_contract::BypassRule = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid bypass rule: {err}"), cors),
    };
    let mut next = (*rt.plane.bypass()).clone();
    let saved = match next.upsert_rule(&rule) {
        Ok(r) => r,
        Err(err) => return bad_request(&err.to_string(), cors),
    };
    if let Err(detail) = persist_bypass_docs(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_bypass(next);
    rt.bus.publish(
        "bypass.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "ruleId": saved.id, "action": "upserted" }),
    );
    json_response(
        StatusCode::CREATED,
        serde_json::to_value(saved).unwrap_or_default(),
        cors,
    )
}

fn patch_bypass_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let mut next = (*rt.plane.bypass()).clone();
    match next.patch_rule(&id, &body) {
        Ok(Some(updated)) => {
            if let Err(detail) = persist_bypass_docs(rt, &next) {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ApiError::new(codes::INTERNAL).with_detail(detail),
                    cors,
                );
            }
            rt.plane.update_bypass(next);
            rt.bus.publish(
                "bypass.updated",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({ "ruleId": id, "action": "patched" }),
            );
            json_response(
                StatusCode::OK,
                serde_json::to_value(updated).unwrap_or_default(),
                cors,
            )
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("bypass rule '{id}' not found")),
            cors,
        ),
        Err(err) => bad_request(&err.to_string(), cors),
    }
}

fn delete_bypass_handler(
    rt: &Arc<DaemonRuntime>,
    raw_id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let id = percent_decode(raw_id);
    let mut next = (*rt.plane.bypass()).clone();
    if !next.delete_rule(&id) {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(format!("bypass rule '{id}' not found")),
            cors,
        );
    }
    if let Err(detail) = persist_bypass_docs(rt, &next) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    rt.plane.update_bypass(next);
    rt.bus.publish(
        "bypass.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "ruleId": id, "action": "deleted" }),
    );
    json_response(StatusCode::OK, json!({ "deleted": true }), cors)
}

async fn build_live_ingress_states(rt: &Arc<DaemonRuntime>) -> Vec<qioqio_contract::IngressState> {
    let configured = rt.settings.read().await.ingress.clone();
    let active_takeover = rt.proxy_transaction.active_summary();
    let launch_sessions = rt.launch.list(rt.system_proxy_context.process.as_ref());
    let running_launches = launch_sessions
        .iter()
        .filter(|s| s.status == qioqio_contract::LaunchSessionStatus::Running)
        .count();
    let frontend_port = rt.resolved_ports_snapshot().frontend;
    let shim_dir = std::env::var("QIOQIO_SHIM_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".local/share/qioqio/bin"))
        });
    let shim_count = shim_dir
        .as_deref()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .map(|rd| {
            rd.filter_map(std::result::Result::ok)
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name != "qioqio-daemon"
                        && name != "qioqio-cli"
                        && name != "scproxy"
                        && e.path().is_file()
                })
                .count()
        })
        .unwrap_or(0);

    let pref_for = |mode: qioqio_contract::IngressMode, default_enabled: bool| -> bool {
        configured
            .iter()
            .find(|i| i.mode == mode)
            .map_or(default_enabled, |i| i.enabled)
    };

    vec![
        qioqio_contract::IngressState {
            mode: qioqio_contract::IngressMode::SystemProxy,
            enabled: pref_for(
                qioqio_contract::IngressMode::SystemProxy,
                active_takeover.is_some(),
            ),
            active: active_takeover.is_some(),
            detail: Some(match active_takeover {
                Some(ref summary) => format!(
                    "已接管 {} 个网络服务 ({})",
                    summary.applied_services.len(),
                    summary.applied_services.join(", ")
                ),
                None => "未接管系统代理（services_only；请使用接管/恢复流程显式操作）".into(),
            }),
        },
        qioqio_contract::IngressState {
            mode: qioqio_contract::IngressMode::CliWrapper,
            enabled: pref_for(qioqio_contract::IngressMode::CliWrapper, shim_count > 0),
            active: shim_count > 0 && frontend_port > 0,
            detail: Some(if shim_count > 0 {
                format!("已安装 {shim_count} 个 CLI shim（经 HTTP_PROXY 注入）")
            } else {
                "未检测到 CLI shim；可运行 install-cli-shim.sh 安装".into()
            }),
        },
        qioqio_contract::IngressState {
            mode: qioqio_contract::IngressMode::ConsoleLaunch,
            enabled: pref_for(qioqio_contract::IngressMode::ConsoleLaunch, true),
            active: frontend_port > 0,
            detail: Some(if running_launches > 0 {
                format!("已就绪（当前 {running_launches} 个运行中 Launch 会话）")
            } else {
                format!("已就绪（Frontend 127.0.0.1:{frontend_port}）")
            }),
        },
        qioqio_contract::IngressState {
            mode: qioqio_contract::IngressMode::NetworkExtension,
            enabled: false,
            active: false,
            detail: Some(
                "macOS Network Extension（Redirector）尚未启用：需要独立签名 System Extension"
                    .into(),
            ),
        },
    ]
}

async fn get_ingress_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let ingress = build_live_ingress_states(rt).await;
    json_response(StatusCode::OK, json!({ "ingress": ingress }), cors)
}

async fn patch_ingress_handler(
    rt: &Arc<DaemonRuntime>,
    raw_mode: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let mode_str = percent_decode(raw_mode);
    let mode: qioqio_contract::IngressMode =
        match serde_json::from_value(Value::String(mode_str.clone())) {
            Ok(m) => m,
            Err(_) => {
                return bad_request(&format!("unknown ingress mode '{mode_str}'"), cors);
            }
        };
    let Some(enabled) = body
        .as_ref()
        .and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
    else {
        return bad_request("missing boolean 'enabled' in body", cors);
    };

    if mode == qioqio_contract::IngressMode::NetworkExtension && enabled {
        return error_response(
            StatusCode::CONFLICT,
            &ApiError::new(codes::INVALID_CONFIG).with_detail(
                "network_extension requires a signed macOS System Extension and cannot be enabled dynamically",
            ),
            cors,
        );
    }

    if mode == qioqio_contract::IngressMode::SystemProxy {
        let is_active = rt.proxy_transaction.active_summary().is_some();
        if enabled != is_active {
            return error_response(
                StatusCode::CONFLICT,
                &ApiError::new(codes::INVALID_CONFIG).with_detail(
                    "changing live macOS system proxy requires explicit POST /api/takeover or POST /api/proxy/restore",
                ),
                cors,
            );
        }
    }

    {
        let mut settings = rt.settings.write().await;
        if let Some(entry) = settings.ingress.iter_mut().find(|i| i.mode == mode) {
            entry.enabled = enabled;
        } else {
            settings.ingress.push(qioqio_contract::IngressState {
                mode,
                enabled,
                active: false,
                detail: None,
            });
        }
        if let Err(err) = settings.save(&rt.paths.settings_file()) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
                cors,
            );
        }
    }

    let live = build_live_ingress_states(rt).await;
    rt.bus.publish(
        "ingress.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "mode": mode, "enabled": enabled }),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(live).unwrap_or_default(),
        cors,
    )
}

async fn onboarding_env_check_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let macos_ver = if cfg!(target_os = "macos") {
        tokio::task::spawn_blocking(|| {
            std::process::Command::new("/usr/bin/sw_vers")
                .arg("-productVersion")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| std::env::consts::OS.to_string())
    } else {
        std::env::consts::OS.to_string()
    };

    let networksetup_available = std::path::Path::new("/usr/sbin/networksetup").is_file();
    let existing_proxy = match rt.proxy.backend() {
        Some(backend) => {
            let backend = Arc::clone(backend);
            tokio::task::spawn_blocking(move || backend.read_active())
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .and_then(|map| serde_json::to_value(map).ok())
                .unwrap_or_else(|| json!({}))
        }
        None => json!({}),
    };

    let (ports, resolved) = {
        let cfg = rt.config.read().await;
        (cfg.ports.clone(), rt.resolved_ports_snapshot())
    };
    let mut conflict_ports = Vec::new();
    for (name, configured_port, live_port) in [
        ("frontend", ports.frontend, resolved.frontend),
        ("mitm", ports.mitm, resolved.mitm),
        ("control", ports.control, resolved.control),
    ] {
        if configured_port > 0
            && live_port != configured_port
            && std::net::TcpListener::bind((qioqio_contract::ports::BIND_HOST, configured_port))
                .is_err()
        {
            conflict_ports.push(json!({
                "port": configured_port,
                "holder": format!("{name} listener port occupied by another process"),
            }));
        }
    }

    json_response(
        StatusCode::OK,
        json!({
            "macOS": macos_ver,
            "networksetupAvailable": networksetup_available,
            "existingProxy": existing_proxy,
            "conflictPorts": conflict_ports,
        }),
        cors,
    )
}

async fn onboarding_backup_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let backup_dir = rt.paths.backups_dir();
    if let Err(err) = std::fs::create_dir_all(&backup_dir) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL)
                .with_detail(format!("create backups dir failed: {err}")),
            cors,
        );
    }
    let existing_proxy = match rt.proxy.backend() {
        Some(backend) => {
            let backend = Arc::clone(backend);
            tokio::task::spawn_blocking(move || backend.read_snapshot())
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .and_then(|s| serde_json::to_value(s).ok())
        }
        None => None,
    };
    let config_raw = std::fs::read_to_string(rt.paths.config_file()).ok();
    let settings_raw = std::fs::read_to_string(rt.paths.settings_file()).ok();
    let ts_ms = crate::events::now_unix_ms();
    let out_path = backup_dir.join(format!("onboarding-{ts_ms}.json"));
    let payload = json!({
        "capturedAtMs": ts_ms,
        "homeDir": rt.paths.home().display().to_string(),
        "systemProxySnapshot": existing_proxy,
        "configJson": config_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
        "settingsJson": settings_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
    });
    let bytes = serde_json::to_vec_pretty(&payload).unwrap_or_default();
    if let Err(err) = crate::paths::write_private_atomic(&out_path, &bytes) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL)
                .with_detail(format!("write onboarding backup failed: {err}")),
            cors,
        );
    }
    json_response(
        StatusCode::OK,
        json!({ "snapshotPath": out_path.display().to_string() }),
        cors,
    )
}

async fn onboarding_provider_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let provider_val = body
        .get("provider")
        .cloned()
        .unwrap_or_else(|| body.clone());
    let key_str = body
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let id = provider_val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("onboarding-custom")
        .to_string();
    let name = provider_val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let base_url = provider_val
        .get("baseUrl")
        .or_else(|| provider_val.get("base_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.openai.com/v1")
        .to_string();
    let protocol: qioqio_contract::ProviderProtocol = provider_val
        .get("protocol")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or(qioqio_contract::ProviderProtocol::OpenaiCompat);
    let hosts: Vec<String> = provider_val
        .get("hosts")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let enabled = provider_val
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let local = provider_val
        .get("local")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let meta = qioqio_policy::providers::ProviderMeta {
        id: id.clone(),
        name,
        base_url,
        protocol,
        hosts,
        enabled,
        local,
        config_source: Some("onboarding".to_string()),
        ..qioqio_policy::providers::ProviderMeta::default()
    };
    let now_ms = crate::events::now_unix_ms() as f64;
    let saved = match crate::providers::create_provider(
        meta.clone(),
        &rt.plane,
        &rt.paths.providers_file(),
        now_ms,
    ) {
        Ok(p) => p,
        Err(detail) if detail.contains("already exists") => {
            match crate::providers::patch_provider(
                &id,
                crate::providers::ProviderPatchInput {
                    name: Some(meta.name),
                    base_url: Some(meta.base_url),
                    protocol: Some(meta.protocol),
                    hosts: Some(meta.hosts),
                    enabled: Some(meta.enabled),
                    local: Some(meta.local),
                    price: None,
                    auth_type: None,
                    health: None,
                    discovered_models: meta.discovered_models.clone(),
                    model_limits: Default::default(),
                },
                &rt.plane,
                &rt.paths.providers_file(),
                now_ms,
            ) {
                Ok(Some(p)) => p,
                Ok(None) => return bad_request("provider disappeared during update", cors),
                Err(e) => return bad_request(&e, cors),
            }
        }
        Err(detail) => return bad_request(&detail, cors),
    };
    if let Some(raw_key) = key_str
        && let Err(detail) = rt.key_store.set_key(&saved.id, &raw_key, unix_seconds())
    {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(detail),
            cors,
        );
    }
    let view = rt
        .plane
        .providers()
        .map(|reg| serde_json::to_value(reg.to_contract(&saved)).unwrap_or_default())
        .unwrap_or_default();
    rt.bus.publish(
        "provider.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        json!({ "providerId": saved.id, "action": "onboarding_upserted" }),
    );
    json_response(StatusCode::OK, view, cors)
}

async fn gateway_test_request_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let started = std::time::Instant::now();
    let requested_model = body
        .as_ref()
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let requested_provider = body
        .as_ref()
        .and_then(|v| v.get("providerId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let dry_run = body
        .as_ref()
        .and_then(|v| v.get("dryRun"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let resolved = rt.resolved_ports_snapshot();
    if resolved.frontend == 0 || resolved.mitm == 0 {
        return json_response(
            StatusCode::OK,
            json!({
                "ok": false,
                "ttftMs": (started.elapsed().as_secs_f64() * 1000.0).round(),
                "marker": format!("gw-offline-{}", crate::events::now_unix_ms()),
                "detail": "frontend or mitm listener is not bound",
            }),
            cors,
        );
    }

    let frontend_reachable =
        tokio::net::TcpStream::connect((qioqio_contract::ports::BIND_HOST, resolved.frontend))
            .await
            .is_ok();
    let mitm_reachable =
        tokio::net::TcpStream::connect((qioqio_contract::ports::BIND_HOST, resolved.mitm))
            .await
            .is_ok();

    let model =
        requested_model.unwrap_or_else(|| rt.models.choose_selection("openai-responses", "", "").0);
    let snap = rt.plane.snapshot();
    let evaluator =
        qioqio_policy::PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref())
            .with_traffic_mode(rt.plane.traffic_mode());
    let dry_input = qioqio_contract::DryRunInput {
        host: "api.openai.com".to_string(),
        port: 443,
        method: Some("POST".to_string()),
        path: Some("/v1/responses".to_string()),
        app_stable_key: None,
        ingress_mode: qioqio_contract::IngressMode::ConsoleLaunch,
    };
    let eval_res = evaluator.dry_run(&snap.endpoints, &dry_input, &model, false);

    let target_provider = requested_provider
        .or_else(|| {
            eval_res
                .primary
                .provider
                .clone()
                .filter(|p| !p.starts_with("group:") && p != "intent:auto")
        })
        .or_else(|| {
            snap.providers.as_deref().and_then(|reg| {
                reg.list()
                    .into_iter()
                    .find(|p| p.enabled && (p.local || reg.key_stored(&p.id)))
                    .map(|p| p.id.clone())
            })
        });

    let mut probe_detail = String::new();
    let mut probe_ok = true;
    if !dry_run
        && let Some(ref pid) = target_provider
        && let Some(reg) = snap.providers.as_deref()
        && let Some(meta) = reg.get(pid)
        && (meta.local || reg.key_stored(pid))
    {
        match crate::providers::probe_provider(
            pid,
            &rt.plane,
            &rt.key_store,
            &rt.paths.providers_file(),
        )
        .await
        {
            Ok(res) => {
                probe_ok = res.ok;
                probe_detail = if res.ok {
                    format!("upstream {pid} probed ok")
                } else {
                    res.error
                        .unwrap_or_else(|| format!("upstream {pid} probe failed"))
                };
            }
            Err(err) => {
                probe_ok = false;
                probe_detail = err;
            }
        }
    }

    let elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
    let ok = frontend_reachable && mitm_reachable && probe_ok;
    let marker = format!("qioqio-test-{}", crate::events::now_unix_ms());
    let detail = if !frontend_reachable || !mitm_reachable {
        format!(
            "loopback listener unreachable (frontend={frontend_reachable}, mitm={mitm_reachable})"
        )
    } else if !probe_detail.is_empty() {
        probe_detail
    } else {
        format!(
            "Frontend 127.0.0.1:{} + MITM 127.0.0.1:{} ready; decision={}",
            resolved.frontend, resolved.mitm, eval_res.primary.decision
        )
    };

    json_response(
        StatusCode::OK,
        json!({
            "ok": ok,
            "ttftMs": elapsed_ms,
            "marker": marker,
            "decision": eval_res.primary.decision,
            "provider": target_provider,
            "model": model,
            "frontendPort": resolved.frontend,
            "mitmPort": resolved.mitm,
            "detail": detail,
        }),
        cors,
    )
}

// ---------------------------------------------------------------------------
// 查询参数小工具

fn query_params(query: Option<&str>) -> Vec<(String, String)> {
    let Some(query) = query else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = bytes.get(index + 1..index + 3);
                match hex.and_then(|pair| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                }) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn param_str(params: &[(String, String)], key: &str) -> Option<String> {
    params
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty())
}

fn query_u32(query: Option<&str>, key: &str, default: u32) -> u32 {
    query_params(query)
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(default)
}

fn unix_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod takeover_tests {
    use super::*;
    use std::net::TcpListener as StdListener;

    /// 以确定性 probe 表驱动 [`conflict_entries`]。
    fn entries(
        targets: &[u16],
        reserved: &[u16],
        held: &[u16],
        in_use: &[u16],
    ) -> Vec<PortConflict> {
        conflict_entries(targets, reserved, held, &|port| in_use.contains(&port))
    }

    #[test]
    fn takeover_target_not_held_is_conflict_even_if_free() {
        // frontend 目标端口没被本 daemon 持有（gateway 挂掉退回配置端口）：
        // 即便探测显示空闲也是冲突 —— 系统代理会指向死端口。
        let got = entries(&[18_080], &[8_787], &[18_082], &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].port, 18_080);
        assert_eq!(got[0].holder, None, "holder 未知时绝不编造进程名");
    }

    #[test]
    fn takeover_target_held_by_daemon_is_never_conflict() {
        let got = entries(&[18_080], &[8_787], &[18_080, 18_082], &[18_080]);
        assert!(got.is_empty(), "own listener is not a conflict: {got:?}");
    }

    #[test]
    fn reserved_ports_conflict_only_when_other_process_holds_them() {
        // gateway 被他人占用 → 冲突；空闲 → 不冲突；被自己持有 → 不冲突。
        let got = entries(&[18_080], &[8_787], &[18_080], &[8_787]);
        assert_eq!(
            got,
            vec![PortConflict {
                port: 8_787,
                holder: None,
            }]
        );
        assert!(entries(&[18_080], &[8_787], &[18_080], &[]).is_empty());
        assert!(
            entries(&[18_080], &[8_787], &[18_080, 8_787], &[8_787]).is_empty(),
            "reserved port held by this daemon is fine"
        );
    }

    #[test]
    fn duplicate_ports_report_once() {
        // socks 目标与保留位撞同一端口 → 只报一条。
        let got = entries(&[18_083, 18_083], &[18_083], &[], &[18_083]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].port, 18_083);
    }

    #[test]
    fn port_in_use_matches_real_listener() {
        let listener = StdListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(port_in_use(port), "bound ephemeral port must read in-use");
        drop(listener);
        assert!(
            StdListener::bind(("127.0.0.1", port)).is_ok(),
            "released port must be rebindable (probe was not leaking)"
        );
    }
}

/// Host 判定纯函数单测（t-host-header）：判定必须 fail-closed——缺失 /
/// 非 UTF-8 / 无端口 / 端口不符 / 错主机一律 false，绝不放行。
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StartExtensionPairPayload {
    extension_name: Option<String>,
    browser_hint: Option<String>,
}

fn extension_id_from_origin(origin: &str) -> Option<&str> {
    origin
        .strip_prefix("chrome-extension://")
        .or_else(|| origin.strip_prefix("moz-extension://"))
}

fn start_extension_pair_handler(
    rt: &Arc<DaemonRuntime>,
    headers: &http::HeaderMap,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(origin) = headers
        .get(http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| is_extension_origin(o))
    else {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST)
                .with_detail("extension pairing requires valid browser extension origin"),
            cors,
        );
    };
    let Some(extension_id) = extension_id_from_origin(origin) else {
        return bad_request("invalid extension origin", cors);
    };
    let payload: StartExtensionPairPayload = match body {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(err) => return bad_request(&format!("invalid pair start payload: {err}"), cors),
        },
        None => StartExtensionPairPayload::default(),
    };

    let now_ms = crate::events::now_unix_ms();
    match rt.extension_pairing.start(
        origin,
        extension_id,
        payload.extension_name,
        payload.browser_hint,
        now_ms,
    ) {
        Ok(started) => {
            let control_port = rt.control_port.load(Ordering::SeqCst);
            rt.bus.publish(
                "extension.pair.requested",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "pairId": started.pair_id,
                    "extensionId": started.extension_id,
                    "expiresAt": started.expires_at,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "pairId": started.pair_id,
                    "pollSecret": started.poll_secret,
                    "extensionId": started.extension_id,
                    "controlPort": control_port,
                    "loginUri": started.login_uri,
                    "createdAt": started.created_at,
                    "expiresAt": started.expires_at,
                }),
                cors,
            )
        }
        Err(detail) => error_response(
            StatusCode::TOO_MANY_REQUESTS,
            &ApiError::new("rate_limited").with_detail(detail),
            cors,
        ),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PollExtensionPairPayload {
    pair_id: String,
    poll_secret: String,
}

fn poll_extension_pair_handler(
    rt: &Arc<DaemonRuntime>,
    headers: &http::HeaderMap,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(origin) = headers
        .get(http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| is_extension_origin(o))
    else {
        return error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST)
                .with_detail("extension pairing requires valid browser extension origin"),
            cors,
        );
    };
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: PollExtensionPairPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid pair poll payload: {err}"), cors),
    };
    let now_ms = crate::events::now_unix_ms();
    match rt.extension_pairing.poll(
        payload.pair_id.trim(),
        payload.poll_secret.trim(),
        origin,
        now_ms,
    ) {
        crate::extension_pairing::PollPairResult::Pending { expires_at } => json_response(
            StatusCode::OK,
            json!({
                "status": "pending",
                "expiresAt": expires_at,
            }),
            cors,
        ),
        crate::extension_pairing::PollPairResult::Approved => {
            let (token, approval_token) = rt.extension_pairing.issue_scoped_credentials(origin, now_ms);
            json_response(
                StatusCode::OK,
                json!({
                    "status": "approved",
                    "token": token,
                    "approvalToken": approval_token,
                    "controlPort": rt.control_port.load(Ordering::SeqCst),
                }),
                cors,
            )
        }
        crate::extension_pairing::PollPairResult::Rejected => json_response(
            StatusCode::OK,
            json!({ "status": "rejected" }),
            cors,
        ),
        crate::extension_pairing::PollPairResult::Expired => json_response(
            StatusCode::OK,
            json!({ "status": "expired" }),
            cors,
        ),
        crate::extension_pairing::PollPairResult::NotFound => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found("pairing session not found"),
            cors,
        ),
    }
}

fn list_extension_pair_pending_handler(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let sessions = rt
        .extension_pairing
        .list_pending(crate::events::now_unix_ms());
    json_response(StatusCode::OK, json!({ "sessions": sessions }), cors)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecideExtensionPairPayload {
    pair_id: String,
}

fn decide_extension_pair_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    approve: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let payload: DecideExtensionPairPayload = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(err) => return bad_request(&format!("invalid pair decision payload: {err}"), cors),
    };
    let pair_id = payload.pair_id.trim();
    if pair_id.is_empty() {
        return bad_request("pairId cannot be empty", cors);
    }
    let now_ms = crate::events::now_unix_ms();
    let result = if approve {
        rt.extension_pairing.approve(pair_id, now_ms)
    } else {
        rt.extension_pairing.reject(pair_id, now_ms)
    };
    match result {
        Ok(session) => {
            rt.bus.publish(
                "extension.pair.resolved",
                qioqio_contract::RuntimeEventSource::Control,
                qioqio_contract::RuntimeEventScope::System,
                json!({
                    "pairId": session.pair_id,
                    "extensionId": session.extension_id,
                    "status": session.status,
                }),
            );
            json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "session": session,
                }),
                cors,
            )
        }
        Err(detail) => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(detail),
            cors,
        ),
    }
}

fn list_schedules_handler(
    rt: &Arc<DaemonRuntime>,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let params = query_params(query);
    let project_id = param_str(&params, "projectId");
    let thread_id = param_str(&params, "threadId");
    let snap = rt
        .schedules
        .snapshot(project_id.as_deref(), thread_id.as_deref());
    json_response(
        StatusCode::OK,
        serde_json::to_value(snap).unwrap_or_default(),
        cors,
    )
}

fn get_schedule_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    match rt.schedules.get(id) {
        Some((schedule, recent_runs)) => json_response(
            StatusCode::OK,
            json!({ "schedule": schedule, "recentRuns": recent_runs }),
            cors,
        ),
        None => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found("schedule not found"),
            cors,
        ),
    }
}

fn create_schedule_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: qioqio_contract::CreateScheduleRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid schedule payload: {err}"), cors),
    };
    let now_ms = crate::schedules::now_unix_i64();
    match rt.schedules.create(req, now_ms) {
        Ok(created) => {
            crate::schedules::publish_schedule_event(&rt.bus, "schedule.created", &created);
            json_response(
                StatusCode::CREATED,
                json!({ "schedule": created }),
                cors,
            )
        }
        Err(err) if err.starts_with("schedule storage") => schedule_storage_unavailable(&err, cors),
        Err(err) => bad_request(&err, cors),
    }
}

fn update_schedule_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: qioqio_contract::UpdateScheduleRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid schedule update payload: {err}"), cors),
    };
    let now_ms = crate::schedules::now_unix_i64();
    match rt.schedules.update(id, req, now_ms) {
        Ok(updated) => {
            crate::schedules::publish_schedule_event(&rt.bus, "schedule.updated", &updated);
            json_response(StatusCode::OK, json!({ "schedule": updated }), cors)
        }
        Err(err) if err.contains("not found") => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(err),
            cors,
        ),
        Err(err) if err.starts_with("schedule storage") => schedule_storage_unavailable(&err, cors),
        Err(err) => bad_request(&err, cors),
    }
}

fn schedule_storage_unavailable(
    detail: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        &ApiError::new("schedule_storage_unavailable").with_detail(detail),
        cors,
    )
}

fn delete_schedule_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let existed = rt.schedules.get(id).map(|(t, _)| t);
    match rt.schedules.delete(id) {
        Ok(true) => {
            if let Some(removed) = existed {
                crate::schedules::publish_schedule_event(&rt.bus, "schedule.deleted", &removed);
            }
            json_response(StatusCode::OK, json!({ "deleted": true, "id": id }), cors)
        }
        Ok(false) => error_response(StatusCode::NOT_FOUND, &ApiError::not_found("schedule not found"), cors),
        Err(err) => schedule_storage_unavailable(&err, cors),
    }
}

fn run_schedule_now_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    query: Option<&str>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let now_ms = crate::schedules::now_unix_i64();
    let Some((existing, _)) = rt.schedules.get(id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found("schedule not found"),
            cors,
        );
    };
    let params = query_params(query);
    let source = param_str(&params, "source");
    let caller_is_desktop = source
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("desktop"));
    let active_ui = rt.schedules.has_active_client_for(&existing, now_ms);

    // 外部（CLI / MCP / HTTP）在活跃 Desktop 在线时发起手动运行：入列待 Desktop 心跳认领（若 Desktop 掉线则由 daemon 接管）。
    if !caller_is_desktop && active_ui {
        return match rt.schedules.enqueue_manual_run(id, now_ms) {
            Ok(queued) => {
                crate::schedules::publish_schedule_event(&rt.bus, "schedule.triggered", &queued);
                json_response(
                    StatusCode::ACCEPTED,
                    json!({
                        "schedule": queued,
                        "dispatchedBy": "desktop_queued",
                    }),
                    cors,
                )
            }
            Err(err) if err.contains("already running") => error_response(
                StatusCode::CONFLICT,
                &ApiError::new("schedule_already_running").with_detail(err),
                cors,
            ),
            Err(err) if err.starts_with("schedule storage") => schedule_storage_unavailable(&err, cors),
            Err(err) => bad_request(&err, cors),
        };
    }

    let executor = if caller_is_desktop {
        "desktop"
    } else {
        "qioqiod"
    };
    match rt.schedules.claim_manual_run(id, now_ms, executor) {
        Ok((claimed, record)) => {
            crate::schedules::publish_schedule_event(&rt.bus, "schedule.triggered", &claimed);
            if !caller_is_desktop {
                crate::schedules::spawn_headless_schedule_execution(
                    Arc::clone(rt),
                    claimed.clone(),
                );
            }
            json_response(
                StatusCode::ACCEPTED,
                json!({
                    "schedule": claimed,
                    "run": record,
                    "dispatchedBy": executor,
                }),
                cors,
            )
        }
        Err(err) if err.contains("already running") => error_response(
            StatusCode::CONFLICT,
            &ApiError::new("schedule_already_running").with_detail(err),
            cors,
        ),
        Err(err) if err.starts_with("schedule storage") => schedule_storage_unavailable(&err, cors),
        Err(err) => bad_request(&err, cors),
    }
}

fn report_schedule_run_handler(
    rt: &Arc<DaemonRuntime>,
    id: &str,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: qioqio_contract::ReportScheduleRunRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid schedule report payload: {err}"), cors),
    };
    let executor_label = req
        .executor
        .clone()
        .unwrap_or_else(|| "desktop".to_owned());
    let summary_copy = req.summary.clone();
    let error_copy = req.error.clone();
    let is_terminal = matches!(
        req.status,
        qioqio_contract::ScheduleRunStatus::Succeeded | qioqio_contract::ScheduleRunStatus::Failed
    );
    let now_ms = crate::schedules::now_unix_i64();
    match rt.schedules.report_run(id, req, now_ms) {
        Ok(updated) => {
            crate::schedules::publish_schedule_event(&rt.bus, "schedule.completed", &updated);
            if is_terminal {
                let port = rt.control_port.load(std::sync::atomic::Ordering::Relaxed);
                crate::schedules::dispatch_schedule_webhook_with_port(
                    &updated,
                    &executor_label,
                    summary_copy.as_deref(),
                    error_copy.as_deref(),
                    (port > 0).then_some(port),
                );
            }
            json_response(StatusCode::OK, json!({ "schedule": updated }), cors)
        }
        Err(err) if err.contains("not found") => error_response(
            StatusCode::NOT_FOUND,
            &ApiError::not_found(err),
            cors,
        ),
        Err(err) if err.starts_with("schedule storage") => schedule_storage_unavailable(&err, cors),
        Err(err) => bad_request(&err, cors),
    }
}

fn claim_client_schedules_handler(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
    let req: qioqio_contract::ClientLeaseRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(err) => return bad_request(&format!("invalid client-lease payload: {err}"), cors),
    };
    let now_ms = crate::schedules::now_unix_i64();
    let resp = rt.schedules.heartbeat_and_claim_for_client(req, now_ms);
    for claimed in &resp.claimed {
        crate::schedules::publish_schedule_event(&rt.bus, "schedule.triggered", claimed);
    }
    json_response(
        StatusCode::OK,
        serde_json::to_value(resp).unwrap_or_default(),
        cors,
    )
}

#[cfg(test)]
mod host_header_tests {
    use super::*;

    fn matches(raw: Option<&[u8]>, expected_port: u16) -> bool {
        let header = raw.map(|bytes| http::HeaderValue::from_bytes(bytes).unwrap());
        host_header_matches(header.as_ref(), expected_port)
    }

    #[test]
    fn missing_host_is_rejected() {
        // Host 头完全缺失（hyper 解析层不拦，会打到 handle_request）。
        assert!(!host_header_matches(None, 18_082));
    }

    #[test]
    fn non_utf8_host_is_rejected() {
        // 非 UTF-8 字节：to_str 失败也必须拒绝（原实现此处 fail-open）。
        assert!(!matches(Some(b"127.0.0.1:18082\xff"), 18_082));
    }

    #[test]
    fn host_without_port_is_rejected() {
        // 无端口（隐含 80；control 端口合法下界 1024）永不合法。
        assert!(!matches(Some(b"127.0.0.1"), 18_082));
        assert!(!matches(Some(b"localhost"), 18_082));
    }

    #[test]
    fn wrong_port_is_rejected() {
        assert!(!matches(Some(b"127.0.0.1:18081"), 18_082));
        assert!(!matches(Some(b"127.0.0.1:1"), 18_082));
        // 非法端口形状（溢出/空）同样拒绝。
        assert!(!matches(Some(b"127.0.0.1:99999"), 18_082));
        assert!(!matches(Some(b"127.0.0.1:"), 18_082));
    }

    #[test]
    fn wrong_host_is_rejected() {
        // 端口对但主机不对（DNS rebinding / 任意进程打点）。
        assert!(!matches(Some(b"evil.example:18082"), 18_082));
        assert!(!matches(Some(b"127.0.0.2:18082"), 18_082));
        // IPv6 字面量维持现状：不匹配（不扩大放行面）。
        assert!(!matches(Some(b"[::1]:18082"), 18_082));
        // 大小写敏感维持现状：Loopback 不匹配。
        assert!(!matches(Some(b"Localhost:18082"), 18_082));
    }

    #[test]
    fn loopback_host_with_matching_port_passes() {
        assert!(matches(Some(b"127.0.0.1:18082"), 18_082));
        assert!(matches(Some(b"localhost:18082"), 18_082));
    }
}
