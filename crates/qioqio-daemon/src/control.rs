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
//! backend 全链；生产 backend=None 仍 501）。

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
    LegacyHealthStatus, PortConflict, PortViolation, PortsConfig, RequestStatus, RequestsPage,
    RuntimePhase, RuntimeStatus, SettingsPatch, ShutdownResponse, ShutdownStatus,
    SystemProxyHealth, TakeoverResult, True, UpstreamHealth, UpstreamSpec, UsageBucket,
    UsageGroupBy, UsageReport, WatchdogHealth, codes,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use qioqio_platform::{
    PlatformError, assert_no_pac_conflict, select_takeover_services, validate_takeover_request,
};

use crate::events::StoredEvent;
use crate::health::HealthSnapshot;
use crate::requests::UsageBucketAcc;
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
/// docs/implementation/KNOWN-LIMITATIONS.md「Stage 9.3 daemon」小节。
/// 注意 `POST /api/takeover` 不在此表：正式链已接线（control.rs
/// `takeover_apply`），仅 backend 未接线时在入口返回 501）。
fn known_unimplemented(method: &Method, path: &str) -> Option<&'static str> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (_, rest) = segments.split_first()?;
    match (method, rest) {
        (&Method::PATCH, ["ingress", _mode]) => {
            Some("ingress enable/disable requires the system proxy transaction (stage-5)")
        }
        (&Method::POST, ["proxy", "restore" | "retake"])
        | (&Method::POST, ["proxy", "conflict", "resolve"]) => {
            Some("system proxy takeover/restore requires the platform transaction (stage-5)")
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
        (&Method::GET, ["proxy", "current"]) => proxy_current(rt, cors),
        (&Method::GET, ["proxy", "backup"]) => proxy_backup(rt, cors),
        (&Method::POST, ["takeover"]) => takeover(rt, body, cors).await,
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
    let Some(backend) = rt.proxy.backend() else {
        return not_implemented(
            "system proxy backend is not wired in this daemon stage",
            cors,
        );
    };
    if dry_run == Some(true) {
        return takeover_dry_run(rt, Arc::clone(backend), socks_taken_over, cors).await;
    }
    takeover_apply(rt, Arc::clone(backend), socks_taken_over, cors).await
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
    let upstream = rt.config.read().await.ports.upstream.clone();
    let journal_path = rt.proxy.journal_path().to_owned();
    let state_file = rt.paths.daemon_state_file().display().to_string();
    let frontend_port = resolved.frontend;
    let ctx = rt.system_proxy_context.clone();
    let chain = tokio::task::spawn_blocking(move || {
        run_takeover_chain(
            backend,
            journal_path,
            ctx,
            frontend_port,
            upstream,
            state_file,
        )
    })
    .await;
    match chain {
        Ok(Ok((transaction, services))) => {
            if let Some(dropped) = rt.proxy_transaction.store(transaction) {
                // 理论不可达（幂等守卫先行 + journal flock 互斥）；诚实记
                // 警告——丢槽会让文件锁随事务释放，绝不能谎称槽已持有。
                rt.logger.warn(
                    "takeover_slot_store_conflict",
                    json!({"phase": dropped.phase().as_str()}),
                );
            }
            {
                let mut health = rt
                    .health
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                health.phase = RuntimePhase::Active;
                health.system_proxy_state = Some(HealthState::Ok);
                health.system_proxy_services = services.clone();
            }
            rt.publish_health_event("active");
            // metadata-only：服务计数与端口，不含代理配置内容。
            rt.logger.info(
                "takeover_applied",
                json!({"services": services.len(), "frontend": frontend_port}),
            );
            rt.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Ok,
                qioqio_contract::DiagnosticKind::Repair,
                "system proxy taken over",
                Some(format!(
                    "services={} frontend={frontend_port}",
                    services.len()
                )),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            applied_takeover_response(services, cors)
        }
        Ok(Err(failure)) => {
            if failure.began {
                takeover_apply_runtime_failure(rt, &failure.error);
            } else {
                rt.logger.warn(
                    "takeover_rejected",
                    json!({"error": failure.error.to_string()}),
                );
            }
            takeover_chain_error_response(&failure.error, cors)
        }
        Err(join_error) => {
            // 链任务 panic：journal 状态未知 → 运行态按 failed 处理（诚实）。
            takeover_apply_runtime_failure(
                rt,
                &qioqio_platform::PlatformError::Journal(format!(
                    "takeover task failed: {join_error}"
                )),
            );
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &ApiError::new(codes::INTERNAL)
                    .with_detail(format!("takeover task failed: {join_error}")),
                cors,
            )
        }
    }
}

/// 链失败后的运行态收账（只读盘上 journal，短临界区）：phase=failed 且
/// 回滚完整 → services_only；其余非终态（prepared 残留 / 回滚不完整）→
/// failed + Error 诊断，journal 留给 ④ 启动恢复。
fn takeover_apply_runtime_failure(rt: &Arc<DaemonRuntime>, error: &PlatformError) {
    let journal_payload = rt.proxy.journal_payload().ok().flatten();
    let phase = match journal_payload {
        Some(payload)
            if payload.phase == "failed"
                && payload
                    .rollback
                    .as_ref()
                    .is_some_and(|report| report.complete) =>
        {
            RuntimePhase::ServicesOnly
        }
        _ => RuntimePhase::Failed,
    };
    {
        let mut health = rt
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        health.phase = phase;
        health.system_proxy_state = None;
        health.system_proxy_services = Vec::new();
    }
    rt.publish_health_event(match phase {
        RuntimePhase::Failed => "failed",
        _ => "services_only",
    });
    rt.diagnostics.push(
        qioqio_contract::DiagnosticLevel::Error,
        qioqio_contract::DiagnosticKind::Incident,
        "system proxy takeover failed",
        Some(error.to_string()),
        Some(qioqio_contract::DiagnosticComponent::SystemProxy),
    );
    rt.logger
        .error("takeover_apply_failed", json!({"error": error.to_string()}));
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

/// 正式链的失败载体：`began` 标记失败发生在 journal `prepared` 落盘之后
/// （盘上可能有非终态 journal，运行态需收账）；预检/打开期的失败不碰盘。
struct ChainFailure {
    error: PlatformError,
    began: bool,
}

/// `spawn_blocking` 内执行 open → begin → apply → activate（阻塞慢路径；
/// 真实 backend 单服务写是子进程调用，绝不放进 async 上下文）。
fn run_takeover_chain(
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    journal_path: std::path::PathBuf,
    ctx: qioqio_platform::SystemContext,
    frontend_port: u16,
    upstream: String,
    state_file: String,
) -> Result<(qioqio_platform::SystemProxyTransaction, Vec<String>), ChainFailure> {
    // 预检（只读；begin 内用同一对函数再校验一次——同一快照语义）。
    let snapshot = backend.read_snapshot().map_err(|error| ChainFailure {
        error,
        began: false,
    })?;
    let selected = select_takeover_services(&snapshot);
    validate_takeover_request(qioqio_contract::ports::BIND_HOST, false, None, &selected).map_err(
        |error| ChainFailure {
            error,
            began: false,
        },
    )?;
    assert_no_pac_conflict(&snapshot, &selected).map_err(|error| ChainFailure {
        error,
        began: false,
    })?;
    let mut transaction =
        qioqio_platform::SystemProxyTransaction::open(journal_path, Arc::clone(&backend), ctx)
            .map_err(|error| ChainFailure {
                error,
                began: false,
            })?;
    transaction
        .begin(qioqio_platform::BeginPlan {
            expected: qioqio_platform::ExpectedProxy {
                host: qioqio_contract::ports::BIND_HOST.to_string(),
                http_port: frontend_port,
                socks_port: None,
            },
            selected_services: selected,
            upstream,
            socks_taken_over: false,
            state_file: Some(state_file),
            children: std::collections::BTreeMap::new(),
        })
        .map_err(|error| ChainFailure {
            // begin 的失败都发生在 journal 写入前（纯校验/读快照）；journal
            // 写入失败属极罕见路径，④ 启动恢复兜底。
            error,
            began: false,
        })?;
    let applied = transaction
        .apply()
        .map_err(|error| ChainFailure { error, began: true })?;
    // startup probe：系统代理已指向本 daemon frontend，确认监听真的活着。
    let startup_probe = move || -> std::result::Result<(), String> {
        std::net::TcpStream::connect(std::net::SocketAddr::from(([127, 0, 0, 1], frontend_port)))
            .map(|_| ())
            .map_err(|error| format!("tcp connect 127.0.0.1:{frontend_port} failed: {error}"))
    };
    transaction
        .activate(Some(&startup_probe))
        .map_err(|error| ChainFailure { error, began: true })?;
    Ok((transaction, applied.applied_services))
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
    let conflicts = takeover_conflicts(&resolved, &ports, socks_taken_over);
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
    resolved: &ResolvedPorts,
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
        // 接管状态读 HealthSnapshot（t-takeover-apply；接管成功 → ok + 已
        // 接管服务；未接管 → disabled）。
        system_proxy: SystemProxyHealth {
            state: snapshot.system_proxy_state.unwrap_or(HealthState::Disabled),
            services: snapshot.system_proxy_services.clone(),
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
