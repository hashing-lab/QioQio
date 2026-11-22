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
//! JSON 信封（不伪装成功）；未知路径 404 `not_found`。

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
    ApiError, ConfigPatch, DiagnosticLevel, DiagnosticsCheckRequest, DiagnosticsCheckResponse,
    DiagnosticsCheckResult, DryRunInput, HealthState, HealthSummary, InternetHealth, LegacyHealth,
    LegacyHealthStatus, PortViolation, PortsConfig, RequestStatus, RequestsPage, RuntimePhase,
    RuntimeStatus, SettingsPatch, ShutdownResponse, ShutdownStatus, SystemProxyHealth,
    UpstreamHealth, UpstreamSpec, UsageBucket, UsageGroupBy, UsageReport, WatchdogHealth, codes,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::events::StoredEvent;
use crate::health::HealthSnapshot;
use crate::requests::UsageBucketAcc;
use crate::sse::{SseBody, frame, heartbeat};
use crate::supervisor::DaemonRuntime;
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

/// 请求处理主入口。
async fn handle_request(rt: Arc<DaemonRuntime>, req: Request<Incoming>) -> Response<BoxBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let headers = req.headers().clone();

    // 1. Host 校验（跨站 DNS rebinding / 任意进程打点防护）。
    if let Some(reject) = host_check(&rt, headers.get(http::header::HOST)) {
        return reject;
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

    // 3. 认证（GET /api/health 匿名）+ 限流（独立桶）。
    let anonymous = path == "/api/health" && method == Method::GET;
    if !anonymous {
        let provided = headers
            .get(http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(bearer_token);
        let ok = provided.is_some_and(|token| constant_time_eq(token, &rt.token));
        if !ok {
            rt.logger.warn(
                "auth_rejected",
                json!({"path": path, "has_token": provided.is_some()}),
            );
            return error_response(
                StatusCode::UNAUTHORIZED,
                &ApiError::new(codes::UNAUTHORIZED).with_detail("missing or invalid bearer token"),
                cors_of(origin_allowed, origin.as_deref()),
            );
        }
    }
    if !rt.rate_limiter.allow(anonymous) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            &ApiError::new("rate_limited").with_detail("too many requests"),
            cors_of(origin_allowed, origin.as_deref()),
        );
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
        if chunked {
            return error_response(
                StatusCode::BAD_REQUEST,
                &ApiError::new(codes::BAD_REQUEST)
                    .with_detail("chunked request body is not accepted"),
                cors_of(origin_allowed, origin.as_deref()),
            );
        }
        let limit = usize::try_from(MAX_BODY_BYTES).unwrap_or(usize::MAX);
        let limited = Limited::new(req.into_body(), limit);
        let collected = match limited.collect().await {
            Ok(collected) => collected,
            Err(_) => {
                return error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &ApiError::new(codes::BAD_REQUEST)
                        .with_detail("request body exceeds 1 MiB limit"),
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
    )
    .await
}

fn origin_allowed(origin: &str) -> bool {
    origin == "tauri://localhost"
        || origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("http://localhost:")
        || origin.starts_with("http://[::1]:")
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

fn host_check(
    rt: &Arc<DaemonRuntime>,
    host: Option<&http::HeaderValue>,
) -> Option<Response<BoxBody>> {
    let host = host.and_then(|value| value.to_str().ok())?;
    let (host_part, port_part) = host.rsplit_once(':')?;
    let expected = rt.control_port.load(Ordering::SeqCst);
    let ok = matches!(host_part, "127.0.0.1" | "localhost")
        && port_part.parse::<u16>().is_ok_and(|port| port == expected);
    if ok {
        None
    } else {
        Some(error_response(
            StatusCode::FORBIDDEN,
            &ApiError::new(codes::BAD_REQUEST)
                .with_detail("host header must match the loopback control port"),
            None,
        ))
    }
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
/// docs/implementation/KNOWN-LIMITATIONS.md「Stage 9.3 daemon」小节）。
fn known_unimplemented(method: &Method, path: &str) -> Option<&'static str> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (_, rest) = segments.split_first()?;
    match (method, rest) {
        (&Method::PATCH, ["ingress", _mode]) => {
            Some("ingress enable/disable requires the system proxy transaction (stage-5)")
        }
        (&Method::POST, ["takeover"]) => Some("system proxy takeover is implemented in stage-5"),
        (&Method::POST, ["proxy", "restore" | "retake"])
        | (&Method::POST, ["proxy", "conflict", "resolve"])
        | (&Method::GET, ["proxy", "current" | "backup"]) => {
            Some("system proxy endpoints require the platform transaction (stage-5)")
        }
        (&Method::GET, ["discovery"]) => Some("process discovery is implemented in stage-6"),
        (&Method::GET, ["applications", _]) | (&Method::PATCH, ["applications", _]) => {
            Some("application strategy overrides require stage-6 discovery")
        }
        (&Method::GET, ["agents", "unknown"])
        | (&Method::POST, ["agents", "unknown", _, "ignore"])
        | (&Method::POST, ["agents", "unknown", _, "convert"]) => {
            Some("unknown-process triage is implemented in stage-6")
        }
        (&Method::GET, ["launch"])
        | (&Method::POST, ["launch"])
        | (&Method::GET, ["launch", _])
        | (&Method::POST, ["launch", _, "stop"]) => {
            Some("console launch sessions are implemented in stage-3")
        }
        (&Method::GET, ["endpoints"])
        | (&Method::PUT, ["endpoints"])
        | (&Method::POST, ["endpoints"])
        | (&Method::PATCH, ["endpoints", _])
        | (&Method::DELETE, ["endpoints", _]) => {
            Some("endpoint registry CRUD is planned for the registry wiring stage")
        }
        (&Method::GET, ["bypass"])
        | (&Method::PUT, ["bypass"])
        | (&Method::POST, ["bypass"])
        | (&Method::PATCH, ["bypass", _])
        | (&Method::DELETE, ["bypass", _]) => {
            Some("bypass CRUD is planned with the policy registry wiring")
        }
        (&Method::GET, ["rules"])
        | (&Method::POST, ["rules"])
        | (&Method::PATCH, ["rules", _])
        | (&Method::DELETE, ["rules", _])
        | (&Method::POST, ["rules", "reorder"]) => {
            Some("rule CRUD is planned with the policy registry wiring")
        }
        (&Method::GET, ["models"])
        | (&Method::PUT, ["models"])
        | (&Method::GET, ["models", "catalog"])
        | (&Method::PATCH, ["models", "catalog"]) => {
            Some("model catalog CRUD is planned with the policy registry wiring")
        }
        (&Method::POST, ["providers"])
        | (&Method::PATCH, ["providers", _])
        | (&Method::DELETE, ["providers", _])
        | (&Method::PUT, ["providers", _, "key"])
        | (&Method::DELETE, ["providers", _, "key"])
        | (&Method::POST, ["providers", _, "test"]) => {
            Some("provider CRUD / key management is planned with the Keychain wiring")
        }
        (&Method::GET, ["recovery"]) => Some("recovery journal view is wired in stage-5"),
        (&Method::POST, ["onboarding", "env-check" | "backup" | "provider"])
        | (&Method::POST, ["gateway", "test-request"]) => {
            Some("onboarding helpers are implemented in stage-7/8")
        }
        _ => None,
    }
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
        (&Method::GET, ["requests", id]) => match rt.requests.get(id) {
            Some(log) => json_response(
                StatusCode::OK,
                serde_json::to_value(log).unwrap_or_default(),
                cors,
            ),
            None => not_found(cors),
        },
        (&Method::GET, ["usage"]) => usage(rt, query, cors),
        (&Method::GET, ["policy"]) => policy_snapshot(rt, cors),
        (&Method::POST, ["rules", "dry-run"]) => dry_run(rt, body, cors),
        (&Method::GET, ["providers"]) => json_response(
            StatusCode::OK,
            json!({"providers": provider_views(rt)}),
            cors,
        ),
        (&Method::GET, ["ingress"]) => json_response(
            StatusCode::OK,
            json!({"ingress": rt.settings.read().await.ingress}),
            cors,
        ),
        (method, _) => {
            if let Some(detail) = known_unimplemented(method, path) {
                not_implemented(detail, cors)
            } else {
                not_found(cors)
            }
        }
    }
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
            system_proxy: Some(HealthState::Disabled),
            upstream: Some(upstream_state),
            internet: Some(HealthState::Disabled),
            watchdog: Some(HealthState::Disabled),
            phase: Some(snapshot.phase),
        },
        contract_version: qioqio_contract::CONTRACT_VERSION,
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
    RuntimeStatus {
        contract_version: qioqio_contract::CONTRACT_VERSION,
        gateway: snapshot.component(snapshot.gateway, ports.gateway, pid),
        frontend: snapshot.component(snapshot.frontend, frontend_port, pid),
        socks: snapshot.component(Some(HealthState::Disabled), ports.socks, None),
        mitm: snapshot.component(snapshot.mitm, mitm_port, pid),
        system_proxy: SystemProxyHealth {
            state: HealthState::Disabled,
            services: Vec::new(),
            external_change: None,
        },
        upstream: UpstreamHealth {
            state: upstream,
            url: explicit_upstream_display(ports),
        },
        internet: InternetHealth {
            state: HealthState::Disabled,
        },
        watchdog: WatchdogHealth {
            state: HealthState::Disabled,
            pid: None,
        },
        phase: snapshot.phase,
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
    let settings = rt.settings.read().await;
    let config = rt.config.read().await;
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
    let patch: ConfigPatch = match serde_json::from_value(body) {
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
    let mut config = rt.config.write().await;
    let mut ports_changed = false;
    if let Some(ports) = &patch.ports
        && *ports != config.ports
    {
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

/// `PATCH /api/settings`。
async fn patch_settings(
    rt: &Arc<DaemonRuntime>,
    body: Option<Value>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let Some(body) = body else {
        return bad_request("missing JSON body", cors);
    };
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
    let mut settings = rt.settings.write().await;
    settings.apply_patch(&patch);
    if let Err(err) = settings.save(&rt.paths.settings_file()) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &ApiError::new(codes::INTERNAL).with_detail(err.to_string()),
            cors,
        );
    }
    drop(settings);
    let mut restart_required = false;
    if patch.ports.is_some() || patch.launch_at_login.is_some() {
        let mut config = rt.config.write().await;
        if let Some(ports) = &patch.ports
            && *ports != config.ports
        {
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
    rt.logger.info(
        "settings_patched",
        json!({"restartRequired": restart_required}),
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
            "system_proxy" => DiagnosticsCheckResult {
                id: id.clone(),
                ok: false,
                level: DiagnosticLevel::Warn,
                title: "system proxy takeover not implemented in this stage".to_string(),
                detail: Some("stage-5 wires the journal transaction".to_string()),
            },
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
            title: "upstream=auto resolved to direct (system proxy read unavailable in this stage)"
                .to_string(),
            detail: None,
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
    let limit = params
        .iter()
        .find(|(key, _)| key == "limit")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(50);
    let since_id = param_str(&params, "sinceId");
    let agent_id = param_str(&params, "agentId");
    let endpoint_id = param_str(&params, "endpointId");
    let status = param_str(&params, "status")
        .and_then(|raw| serde_json::from_value::<RequestStatus>(Value::String(raw)).ok());
    let modified_only = params
        .iter()
        .find(|(key, _)| key == "modifiedOnly")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(false);
    let q = param_str(&params, "q");
    let (logs, next_since_id) = rt.requests.query(
        limit,
        since_id.as_deref(),
        agent_id.as_deref(),
        endpoint_id.as_deref(),
        status,
        modified_only,
        q.as_deref(),
    );
    let page = RequestsPage {
        requests: logs,
        next_since_id,
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(page).unwrap_or_default(),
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
    let buckets: Vec<UsageBucket> = rt
        .requests
        .usage(from, to, group_by)
        .into_iter()
        .map(bucket_to_contract)
        .collect();
    let report = UsageReport { buckets };
    json_response(
        StatusCode::OK,
        serde_json::to_value(report).unwrap_or_default(),
        cors,
    )
}

fn bucket_to_contract(bucket: UsageBucketAcc) -> UsageBucket {
    UsageBucket {
        key: bucket.key,
        tokens_in: bucket.tokens_in,
        tokens_out: bucket.tokens_out,
        cached: bucket.cached,
        requests: bucket.requests,
        errors: bucket.errors,
        // 无可靠价格数据 → costEstimate 如实缺席（诚实性：不编造 cost）。
        cost_estimate: None,
    }
}

/// `GET /api/policy`：evaluator 输入快照（一致性/调试用）。
fn policy_snapshot(
    rt: &Arc<DaemonRuntime>,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<BoxBody> {
    let sources = &rt.sources;
    let rules_doc = sources.rules.to_document();
    let endpoints: Vec<Value> = sources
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
        "bypass": serde_json::to_value(sources.bypass.bypass_snapshot()).unwrap_or_default(),
        "models": "(model selection snapshot omitted: stored in the LLM gateway)"
    });
    json_response(StatusCode::OK, snapshot, cors)
}

/// `POST /api/rules/dry-run`（唯一 PolicyEvaluator；无副作用）。
fn dry_run(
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
    let evaluator = qioqio_policy::PolicyEvaluator::new(
        &rt.sources.bypass,
        &rt.sources.rules,
        Some(&rt.providers),
    );
    let response = evaluator.dry_run(&rt.sources.endpoints, &input, "", false);
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or_default(),
        cors,
    )
}

/// `GET /api/providers`（无 key：只有 keyStored 布尔）。
fn provider_views(rt: &Arc<DaemonRuntime>) -> Vec<Value> {
    rt.providers
        .list()
        .iter()
        .map(|provider| {
            serde_json::to_value(rt.providers.to_contract(provider)).unwrap_or_default()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 查询参数小工具
// ---------------------------------------------------------------------------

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
