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
    CreateScheduleRequest, MAX_SCHEDULED_TASKS, ScheduleRunRecord, ScheduleRunStatus,
    ScheduleTrigger, ScheduleWorkMode, ScheduledTask, UpdateScheduleRequest, compute_next_run_ms,
    parse_datetime_or_delay_ms, parse_relative_delay_secs,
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

fn resolve_qioqio_home(workdir: &Path) -> PathBuf {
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

fn discover_gateway_target(home: &Path) -> Option<GatewayTarget> {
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

async fn loopback_http_json(
    target: &GatewayTarget,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect(&target.host_port),
    )
    .await
    .map_err(|_| "connect to qioqiod timed out".to_owned())?
    .map_err(|e| format!("connect to qioqiod failed: {e}"))?;

    let payload_bytes = match body {
        Some(v) => serde_json::to_vec(v).map_err(|e| e.to_string())?,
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
        .map_err(|e| format!("write request failed: {e}"))?;
    if !payload_bytes.is_empty() {
        stream
            .write_all(&payload_bytes)
            .await
            .map_err(|e| format!("write body failed: {e}"))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| format!("flush failed: {e}"))?;

    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw))
        .await
        .map_err(|_| "read response from qioqiod timed out".to_owned())?
        .map_err(|e| format!("read response failed: {e}"))?;

    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response from qioqiod".to_owned())?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| "missing HTTP status code from qioqiod".to_owned())?;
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

fn safe_work_mode_from_args(args: &Value) -> ScheduleWorkMode {
    let requested = args
        .get("work_mode")
        .or_else(|| args.get("workMode"))
        .and_then(Value::as_str)
        .and_then(ScheduleWorkMode::parse_loose)
        .unwrap_or(ScheduleWorkMode::Act);
    // 安全护栏：仅当会话显式处于 Auto 模式时才允许模型创建 Auto 权限的定时任务
    let allow_auto = std::env::var("QIOQIO_SCHEDULE_WORK_MODE")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("auto"));
    if requested == ScheduleWorkMode::Auto && !allow_auto {
        ScheduleWorkMode::Act
    } else {
        requested
    }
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
    let mut doc: SchedulesFileDoc = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(SchedulesFileDoc {
            version: 1,
            schedules: Vec::new(),
            recent_runs: Vec::new(),
        });

    let res = f(&mut doc);
    if let Ok((_, dirty)) = &res
        && *dirty
    {
        let tmp_path = cfg_dir.join(format!(".schedules.json.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
        {
            let mut tmp = File::create(&tmp_path).map_err(|e| e.to_string())?;
            tmp.write_all(&bytes).map_err(|e| e.to_string())?;
            tmp.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp_path, &path).map_err(|e| e.to_string())?;
    }
    let _ = lock_file.unlock();
    res.map(|(val, _)| val)
}

pub(crate) async fn exec_schedule_tool(args: &Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("list")
        .to_ascii_lowercase();
    let now_ms = Utc::now().timestamp_millis();
    let tz_offset_secs = args
        .get("tz_offset_secs")
        .or_else(|| args.get("tzOffsetSecs"))
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or_else(local_tz_offset_secs);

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

    let home = resolve_qioqio_home(&ctx.work_dir);
    let gateway = discover_gateway_target(&home);

    if let Some(ref gw) = gateway {
        let http_res = match action.as_str() {
            "list" => {
                let mut q = Vec::new();
                if let Some(pid) = args
                    .get("project_id")
                    .and_then(Value::as_str)
                    .or(env_project_id.as_deref())
                {
                    q.push(format!("projectId={pid}"));
                }
                let path = if q.is_empty() {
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
                let req = CreateScheduleRequest {
                    id: None,
                    project_id: args
                        .get("project_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(env_project_id.clone())
                        .unwrap_or_default(),
                    project_root: Some(ctx.work_dir.display().to_string()),
                    thread_id: args
                        .get("thread_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(env_thread_id.clone()),
                    session_dir: env_session_dir.clone(),
                    title,
                    prompt,
                    trigger,
                    work_mode: safe_work_mode_from_args(args),
                    enabled: args.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    tz_offset_secs,
                    max_runs: args
                        .get("max_runs")
                        .or_else(|| args.get("maxRuns"))
                        .and_then(Value::as_u64),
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
                let enabled = match action.as_str() {
                    "pause" => Some(false),
                    "resume" => Some(true),
                    _ => args.get("enabled").and_then(Value::as_bool),
                };
                let trigger = if args.get("trigger_kind").is_some()
                    || args.get("cron").is_some()
                    || args.get("every_secs").is_some()
                    || args.get("interval").is_some()
                    || args.get("run_at").is_some()
                {
                    Some(
                        parse_trigger_args(args, now_ms, tz_offset_secs)
                            .map_err(|e| CoreError::tool("schedule", e))?,
                    )
                } else {
                    None
                };
                let req = UpdateScheduleRequest {
                    title: args.get("title").and_then(Value::as_str).map(str::to_owned),
                    prompt: args.get("prompt").and_then(Value::as_str).map(str::to_owned),
                    trigger,
                    work_mode: args
                        .get("work_mode")
                        .and_then(Value::as_str)
                        .map(|_| safe_work_mode_from_args(args)),
                    enabled,
                    tz_offset_secs: Some(tz_offset_secs),
                    max_runs: args.get("max_runs").map(Value::as_u64),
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
                loopback_http_json(gw, "DELETE", &format!("/api/schedules/{id}"), None).await
            }
            "run_now" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::tool("schedule", "missing required 'id'"))?;
                loopback_http_json(gw, "POST", &format!("/api/schedules/{id}/run"), None).await
            }
            other => {
                return Err(CoreError::tool(
                    "schedule",
                    format!(
                        "unsupported action '{other}' (expected list|create|update|pause|resume|delete|run_now)"
                    ),
                ));
            }
        };

        if let Ok((status, val)) = http_res {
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
        // 连接 qioqiod 失败（可能已停止）→ 优雅回退至离线文件锁存储
    }

    // 离线原子文件回退：读写 `<QIOQIO_HOME>/config/schedules.json`
    let workdir_str = ctx.work_dir.display().to_string();
    let local_val = with_locked_schedules_file(&home, |doc| match action.as_str() {
        "list" => {
            let pid_filter = args
                .get("project_id")
                .and_then(Value::as_str)
                .or(env_project_id.as_deref());
            let items: Vec<&ScheduledTask> = doc
                .schedules
                .iter()
                .filter(|t| pid_filter.is_none_or(|p| p.is_empty() || t.project_id == p))
                .collect();
            Ok((
                json!({
                    "action": "list",
                    "transport": "local_file",
                    "result": { "schedules": items },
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
            let next_run_at_ms = if enabled_req {
                compute_next_run_ms(&trigger, now_ms, tz_offset_secs)
            } else {
                None
            };
            let task = ScheduledTask {
                id: format!("sched-{}", &Uuid::new_v4().to_string()[..8]),
                project_id: args
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or(env_project_id.clone())
                    .unwrap_or_default(),
                project_root: Some(workdir_str.clone()),
                thread_id: args
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or(env_thread_id.clone()),
                session_dir: env_session_dir.clone(),
                title: title.to_owned(),
                prompt: prompt.to_owned(),
                trigger,
                work_mode: safe_work_mode_from_args(args),
                enabled: enabled_req && next_run_at_ms.is_some(),
                tz_offset_secs,
                next_run_at_ms,
                last_run_at_ms: None,
                last_status: ScheduleRunStatus::Idle,
                last_error: None,
                run_count: 0,
                max_runs: args.get("max_runs").and_then(Value::as_u64).filter(|&m| m > 0),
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
            if let Some(title) = args.get("title").and_then(Value::as_str).map(str::trim)
                && !title.is_empty()
            {
                task.title = title.to_owned();
            }
            if let Some(prompt) = args.get("prompt").and_then(Value::as_str).map(str::trim)
                && !prompt.is_empty()
            {
                task.prompt = prompt.to_owned();
            }
            if args.get("trigger_kind").is_some()
                || args.get("cron").is_some()
                || args.get("every_secs").is_some()
                || args.get("interval").is_some()
                || args.get("run_at").is_some()
            {
                task.trigger = parse_trigger_args(args, now_ms, tz_offset_secs)?;
            }
            match action.as_str() {
                "pause" => task.enabled = false,
                "resume" => task.enabled = true,
                _ => {
                    if let Some(en) = args.get("enabled").and_then(Value::as_bool) {
                        task.enabled = en;
                    }
                }
            }
            task.next_run_at_ms = if task.enabled {
                compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs)
            } else {
                None
            };
            if task.next_run_at_ms.is_none() {
                task.enabled = false;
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
            "unsupported action '{other}' (expected list|create|update|pause|resume|delete|run_now)"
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
            description: "List, create, update, pause, resume, delete, or trigger persistent scheduled tasks (one-shot, interval >= 60s, or 5-field cron) managed by qioqiod and shown in the Summary Panel.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "action": {
                            "type": "string",
                            "enum": ["list", "create", "update", "pause", "resume", "delete", "run_now"]
                        },
                        "id": { "type": "string", "description": "Target schedule ID for update/pause/resume/delete/run_now." },
                        "title": { "type": "string", "description": "Concise human label for the scheduled task." },
                        "prompt": { "type": "string", "description": "Prompt instruction executed when the schedule triggers." },
                        "trigger_kind": { "type": "string", "enum": ["once", "interval", "cron"] },
                        "run_at": { "type": "string", "description": "For once trigger: relative delay like '+10m'/'2h' or local datetime 'YYYY-MM-DD HH:MM'." },
                        "every_secs": { "type": "integer", "minimum": 60, "description": "For interval trigger: repeat period in seconds (>= 60)." },
                        "interval": { "type": "string", "description": "For interval trigger: human duration like '15m' or '1h'." },
                        "cron": { "type": "string", "description": "For cron trigger: standard 5-field expression 'min hour dom mon dow'." },
                        "work_mode": { "type": "string", "enum": ["plan", "act", "auto"] },
                        "max_runs": { "type": "integer", "minimum": 1 },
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
