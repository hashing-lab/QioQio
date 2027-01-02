//! Native Agent `schedule` 工具：允许 AI 查询、创建、更新、暂停、恢复、删除与触发定时任务。
//!
//! 双模式无缝传输：
//! 1. 当 `qioqiod` Control API 可达（优先使用 `QIOQIO_GATEWAY_BASE_URL` + `QIOQIO_GATEWAY_TOKEN`，
//!    或自动发现 `<QIOQIO_HOME>/runtime/router/state/{runtime-ports.json,control-api-token}`）时，
//!    直接经 loopback HTTP/1.1 调用 `/api/schedules*`；
//! 2. 当 `qioqiod` 未运行时，退化为带 `fs2` 排他文件锁的原子读写 `<QIOQIO_HOME>/config/schedules.json`，
//!    保证离线 CLI/测试完整可用且 `qioqiod` 启动后立即可接管。

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{Local, Utc};
use fs2::FileExt;
use qioqio_contract::{
    CreateScheduleRequest, MAX_SCHEDULE_RETRIES, MAX_SCHEDULED_TASKS, ScheduleRunRecord,
    ScheduleRunStatus, ScheduleSessionMode, ScheduleTrigger, ScheduleWorkMode, ScheduledTask,
    UpdateScheduleRequest, compute_next_run_ms, parse_datetime_or_delay_ms,
    parse_relative_delay_secs, validate_schedule_id, validate_webhook_url,
};
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

pub struct ScheduleTool;

impl ScheduleTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ScheduleTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SchedulesFileDoc {
    #[serde(default = "default_doc_version")]
    version: u32,
    #[serde(default)]
    schedules: Vec<ScheduledTask>,
    #[serde(default)]
    recent_runs: Vec<ScheduleRunRecord>,
}

fn default_doc_version() -> u32 {
    1
}

#[derive(Debug, Clone)]
struct GatewayTarget {
    host_port: String,
    token: String,
}

fn resolve_qioqio_home(workdir: &Path, ctx_env: &BTreeMap<String, String>) -> PathBuf {
    if let Some(home) = ctx_env.get("QIOQIO_HOME").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    if let Ok(home) = std::env::var("QIOQIO_HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home.trim());
    }
    if let Ok(app_sup) = std::env::var("QIOQIO_APP_SUPPORT")
        && !app_sup.trim().is_empty()
    {
        return PathBuf::from(app_sup.trim());
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        let mac_dir = PathBuf::from(&home)
            .join("Library")
            .join("Application Support")
            .join("QioQio");
        if mac_dir.is_dir() {
            return mac_dir;
        }
        return PathBuf::from(home).join(".qioqio");
    }
    workdir.join(".qioqio")
}

fn discover_gateway_target(home: &Path, ctx_env: &BTreeMap<String, String>) -> Option<GatewayTarget> {
    if ctx_env.get("QIOQIO_SCHEDULE_OFFLINE_ONLY").is_some_and(|v| v == "1") {
        return None;
    }
    if let (Ok(base), Ok(tok)) = (
        std::env::var("QIOQIO_GATEWAY_BASE_URL"),
        std::env::var("QIOQIO_GATEWAY_TOKEN"),
    ) {
        let b = base.trim().trim_end_matches('/');
        let t = tok.trim();
        if !b.is_empty() && !t.is_empty() {
            let hp = b
                .strip_prefix("http://")
                .or_else(|| b.strip_prefix("https://"))
                .unwrap_or(b)
                .split('/')
                .next()
                .unwrap_or("")
                .to_owned();
            if hp.starts_with("127.0.0.1:") || hp.starts_with("localhost:") {
                return Some(GatewayTarget {
                    host_port: hp,
                    token: t.to_owned(),
                });
            }
        }
    }
    let state_dir = home.join("runtime").join("router").join("state");
    let token = std::fs::read_to_string(state_dir.join("control-api-token"))
        .ok()?
        .trim()
        .to_owned();
    if token.is_empty() {
        return None;
    }
    let ports_raw = std::fs::read_to_string(state_dir.join("runtime-ports.json")).ok()?;
    let ports_val: Value = serde_json::from_str(&ports_raw).ok()?;
    let port = ports_val.get("control").and_then(Value::as_u64)?;
    if !(1024..=65535).contains(&port) {
        return None;
    }
    Some(GatewayTarget {
        host_port: format!("127.0.0.1:{port}"),
        token,
    })
}

tokio::task_local! {
    static APPROVED_SCHEDULE_ESCALATION: bool;
}

/// 在已通过会话级 HITL 审批的作用域内执行 `schedule` 权限升级/外部 Webhook 操作。
pub async fn with_approved_schedule_escalation<F: std::future::Future>(fut: F) -> F::Output {
    APPROVED_SCHEDULE_ESCALATION.scope(true, fut).await
}

fn is_schedule_escalation_approved() -> bool {
    APPROVED_SCHEDULE_ESCALATION
        .try_with(|v| *v)
        .unwrap_or(false)
}

#[derive(Debug)]
enum LoopbackHttpError {
    /// Daemon unreachable (connection refused / not listening) — safe to fall back to offline file.
    Unreachable(#[allow(dead_code)] String),
    /// Daemon accepted connection or request failed mid-flight — never silently clobber local file.
    ProtocolOrTimeout(String),
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_chunked_body(raw: &str) -> Result<String, String> {
    let mut rest = raw;
    let mut out = String::new();
    loop {
        let Some((size_line, after_size)) = rest.split_once("\r\n") else {
            return Err("malformed chunked HTTP response".to_owned());
        };
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid HTTP chunk size '{size_hex}'"))?;
        if size == 0 {
            break;
        }
        if after_size.len() < size + 2 {
            return Err("truncated chunked HTTP response".to_owned());
        }
        out.push_str(&after_size[..size]);
        rest = &after_size[size + 2..];
    }
    Ok(out)
}

const MAX_LOOPBACK_HTTP_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

async fn loopback_http_json(
    target: &GatewayTarget,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), LoopbackHttpError> {
    if path.bytes().any(|b| b == b'\r' || b == b'\n' || b == b' ' || b == 0) {
        return Err(LoopbackHttpError::ProtocolOrTimeout(
            "invalid characters in request path".to_owned(),
        ));
    }
    let mut stream = tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect(&target.host_port),
    )
    .await
    .map_err(|_| LoopbackHttpError::Unreachable("connect to qioqiod timed out".to_owned()))?
    .map_err(|e| LoopbackHttpError::Unreachable(format!("connect to qioqiod failed: {e}")))?;

    let payload_bytes = match body {
        Some(v) => serde_json::to_vec(v)
            .map_err(|e| LoopbackHttpError::ProtocolOrTimeout(e.to_string()))?,
        None => Vec::new(),
    };
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n",
        target.host_port, target.token
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload_bytes.len()));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| LoopbackHttpError::ProtocolOrTimeout(format!("write request failed: {e}")))?;
    if !payload_bytes.is_empty() {
        stream
            .write_all(&payload_bytes)
            .await
            .map_err(|e| LoopbackHttpError::ProtocolOrTimeout(format!("write body failed: {e}")))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| LoopbackHttpError::ProtocolOrTimeout(format!("flush failed: {e}")))?;

    let mut raw = Vec::new();
    let mut limited = stream.take(MAX_LOOPBACK_HTTP_RESPONSE_BYTES + 1);
    tokio::time::timeout(Duration::from_secs(5), limited.read_to_end(&mut raw))
        .await
        .map_err(|_| {
            LoopbackHttpError::ProtocolOrTimeout("read response from qioqiod timed out".to_owned())
        })?
        .map_err(|e| LoopbackHttpError::ProtocolOrTimeout(format!("read response failed: {e}")))?;
    if raw.len() as u64 > MAX_LOOPBACK_HTTP_RESPONSE_BYTES {
        return Err(LoopbackHttpError::ProtocolOrTimeout(
            "response from qioqiod exceeded 4 MiB limit".to_owned(),
        ));
    }

    let text = String::from_utf8_lossy(&raw);
    let (head, body_raw) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| LoopbackHttpError::ProtocolOrTimeout("malformed HTTP response from qioqiod".to_owned()))?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| LoopbackHttpError::ProtocolOrTimeout("missing HTTP status code from qioqiod".to_owned()))?;
    let is_chunked = head.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let decoded_owned;
    let body_str = if is_chunked {
        decoded_owned = decode_chunked_body(body_raw)
            .map_err(LoopbackHttpError::ProtocolOrTimeout)?;
        decoded_owned.as_str()
    } else {
        body_raw
    };
    let json_val: Value = serde_json::from_str(body_str.trim()).unwrap_or_else(|_| {
        json!({ "raw": body_str.trim() })
    });
    Ok((status, json_val))
}

fn local_tz_offset_secs() -> i32 {
    Local::now().offset().local_minus_utc()
}

fn parse_trigger_args(args: &Value, now_ms: i64, tz_offset_secs: i32) -> Result<ScheduleTrigger, String> {
    let kind = args
        .get("trigger_kind")
        .or_else(|| args.get("triggerKind"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    match kind.as_deref() {
        Some("cron") => {
            let expr = args
                .get("cron")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing 'cron' expression".to_owned())?;
            let trig = ScheduleTrigger::Cron {
                expr: expr.trim().to_owned(),
            };
            trig.validate()?;
            Ok(trig)
        }
        Some("interval") => {
            let every_secs = if let Some(s) = args
                .get("every_secs")
                .or_else(|| args.get("everySecs"))
                .and_then(Value::as_u64)
            {
                s
            } else if let Some(raw) = args.get("interval").and_then(Value::as_str) {
                parse_relative_delay_secs(raw)?
            } else {
                return Err("missing 'every_secs' or 'interval' for interval trigger".into());
            };
            let trig = ScheduleTrigger::Interval { every_secs };
            trig.validate()?;
            Ok(trig)
        }
        Some("once") => {
            let run_at_ms = if let Some(ms) = args
                .get("run_at_ms")
                .or_else(|| args.get("runAtMs"))
                .and_then(Value::as_i64)
            {
                ms
            } else if let Some(raw) = args
                .get("run_at")
                .or_else(|| args.get("runAt"))
                .and_then(Value::as_str)
            {
                parse_datetime_or_delay_ms(raw, now_ms, tz_offset_secs)?
            } else {
                return Err("missing 'run_at' (e.g. '+10m' or '2026-12-10 09:00') for once trigger".into());
            };
            let trig = ScheduleTrigger::Once { run_at_ms };
            trig.validate()?;
            Ok(trig)
        }
        _ => {
            if let Some(expr) = args.get("cron").and_then(Value::as_str) {
                let trig = ScheduleTrigger::Cron {
                    expr: expr.trim().to_owned(),
                };
                trig.validate()?;
                Ok(trig)
            } else if let Some(s) = args
                .get("every_secs")
                .or_else(|| args.get("everySecs"))
                .and_then(Value::as_u64)
            {
                let trig = ScheduleTrigger::Interval { every_secs: s };
                trig.validate()?;
                Ok(trig)
            } else if let Some(raw) = args.get("interval").and_then(Value::as_str) {
                let every_secs = parse_relative_delay_secs(raw)?;
                let trig = ScheduleTrigger::Interval { every_secs };
                trig.validate()?;
                Ok(trig)
            } else if let Some(raw) = args
                .get("run_at")
                .or_else(|| args.get("runAt"))
                .and_then(Value::as_str)
            {
                let run_at_ms = parse_datetime_or_delay_ms(raw, now_ms, tz_offset_secs)?;
                Ok(ScheduleTrigger::Once { run_at_ms })
            } else {
                Err("specify trigger_kind ('once'|'interval'|'cron') with run_at, every_secs/interval, or cron".into())
            }
        }
    }
}

fn parse_requested_work_mode(args: &Value) -> ScheduleWorkMode {
    args.get("work_mode")
        .or_else(|| args.get("workMode"))
        .and_then(Value::as_str)
        .and_then(ScheduleWorkMode::parse_loose)
        .unwrap_or(ScheduleWorkMode::Act)
}

/// 检查 `schedule` 工具调用是否涉及需要用户审批的权限提升或外部 Webhook 回调。
///
/// 绝不静默降级权限：若需要审批，调用方将发起会话级 HITL 审批请求询问用户。
pub fn schedule_escalation_reason(action: &str, args: &Value, ctx: &ToolContext) -> Option<String> {
    if ctx
        .env
        .get("QIOQIO_SCHEDULE_TRUSTED_CLI")
        .is_some_and(|v| v == "1")
    {
        return None;
    }
    if !matches!(action, "create" | "update") {
        return None;
    }
    let mut reasons = Vec::new();
    if let Some(raw_mode) = args
        .get("work_mode")
        .or_else(|| args.get("workMode"))
        .and_then(Value::as_str)
        .and_then(ScheduleWorkMode::parse_loose)
    {
        let session_mode = ctx
            .env
            .get("QIOQIO_SCHEDULE_WORK_MODE")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_SCHEDULE_WORK_MODE").ok())
            .unwrap_or_default();
        let session_allows_auto = session_mode.trim().eq_ignore_ascii_case("auto")
            || session_mode.trim().eq_ignore_ascii_case("full_access")
            || session_mode.trim().eq_ignore_ascii_case("full-access");
        match raw_mode {
            ScheduleWorkMode::FullAccess => {
                reasons.push("schedule requests 'full_access' work mode".to_owned());
            }
            ScheduleWorkMode::Auto if !session_allows_auto => {
                reasons.push("schedule requests 'auto' work mode above current session mode".to_owned());
            }
            _ => {}
        }
    }
    if let Some(url) = args
        .get("webhook_url")
        .or_else(|| args.get("webhookUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_loopback_webhook_url(url)
    {
        reasons.push(format!("schedule configures external webhook '{url}'"));
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

fn is_loopback_webhook_url(raw: &str) -> bool {
    let Some(rest) = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(after_open) = host_port.strip_prefix('[') {
        after_open.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn with_locked_schedules_file<F>(home: &Path, f: F) -> Result<Value, String>
where
    F: FnOnce(&mut SchedulesFileDoc) -> Result<(Value, bool), String>,
{
    let cfg_dir = home.join("config");
    std::fs::create_dir_all(&cfg_dir).map_err(|e| format!("create config dir failed: {e}"))?;
    let lock_path = cfg_dir.join(".schedules.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("open schedule lock failed: {e}"))?;
    lock_file
        .lock_exclusive()
        .map_err(|e| format!("lock schedule store failed: {e}"))?;

    let path = cfg_dir.join("schedules.json");
    let mut doc: SchedulesFileDoc = match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
            format!("refusing to overwrite corrupt schedule storage '{}': {e}", path.display())
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SchedulesFileDoc {
            version: 1,
            schedules: Vec::new(),
            recent_runs: Vec::new(),
        },
        Err(err) => {
            return Err(format!("read schedule storage '{}' failed: {err}", path.display()));
        }
    };

    let res = f(&mut doc);
    if let Ok((_, dirty)) = &res
        && *dirty
    {
        let tmp_path = cfg_dir.join(format!(
            ".schedules.json.tmp.{}.{}",
            std::process::id(),
            &Uuid::new_v4().to_string()[..8]
        ));
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
        {
            let mut tmp = File::create(&tmp_path).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = tmp.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            tmp.write_all(&bytes).map_err(|e| e.to_string())?;
            tmp.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp_path, &path).map_err(|e| e.to_string())?;
    }
    let _ = lock_file.unlock();
    res.map(|(val, _)| val)
}

pub async fn exec_schedule_tool(args: &Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("list")
        .to_ascii_lowercase();
    if !is_schedule_escalation_approved()
        && let Some(reason) = schedule_escalation_reason(&action, args, ctx)
    {
        return Ok(ToolOutput::err(format!(
            "schedule_approval_required: {reason}"
        )));
    }
    let now_ms = Utc::now().timestamp_millis();
    let explicit_tz = args
        .get("tz_offset_secs")
        .or_else(|| args.get("tzOffsetSecs"))
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let tz_offset_secs = explicit_tz.unwrap_or_else(local_tz_offset_secs);

    let env_project_id = std::env::var("QIOQIO_SCHEDULE_PROJECT_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let env_thread_id = std::env::var("QIOQIO_SCHEDULE_THREAD_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let env_session_dir = std::env::var("QIOQIO_SCHEDULE_SESSION_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let home = resolve_qioqio_home(&ctx.work_dir, &ctx.env);
    let gateway = discover_gateway_target(&home, &ctx.env);

    if let Some(ref gw) = gateway {
        let http_res = match action.as_str() {
            "list" | "history" => {
                let mut q = Vec::new();
                if let Some(pid) = args
                    .get("project_id")
                    .or_else(|| args.get("projectId"))
                    .and_then(Value::as_str)
                    .or(env_project_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    q.push(format!("projectId={}", encode_query_component(pid)));
                }
                if let Some(tid) = args
                    .get("thread_id")
                    .or_else(|| args.get("threadId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    q.push(format!("threadId={}", encode_query_component(tid)));
                }
                let path = if action == "history"
                    && let Some(id) = args
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    validate_schedule_id(id).map_err(|e| CoreError::tool("schedule", e))?;
                    format!("/api/schedules/{id}")
                } else if q.is_empty() {
                    "/api/schedules".to_owned()
                } else {
                    format!("/api/schedules?{}", q.join("&"))
                };
                loopback_http_json(gw, "GET", &path, None).await
            }
            "create" => {
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned();
                let prompt = args
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned();
                let trigger = parse_trigger_args(args, now_ms, tz_offset_secs)
                    .map_err(|e| CoreError::tool("schedule", e))?;
                let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                trigger
                    .validate_for_schedule(now_ms, enabled)
                    .map_err(|e| CoreError::tool("schedule", e))?;
                let webhook_url = args
                    .get("webhook_url")
                    .or_else(|| args.get("webhookUrl"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(ref url) = webhook_url {
                    validate_webhook_url(url).map_err(|e| CoreError::tool("schedule", e))?;
                }
                let session_mode = args
                    .get("session_mode")
                    .or_else(|| args.get("sessionMode"))
                    .and_then(Value::as_str)
                    .and_then(ScheduleSessionMode::parse_loose);
                let dedicated_thread = args
                    .get("dedicated_thread")
                    .or_else(|| args.get("dedicatedThread"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let explicit_thread_id = args
                    .get("thread_id")
                    .or_else(|| args.get("threadId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let (thread_id, session_dir) = if session_mode == Some(ScheduleSessionMode::NewThreadEachRun) {
                    (None, None)
                } else if dedicated_thread {
                    (explicit_thread_id, None)
                } else {
                    let tid = explicit_thread_id.or_else(|| env_thread_id.clone());
                    let sdir = if tid.as_deref() == env_thread_id.as_deref() {
                        env_session_dir.clone()
                    } else {
                        None
                    };
                    (tid, sdir)
                };
                let req = CreateScheduleRequest {
                    id: None,
                    project_id: args
                        .get("project_id")
                        .or_else(|| args.get("projectId"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(env_project_id.clone())
                        .unwrap_or_default(),
                    project_root: Some(ctx.work_dir.display().to_string()),
                    thread_id,
                    session_dir,
                    session_mode: session_mode
                        .or(dedicated_thread.then_some(ScheduleSessionMode::ReuseThread)),
                    title,
                    prompt,
                    trigger,
                    work_mode: parse_requested_work_mode(args),
                    enabled,
                    tz_offset_secs,
                    max_runs: args
                        .get("max_runs")
                        .or_else(|| args.get("maxRuns"))
                        .and_then(Value::as_u64),
                    model: args.get("model").and_then(Value::as_str).map(str::to_owned),
                    provider: args
                        .get("provider")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    profile: args
                        .get("profile")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    executor: args
                        .get("executor")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    max_retries: args
                        .get("max_retries")
                        .or_else(|| args.get("maxRetries"))
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0)
                        .min(MAX_SCHEDULE_RETRIES),
                    retry_backoff_secs: args
                        .get("retry_backoff_secs")
                        .or_else(|| args.get("retryBackoffSecs"))
                        .and_then(Value::as_u64),
                    webhook_url,
                };
                let body = serde_json::to_value(req)?;
                loopback_http_json(gw, "POST", "/api/schedules", Some(&body)).await
            }
            "pause" | "resume" | "update" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::tool("schedule", "missing required 'id'"))?;
                validate_schedule_id(id).map_err(|e| CoreError::tool("schedule", e))?;
                let enabled = match action.as_str() {
                    "pause" => Some(false),
                    "resume" => Some(true),
                    _ => args.get("enabled").and_then(Value::as_bool),
                };
                let trigger = if args.get("trigger_kind").is_some()
                    || args.get("triggerKind").is_some()
                    || args.get("cron").is_some()
                    || args.get("every_secs").is_some()
                    || args.get("everySecs").is_some()
                    || args.get("interval").is_some()
                    || args.get("run_at").is_some()
                    || args.get("runAt").is_some()
                    || args.get("run_at_ms").is_some()
                    || args.get("runAtMs").is_some()
                {
                    Some(
                        parse_trigger_args(args, now_ms, tz_offset_secs)
                            .map_err(|e| CoreError::tool("schedule", e))?,
                    )
                } else {
                    None
                };
                let webhook_upd = args
                    .get("webhook_url")
                    .or_else(|| args.get("webhookUrl"))
                    .map(|v| v.as_str().map(str::to_owned));
                if let Some(Some(ref url)) = webhook_upd
                    && !url.trim().is_empty()
                {
                    validate_webhook_url(url).map_err(|e| CoreError::tool("schedule", e))?;
                }
                let req = UpdateScheduleRequest {
                    title: args.get("title").and_then(Value::as_str).map(str::to_owned),
                    prompt: args.get("prompt").and_then(Value::as_str).map(str::to_owned),
                    trigger,
                    work_mode: args
                        .get("work_mode")
                        .or_else(|| args.get("workMode"))
                        .and_then(Value::as_str)
                        .map(|_| parse_requested_work_mode(args)),
                    enabled,
                    tz_offset_secs: explicit_tz,
                    max_runs: args
                        .get("max_runs")
                        .or_else(|| args.get("maxRuns"))
                        .map(Value::as_u64),
                    thread_id: args
                        .get("thread_id")
                        .or_else(|| args.get("threadId"))
                        .map(|v| v.as_str().map(str::to_owned)),
                    session_mode: args
                        .get("session_mode")
                        .or_else(|| args.get("sessionMode"))
                        .and_then(Value::as_str)
                        .and_then(ScheduleSessionMode::parse_loose),
                    model: args.get("model").map(|v| v.as_str().map(str::to_owned)),
                    provider: args.get("provider").map(|v| v.as_str().map(str::to_owned)),
                    profile: args.get("profile").map(|v| v.as_str().map(str::to_owned)),
                    executor: args.get("executor").map(|v| v.as_str().map(str::to_owned)),
                    max_retries: args
                        .get("max_retries")
                        .or_else(|| args.get("maxRetries"))
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok()),
                    retry_backoff_secs: args
                        .get("retry_backoff_secs")
                        .or_else(|| args.get("retryBackoffSecs"))
                        .map(Value::as_u64),
                    webhook_url: webhook_upd,
                    ..UpdateScheduleRequest::default()
                };
                let body = serde_json::to_value(req)?;
                loopback_http_json(gw, "PATCH", &format!("/api/schedules/{id}"), Some(&body)).await
            }
            "delete" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::tool("schedule", "missing required 'id'"))?;
                validate_schedule_id(id).map_err(|e| CoreError::tool("schedule", e))?;
                loopback_http_json(gw, "DELETE", &format!("/api/schedules/{id}"), None).await
            }
            "run_now" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::tool("schedule", "missing required 'id'"))?;
                validate_schedule_id(id).map_err(|e| CoreError::tool("schedule", e))?;
                loopback_http_json(gw, "POST", &format!("/api/schedules/{id}/run"), None).await
            }
            other => {
                return Err(CoreError::tool(
                    "schedule",
                    format!(
                        "unsupported action '{other}' (expected list|create|update|pause|resume|delete|run_now|history)"
                    ),
                ));
            }
        };

        match http_res {
            Ok((status, val)) => {
                if (200..300).contains(&status) {
                    let wrapped = json!({
                        "action": action,
                        "transport": "qioqiod",
                        "result": val,
                    });
                    return Ok(ToolOutput::ok(serde_json::to_string(&wrapped)?));
                }
                return Ok(ToolOutput::err(format!(
                    "qioqiod returned HTTP {status}: {}",
                    serde_json::to_string(&val).unwrap_or_default()
                )));
            }
            Err(LoopbackHttpError::ProtocolOrTimeout(err)) => {
                // Daemon accepted the connection or timed out mid-flight — fail explicitly
                // instead of writing schedules.json behind qioqiod's back.
                return Ok(ToolOutput::err(format!("qioqiod request failed: {err}")));
            }
            Err(LoopbackHttpError::Unreachable(_)) => {
                // 连接 qioqiod 失败（可能已停止）→ 优雅回退至离线文件锁存储
            }
        }
    }

    // 离线原子文件回退：读写 `<QIOQIO_HOME>/config/schedules.json`
    let workdir_str = ctx.work_dir.display().to_string();
    let local_val = with_locked_schedules_file(&home, |doc| match action.as_str() {
        "list" | "history" => {
            let pid_filter = args
                .get("project_id")
                .or_else(|| args.get("projectId"))
                .and_then(Value::as_str)
                .or(env_project_id.as_deref());
            let tid_filter = args
                .get("thread_id")
                .or_else(|| args.get("threadId"))
                .and_then(Value::as_str);
            let id_filter = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let items: Vec<&ScheduledTask> = doc
                .schedules
                .iter()
                .filter(|t| pid_filter.is_none_or(|p| p.is_empty() || t.project_id == p))
                .filter(|t| tid_filter.is_none_or(|tid| tid.is_empty() || t.thread_id.as_deref() == Some(tid)))
                .filter(|t| id_filter.is_none_or(|id| t.id == id))
                .collect();
            let matched: std::collections::HashSet<&str> = items.iter().map(|s| s.id.as_str()).collect();
            let runs: Vec<&ScheduleRunRecord> = doc
                .recent_runs
                .iter()
                .filter(|r| {
                    (pid_filter.is_none() && tid_filter.is_none() && id_filter.is_none())
                        || matched.contains(r.schedule_id.as_str())
                })
                .collect();
            Ok((
                json!({
                    "action": action,
                    "transport": "local_file",
                    "result": { "schedules": items, "recentRuns": runs },
                }),
                false,
            ))
        }
        "create" => {
            if doc.schedules.len() >= MAX_SCHEDULED_TASKS {
                return Err(format!("maximum scheduled tasks limit ({MAX_SCHEDULED_TASKS}) reached"));
            }
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "schedule 'title' cannot be empty".to_owned())?;
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "schedule 'prompt' cannot be empty".to_owned())?;
            let trigger = parse_trigger_args(args, now_ms, tz_offset_secs)?;
            let enabled_req = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            trigger.validate_for_schedule(now_ms, enabled_req)?;
            let webhook_url = args
                .get("webhook_url")
                .or_else(|| args.get("webhookUrl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(ref url) = webhook_url {
                validate_webhook_url(url)?;
            }
            let next_run_at_ms = if enabled_req {
                compute_next_run_ms(&trigger, now_ms, tz_offset_secs)
            } else {
                None
            };
            let req_session_mode = args
                .get("session_mode")
                .or_else(|| args.get("sessionMode"))
                .and_then(Value::as_str)
                .and_then(ScheduleSessionMode::parse_loose);
            let dedicated_thread = args
                .get("dedicated_thread")
                .or_else(|| args.get("dedicatedThread"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let explicit_tid = args
                .get("thread_id")
                .or_else(|| args.get("threadId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let mut thread_id = if req_session_mode == Some(ScheduleSessionMode::NewThreadEachRun) {
                None
            } else if dedicated_thread {
                explicit_tid
            } else {
                explicit_tid.or(env_thread_id.clone())
            };
            let session_dir = if req_session_mode == Some(ScheduleSessionMode::NewThreadEachRun) || dedicated_thread {
                None
            } else if thread_id.as_deref() == env_thread_id.as_deref() {
                env_session_dir.clone()
            } else {
                None
            };
            let effective_session_mode = req_session_mode.or_else(|| {
                if dedicated_thread || thread_id.is_some() {
                    Some(ScheduleSessionMode::ReuseThread)
                } else {
                    Some(ScheduleSessionMode::NewThreadEachRun)
                }
            });
            if effective_session_mode == Some(ScheduleSessionMode::ReuseThread) && thread_id.is_none() {
                thread_id = Some(format!("th-sched-{}", &Uuid::new_v4().to_string()[..8]));
            }
            let task = ScheduledTask {
                id: format!("sched-{}", &Uuid::new_v4().to_string()[..8]),
                project_id: args
                    .get("project_id")
                    .or_else(|| args.get("projectId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or(env_project_id.clone())
                    .unwrap_or_default(),
                project_root: Some(workdir_str.clone()),
                thread_id,
                session_dir,
                session_mode: effective_session_mode,
                title: title.to_owned(),
                prompt: prompt.to_owned(),
                trigger,
                work_mode: parse_requested_work_mode(args),
                enabled: enabled_req && next_run_at_ms.is_some(),
                tz_offset_secs,
                next_run_at_ms,
                last_run_at_ms: None,
                active_run_id: None,
                last_status: ScheduleRunStatus::Idle,
                last_error: None,
                run_count: 0,
                max_runs: args
                    .get("max_runs")
                    .or_else(|| args.get("maxRuns"))
                    .and_then(Value::as_u64)
                    .filter(|&m| m > 0),
                model: args.get("model").and_then(Value::as_str).map(str::to_owned),
                provider: args.get("provider").and_then(Value::as_str).map(str::to_owned),
                profile: args.get("profile").and_then(Value::as_str).map(str::to_owned),
                executor: args.get("executor").and_then(Value::as_str).map(str::to_owned),
                max_retries: args
                    .get("max_retries")
                    .or_else(|| args.get("maxRetries"))
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0)
                    .min(MAX_SCHEDULE_RETRIES),
                retry_count: 0,
                retry_backoff_secs: args
                    .get("retry_backoff_secs")
                    .or_else(|| args.get("retryBackoffSecs"))
                    .and_then(Value::as_u64)
                    .map(|s| s.clamp(60, 3600)),
                webhook_url,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            doc.schedules.push(task.clone());
            Ok((
                json!({
                    "action": "create",
                    "transport": "local_file",
                    "result": { "schedule": task },
                }),
                true,
            ))
        }
        "pause" | "resume" | "update" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing required 'id'".to_owned())?;
            let Some(task) = doc.schedules.iter_mut().find(|t| t.id == id) else {
                return Err(format!("schedule '{id}' not found"));
            };
            let new_trigger = if args.get("trigger_kind").is_some()
                || args.get("triggerKind").is_some()
                || args.get("cron").is_some()
                || args.get("every_secs").is_some()
                || args.get("everySecs").is_some()
                || args.get("interval").is_some()
                || args.get("run_at").is_some()
                || args.get("runAt").is_some()
                || args.get("run_at_ms").is_some()
                || args.get("runAtMs").is_some()
            {
                Some(parse_trigger_args(args, now_ms, tz_offset_secs)?)
            } else {
                None
            };
            let next_enabled = match action.as_str() {
                "pause" => false,
                "resume" => true,
                _ => args
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(task.enabled),
            };
            if new_trigger.is_some() || action == "resume" || args.get("enabled") == Some(&json!(true))
            {
                new_trigger
                    .as_ref()
                    .unwrap_or(&task.trigger)
                    .validate_for_schedule(now_ms, next_enabled)?;
            }
            if let Some(title) = args.get("title").and_then(Value::as_str).map(str::trim) {
                if title.is_empty() {
                    return Err("schedule title cannot be empty".to_owned());
                }
                task.title = title.to_owned();
            }
            if let Some(prompt) = args.get("prompt").and_then(Value::as_str).map(str::trim) {
                if prompt.is_empty() {
                    return Err("schedule prompt cannot be empty".to_owned());
                }
                task.prompt = prompt.to_owned();
            }
            let mut recompute = false;
            if let Some(trig) = new_trigger {
                task.trigger = trig;
                task.retry_count = 0;
                recompute = true;
            }
            if args.get("work_mode").or_else(|| args.get("workMode")).is_some() {
                task.work_mode = parse_requested_work_mode(args);
            }
            if let Some(max_runs_val) = args.get("max_runs").or_else(|| args.get("maxRuns")) {
                task.max_runs = max_runs_val.as_u64().filter(|&m| m > 0);
            }
            if let Some(m) = args.get("model") {
                task.model = m.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            if let Some(tid) = args.get("thread_id").or_else(|| args.get("threadId")) {
                task.thread_id = tid.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            if let Some(mode) = args
                .get("session_mode")
                .or_else(|| args.get("sessionMode"))
                .and_then(Value::as_str)
                .and_then(ScheduleSessionMode::parse_loose)
            {
                task.session_mode = Some(mode);
                match mode {
                    ScheduleSessionMode::NewThreadEachRun => {
                        task.thread_id = None;
                        task.session_dir = None;
                    }
                    ScheduleSessionMode::ReuseThread => {
                        if task.thread_id.is_none() {
                            task.thread_id = Some(format!("th-sched-{}", &Uuid::new_v4().to_string()[..8]));
                        }
                    }
                }
            }
            if let Some(p) = args.get("provider") {
                task.provider = p.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            if let Some(p) = args.get("profile") {
                task.profile = p.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            if let Some(e) = args.get("executor") {
                task.executor = e.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            if let Some(r) = args
                .get("max_retries")
                .or_else(|| args.get("maxRetries"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            {
                task.max_retries = r.min(MAX_SCHEDULE_RETRIES);
            }
            if let Some(b) = args.get("retry_backoff_secs").or_else(|| args.get("retryBackoffSecs"))
            {
                task.retry_backoff_secs = b.as_u64().map(|s| s.clamp(60, 3600));
            }
            if let Some(w) = args.get("webhook_url").or_else(|| args.get("webhookUrl")) {
                let cleaned = w.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                if let Some(ref url) = cleaned {
                    validate_webhook_url(url)?;
                }
                task.webhook_url = cleaned;
            }
            if let Some(tz) = explicit_tz
                && tz != task.tz_offset_secs
            {
                task.tz_offset_secs = tz;
                recompute = true;
            }
            if next_enabled != task.enabled {
                task.enabled = next_enabled;
                task.retry_count = 0;
                recompute = true;
            }
            if recompute {
                task.next_run_at_ms = if task.enabled {
                    compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs)
                } else {
                    None
                };
                if task.next_run_at_ms.is_none() {
                    task.enabled = false;
                }
            }
            task.updated_at_ms = now_ms;
            let cloned = task.clone();
            Ok((
                json!({
                    "action": action,
                    "transport": "local_file",
                    "result": { "schedule": cloned },
                }),
                true,
            ))
        }
        "delete" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing required 'id'".to_owned())?;
            let before = doc.schedules.len();
            doc.schedules.retain(|t| t.id != id);
            let deleted = doc.schedules.len() != before;
            Ok((
                json!({
                    "action": "delete",
                    "transport": "local_file",
                    "result": { "deleted": deleted, "id": id },
                }),
                deleted,
            ))
        }
        "run_now" => Err("run_now requires qioqiod daemon to be running".into()),
        other => Err(format!(
            "unsupported action '{other}' (expected list|create|update|pause|resume|delete|run_now|history)"
        )),
    })
    .map_err(|e| CoreError::tool("schedule", e))?;

    Ok(ToolOutput::ok(serde_json::to_string(&local_val)?))
}

#[async_trait]
impl Tool for ScheduleTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedule".to_owned(),
            description: "List, create, update, pause, resume, delete, or trigger persistent scheduled tasks (one-shot, interval >= 60s, or 5-field cron) managed by qioqiod and shown in the Summary Panel. Use session_mode='reuse_thread' (with dedicated_thread=true for a standalone recurring watcher thread, or default to bind the current thread) for stateful recurring tasks, or session_mode='new_thread_each_run' for stateless one-off tasks.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "action": {
                            "type": "string",
                            "enum": ["list", "create", "update", "pause", "resume", "delete", "run_now", "history"]
                        },
                        "id": { "type": "string", "description": "Target schedule ID for update/pause/resume/delete/run_now/history." },
                        "title": { "type": "string", "description": "Concise human label for the scheduled task." },
                        "prompt": { "type": "string", "description": "Prompt instruction executed when the schedule triggers." },
                        "trigger_kind": { "type": "string", "enum": ["once", "interval", "cron"] },
                        "run_at": { "type": "string", "description": "For once trigger: relative delay like '+10m'/'2h' or local datetime 'YYYY-MM-DD HH:MM'." },
                        "every_secs": { "type": "integer", "minimum": 60, "description": "For interval trigger: repeat period in seconds (>= 60)." },
                        "interval": { "type": "string", "description": "For interval trigger: human duration like '15m' or '1h'." },
                        "cron": { "type": "string", "description": "For cron trigger: 5-field expression ('0 9 * * MON-FRI') or macro (@hourly/@daily/@weekly/@monthly/@yearly)." },
                        "session_mode": { "type": "string", "enum": ["reuse_thread", "new_thread_each_run"], "description": "Reuse a persistent thread across runs ('reuse_thread') or start a fresh thread on each run ('new_thread_each_run')." },
                        "dedicated_thread": { "type": "boolean", "description": "When true with session_mode='reuse_thread', create a dedicated persistent thread instead of binding the current conversation." },
                        "thread_id": { "type": "string", "description": "Optional target thread ID to bind when reusing an existing thread." },
                        "work_mode": { "type": "string", "enum": ["plan", "act", "auto"] },
                        "max_runs": { "type": "integer", "minimum": 1 },
                        "max_retries": { "type": "integer", "minimum": 0, "maximum": 5 },
                        "retry_backoff_secs": { "type": "integer", "minimum": 60, "maximum": 3600 },
                        "model": { "type": "string" },
                        "provider": { "type": "string" },
                        "profile": { "type": "string" },
                        "executor": { "type": "string" },
                        "webhook_url": { "type": "string" },
                        "enabled": { "type": "boolean" }
                    }),
                ),
                ("required".to_owned(), json!(["action"])),
            ]),
            read_only: false,
            deferred: false,
            tags: vec!["schedule".to_owned(), "automation".to_owned()],
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_schedule_tool(&args, ctx).await
    }
}

#[cfg(test)]
#[path = "tools_schedule_tests.rs"]
mod tests;
