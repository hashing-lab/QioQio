//! CLI `qioqio-harness schedule ...` 子命令与交互式 `/schedule` 斜杠命令共享执行层。

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};
use chrono::{Local, Utc};
use qioqio_contract::{
    ScheduleRunRecord, ScheduleTrigger, ScheduledTask, format_local_timestamp,
    parse_datetime_or_delay_ms, parse_relative_delay_secs,
};
use qioqio_core::{AgentId, SessionId, ToolContext};
use qioqio_plugins::m04_state_blackboard::tools_schedule::exec_schedule_tool;
use serde_json::{Map, Value, json};

use crate::commands::{ScheduleArgs, ScheduleSubcommand};

fn make_tool_ctx(workdir: &Path, home_override: Option<&Path>, offline_only: bool) -> ToolContext {
    let resolved = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let mut ctx = ToolContext::new(SessionId::new(), AgentId::new(), resolved);
    ctx.env
        .insert("QIOQIO_SCHEDULE_TRUSTED_CLI".to_owned(), "1".to_owned());
    if let Some(home) = home_override {
        ctx.env
            .insert("QIOQIO_HOME".to_owned(), home.display().to_string());
    }
    if offline_only {
        ctx.env
            .insert("QIOQIO_SCHEDULE_OFFLINE_ONLY".to_owned(), "1".to_owned());
    }
    ctx
}

async fn invoke_schedule(
    workdir: &Path,
    home_override: Option<&Path>,
    offline_only: bool,
    args: Value,
) -> Result<Value> {
    let ctx = make_tool_ctx(workdir, home_override, offline_only);
    let out = exec_schedule_tool(&args, &ctx)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if out.is_error {
        bail!("{}", out.content);
    }
    let val: Value = serde_json::from_str(&out.content)
        .unwrap_or_else(|_| json!({ "raw": out.content }));
    Ok(val)
}

fn insert_trigger_fields(
    map: &mut Map<String, Value>,
    in_delay: Option<String>,
    at: Option<String>,
    every: Option<String>,
    cron: Option<String>,
    required: bool,
) -> Result<()> {
    if let Some(delay) = in_delay {
        let normalized = if delay.trim().starts_with('+') {
            delay.trim().to_owned()
        } else {
            format!("+{}", delay.trim())
        };
        map.insert("trigger_kind".into(), json!("once"));
        map.insert("run_at".into(), json!(normalized));
    } else if let Some(at_str) = at {
        map.insert("trigger_kind".into(), json!("once"));
        map.insert("run_at".into(), json!(at_str));
    } else if let Some(ev) = every {
        map.insert("trigger_kind".into(), json!("interval"));
        map.insert("interval".into(), json!(ev));
    } else if let Some(cr) = cron {
        map.insert("trigger_kind".into(), json!("cron"));
        map.insert("cron".into(), json!(cr));
    } else if required {
        bail!("specify one trigger: --in <delay>, --at <YYYY-MM-DD HH:MM>, --every <dur>, or --cron <expr>");
    }
    Ok(())
}

/// 执行 `qioqio-harness schedule ...` 子命令并返回结构化 JSON 结果。
pub async fn exec_schedule_cli(args: ScheduleArgs) -> Result<Value> {
    let history_limit = match &args.op {
        ScheduleSubcommand::History { limit, .. } => Some(*limit),
        _ => None,
    };
    let mut map = Map::new();
    match args.op {
        ScheduleSubcommand::List { project, thread } => {
            map.insert("action".into(), json!("list"));
            if let Some(p) = project {
                map.insert("project_id".into(), json!(p));
            }
            if let Some(t) = thread {
                map.insert("thread_id".into(), json!(t));
            }
        }
        ScheduleSubcommand::Add {
            title,
            prompt,
            in_delay,
            at,
            every,
            cron,
            work_mode,
            max_runs,
            max_retries,
            retry_backoff_secs,
            model,
            provider,
            profile,
            executor,
            webhook_url,
            project,
            thread,
            session_mode,
            disabled,
        } => {
            let trimmed_prompt = prompt.trim();
            if trimmed_prompt.is_empty() {
                bail!("--prompt cannot be empty");
            }
            let effective_title = title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| trimmed_prompt.chars().take(36).collect());
            map.insert("action".into(), json!("create"));
            map.insert("title".into(), json!(effective_title));
            map.insert("prompt".into(), json!(trimmed_prompt));
            insert_trigger_fields(&mut map, in_delay, at, every, cron, true)?;
            map.insert("work_mode".into(), json!(work_mode.as_str()));
            map.insert("enabled".into(), json!(!disabled));
            if let Some(m) = max_runs {
                map.insert("max_runs".into(), json!(m));
            }
            if max_retries > 0 {
                map.insert("max_retries".into(), json!(max_retries));
            }
            if let Some(b) = retry_backoff_secs {
                map.insert("retry_backoff_secs".into(), json!(b));
            }
            if let Some(v) = model {
                map.insert("model".into(), json!(v));
            }
            if let Some(v) = provider {
                map.insert("provider".into(), json!(v));
            }
            if let Some(v) = profile {
                map.insert("profile".into(), json!(v));
            }
            if let Some(v) = executor {
                map.insert("executor".into(), json!(v));
            }
            if let Some(v) = webhook_url {
                map.insert("webhook_url".into(), json!(v));
            }
            if let Some(p) = project {
                map.insert("project_id".into(), json!(p));
            }
            if let Some(t) = thread {
                map.insert("thread_id".into(), json!(t));
            }
            if let Some(sm) = session_mode {
                let parsed = qioqio_contract::ScheduleSessionMode::parse_loose(&sm)
                    .ok_or_else(|| anyhow::anyhow!("invalid --session-mode '{sm}' (expected reuse or new)"))?;
                map.insert("session_mode".into(), json!(parsed.as_str()));
                if parsed == qioqio_contract::ScheduleSessionMode::ReuseThread && !map.contains_key("thread_id") {
                    map.insert("dedicated_thread".into(), json!(true));
                }
            }
        }
        ScheduleSubcommand::Update {
            id,
            title,
            prompt,
            in_delay,
            at,
            every,
            cron,
            work_mode,
            max_runs,
            max_retries,
            retry_backoff_secs,
            webhook_url,
            model,
            provider,
            profile,
            executor,
            thread,
            session_mode,
        } => {
            map.insert("action".into(), json!("update"));
            map.insert("id".into(), json!(id));
            if let Some(v) = title {
                map.insert("title".into(), json!(v));
            }
            if let Some(v) = prompt {
                map.insert("prompt".into(), json!(v));
            }
            insert_trigger_fields(&mut map, in_delay, at, every, cron, false)?;
            if let Some(wm) = work_mode {
                map.insert("work_mode".into(), json!(wm.as_str()));
            }
            if let Some(m) = max_runs {
                map.insert("max_runs".into(), json!(m));
            }
            if let Some(r) = max_retries {
                map.insert("max_retries".into(), json!(r));
            }
            if let Some(b) = retry_backoff_secs {
                map.insert("retry_backoff_secs".into(), json!(b));
            }
            if let Some(v) = webhook_url {
                map.insert("webhook_url".into(), json!(v));
            }
            if let Some(v) = model {
                map.insert("model".into(), json!(v));
            }
            if let Some(v) = provider {
                map.insert("provider".into(), json!(v));
            }
            if let Some(v) = profile {
                map.insert("profile".into(), json!(v));
            }
            if let Some(v) = executor {
                map.insert("executor".into(), json!(v));
            }
            if let Some(v) = thread {
                map.insert("thread_id".into(), json!(v));
            }
            if let Some(sm) = session_mode {
                let parsed = qioqio_contract::ScheduleSessionMode::parse_loose(&sm)
                    .ok_or_else(|| anyhow::anyhow!("invalid --session-mode '{sm}' (expected reuse or new)"))?;
                map.insert("session_mode".into(), json!(parsed.as_str()));
            }
        }
        ScheduleSubcommand::Pause { id } => {
            map.insert("action".into(), json!("pause"));
            map.insert("id".into(), json!(id));
        }
        ScheduleSubcommand::Resume { id } => {
            map.insert("action".into(), json!("resume"));
            map.insert("id".into(), json!(id));
        }
        ScheduleSubcommand::Delete { id } => {
            map.insert("action".into(), json!("delete"));
            map.insert("id".into(), json!(id));
        }
        ScheduleSubcommand::Run { id } => {
            map.insert("action".into(), json!("run_now"));
            map.insert("id".into(), json!(id));
        }
        ScheduleSubcommand::History { id, limit } => {
            map.insert("action".into(), json!("history"));
            if let Some(sid) = id {
                map.insert("id".into(), json!(sid));
            }
            map.insert("_limit".into(), json!(limit));
        }
    }
    let mut val = invoke_schedule(&args.workdir, None, false, Value::Object(map)).await?;
    if let Some(limit) = history_limit
        && let Some(runs) = val
            .get_mut("result")
            .and_then(|r| r.get_mut("recentRuns"))
            .and_then(Value::as_array_mut)
    {
        runs.truncate(limit);
    }
    Ok(val)
}

/// 格式化 `exec_schedule_cli` 的人类可读终端输出。
#[must_use]
pub fn format_schedule_cli_text(val: &Value, history_limit: usize) -> String {
    let action = val
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    let transport = val
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let result = val.get("result").unwrap_or(val);
    let now_ms = Utc::now().timestamp_millis();
    let tz = Local::now().offset().local_minus_utc();

    match action {
        "list" => {
            let tasks: Vec<ScheduledTask> = result
                .get("schedules")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            if tasks.is_empty() {
                return format!("No scheduled tasks configured (via {transport}).");
            }
            let mut out = format!("Scheduled tasks ({}, via {transport}):\n", tasks.len());
            for t in &tasks {
                let state = if t.enabled { "enabled" } else { "paused" };
                let trig = format_trigger_compact(&t.trigger, now_ms, t.tz_offset_secs);
                let next = t
                    .next_run_at_ms
                    .filter(|_| t.enabled)
                    .map(|ms| format_local_timestamp(ms, now_ms, tz))
                    .unwrap_or_else(|| "-".to_owned());
                let runs_meta = match t.max_runs {
                    Some(max) => format!("{}/{}", t.run_count, max),
                    None => t.run_count.to_string(),
                };
                let _ = writeln!(
                    out,
                    "  {}  [{state} | {:?} | {}]  {}  next={}  runs={}  \"{}\"",
                    t.id,
                    t.last_status,
                    t.work_mode.as_str(),
                    trig,
                    next,
                    runs_meta,
                    t.title
                );
            }
            out.trim_end().to_owned()
        }
        "history" => {
            let runs: Vec<ScheduleRunRecord> = result
                .get("recentRuns")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            if runs.is_empty() {
                return format!("No schedule run history recorded (via {transport}).");
            }
            let mut out = format!(
                "Recent schedule runs (showing up to {}, via {transport}):\n",
                history_limit.min(runs.len())
            );
            for r in runs.iter().take(history_limit) {
                let started = format_local_timestamp(r.started_at_ms, now_ms, tz);
                let dur = r
                    .finished_at_ms
                    .map(|f| format!("{}s", f.saturating_sub(r.started_at_ms) / 1000))
                    .unwrap_or_else(|| "...".to_owned());
                let detail = r
                    .error
                    .as_deref()
                    .or(r.summary.as_deref())
                    .unwrap_or("");
                let _ = writeln!(
                    out,
                    "  {}  {}  [{:?} | {} | {}]  {}",
                    started, r.schedule_id, r.status, r.executor, dur, detail
                );
            }
            out.trim_end().to_owned()
        }
        "delete" => {
            let deleted = result
                .get("deleted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let id = result.get("id").and_then(Value::as_str).unwrap_or("");
            if deleted {
                format!("Deleted schedule '{id}' (via {transport}).")
            } else {
                format!("Schedule '{id}' not found (via {transport}).")
            }
        }
        "run_now" => {
            let id = result
                .get("schedule")
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let by = result
                .get("dispatchedBy")
                .and_then(Value::as_str)
                .unwrap_or("qioqiod");
            format!("Triggered schedule '{id}' (dispatchedBy={by}, via {transport}).")
        }
        _ => {
            if let Some(task) = result
                .get("schedule")
                .and_then(|v| serde_json::from_value::<ScheduledTask>(v.clone()).ok())
            {
                let next = task
                    .next_run_at_ms
                    .filter(|_| task.enabled)
                    .map(|ms| format_local_timestamp(ms, now_ms, tz))
                    .unwrap_or_else(|| "paused".to_owned());
                format!(
                    "Schedule {} ({action}, via {transport}): \"{}\" · {} · next={next}",
                    task.id,
                    task.title,
                    format_trigger_compact(&task.trigger, now_ms, task.tz_offset_secs)
                )
            } else {
                serde_json::to_string_pretty(val).unwrap_or_default()
            }
        }
    }
}

fn format_trigger_compact(trigger: &ScheduleTrigger, now_ms: i64, tz: i32) -> String {
    match trigger {
        ScheduleTrigger::Once { run_at_ms } => {
            format!("once({})", format_local_timestamp(*run_at_ms, now_ms, tz))
        }
        ScheduleTrigger::Interval { every_secs } => {
            if every_secs % 3600 == 0 {
                format!("every {}h", every_secs / 3600)
            } else if every_secs % 60 == 0 {
                format!("every {}m", every_secs / 60)
            } else {
                format!("every {every_secs}s")
            }
        }
        ScheduleTrigger::Cron { expr } => format!("cron({expr})"),
    }
}

/// 交互式 TUI/REPL `/schedule` 斜杠命令执行器。
///
/// 支持：
/// - `/schedule` | `/schedule list`
/// - `/schedule add in <delay> <prompt>`
/// - `/schedule add every <dur> <prompt>`
/// - `/schedule add cron "<expr>" <prompt>`（支持 `@daily`/`@hourly` 等宏）
/// - `/schedule pause <id>` | `/schedule resume <id>` | `/schedule rm <id>` | `/schedule run <id>`
/// - `/schedule history [id]`
pub async fn execute_schedule_slash(workdir: &Path, raw: Option<&str>) -> Result<String> {
    execute_schedule_slash_with_home(workdir, None, false, raw).await
}

/// 可指定 `QIOQIO_HOME` 与离线模式的 `/schedule` 斜杠命令执行器（便于隔离测试）。
pub async fn execute_schedule_slash_with_home(
    workdir: &Path,
    home_override: Option<&Path>,
    offline_only: bool,
    raw: Option<&str>,
) -> Result<String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("list") {
        let val = invoke_schedule(workdir, home_override, offline_only, json!({ "action": "list" })).await?;
        return Ok(format_schedule_cli_text(&val, 20));
    }
    let (sub, rest) = trimmed
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
        .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));

    match sub.as_str() {
        "add" => {
            let now_ms = Utc::now().timestamp_millis();
            let tz = Local::now().offset().local_minus_utc();
            let (trigger, prompt) = parse_slash_add_expr(rest, now_ms, tz)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let title: String = prompt.chars().take(36).collect();
            let mut req = json!({
                "action": "create",
                "title": title,
                "prompt": prompt,
                "tz_offset_secs": tz,
            });
            match trigger {
                ScheduleTrigger::Once { run_at_ms } => {
                    req["trigger_kind"] = json!("once");
                    req["run_at_ms"] = json!(run_at_ms);
                }
                ScheduleTrigger::Interval { every_secs } => {
                    req["trigger_kind"] = json!("interval");
                    req["every_secs"] = json!(every_secs);
                }
                ScheduleTrigger::Cron { expr } => {
                    req["trigger_kind"] = json!("cron");
                    req["cron"] = json!(expr);
                }
            }
            let val = invoke_schedule(workdir, home_override, offline_only, req).await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        "pause" if !rest.is_empty() => {
            let val = invoke_schedule(
                workdir,
                home_override,
                offline_only,
                json!({ "action": "pause", "id": rest }),
            )
            .await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        "resume" if !rest.is_empty() => {
            let val = invoke_schedule(
                workdir,
                home_override,
                offline_only,
                json!({ "action": "resume", "id": rest }),
            )
            .await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        "rm" | "del" | "delete" if !rest.is_empty() => {
            let val = invoke_schedule(
                workdir,
                home_override,
                offline_only,
                json!({ "action": "delete", "id": rest }),
            )
            .await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        "run" if !rest.is_empty() => {
            let val = invoke_schedule(
                workdir,
                home_override,
                offline_only,
                json!({ "action": "run_now", "id": rest }),
            )
            .await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        "history" => {
            let args = if rest.is_empty() {
                json!({ "action": "history" })
            } else {
                json!({ "action": "history", "id": rest })
            };
            let val = invoke_schedule(workdir, home_override, offline_only, args).await?;
            Ok(format_schedule_cli_text(&val, 20))
        }
        _ => Ok(
            "Usage: /schedule [list | add in <10m> <prompt> | add every <30m> <prompt> | add cron \"0 9 * * MON-FRI\" <prompt> | pause <id> | resume <id> | rm <id> | run <id> | history [id]]"
                .to_owned(),
        ),
    }
}

fn parse_slash_add_expr(
    raw: &str,
    now_ms: i64,
    tz_offset_secs: i32,
) -> Result<(ScheduleTrigger, String), String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("in ")
        .or_else(|| trimmed.strip_prefix("once "))
    {
        let (delay, prompt) = rest
            .trim()
            .split_once(char::is_whitespace)
            .ok_or_else(|| "Usage: /schedule add in 10m <prompt>".to_owned())?;
        let run_at_ms = parse_datetime_or_delay_ms(delay.trim(), now_ms, tz_offset_secs)?;
        let trig = ScheduleTrigger::Once { run_at_ms };
        trig.validate_for_schedule(now_ms, true)?;
        return Ok((trig, prompt.trim().to_owned()));
    }
    if let Some(rest) = trimmed
        .strip_prefix("every ")
        .or_else(|| trimmed.strip_prefix("interval "))
    {
        let (dur, prompt) = rest
            .trim()
            .split_once(char::is_whitespace)
            .ok_or_else(|| "Usage: /schedule add every 30m <prompt>".to_owned())?;
        let every_secs = parse_relative_delay_secs(dur.trim())?;
        let trig = ScheduleTrigger::Interval { every_secs };
        trig.validate()?;
        return Ok((trig, prompt.trim().to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("cron ") {
        let rest = rest.trim();
        let (expr, prompt) = if let Some(after_q) = rest.strip_prefix('"') {
            after_q
                .split_once('"')
                .ok_or_else(|| "Unclosed quote in cron expression".to_owned())?
        } else if rest.starts_with('@') {
            rest.split_once(char::is_whitespace)
                .ok_or_else(|| "Usage: /schedule add cron @daily <prompt>".to_owned())?
        } else {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 6 {
                return Err("Usage: /schedule add cron \"0 9 * * MON-FRI\" <prompt>".to_owned());
            }
            let joined_expr = parts[..5].join(" ");
            let prompt = parts[5..].join(" ");
            let trig = ScheduleTrigger::Cron { expr: joined_expr };
            trig.validate()?;
            return Ok((trig, prompt));
        };
        let trig = ScheduleTrigger::Cron {
            expr: expr.trim().to_owned(),
        };
        trig.validate()?;
        let p = prompt.trim();
        if p.is_empty() {
            return Err("Prompt cannot be empty".to_owned());
        }
        return Ok((trig, p.to_owned()));
    }
    Err(
        "Usage: /schedule add in 10m <prompt> | every 30m <prompt> | cron \"0 9 * * MON-FRI\" <prompt>"
            .into(),
    )
}
