//! MCP Tool Handler（`qioqio.schedule.manage`），供外部 ACP / MCP Agent 调用。

use std::sync::Arc;

use qioqio_contract::{
    CreateScheduleRequest, ScheduleSessionMode, ScheduleTrigger, ScheduleWorkMode,
    UpdateScheduleRequest, parse_datetime_or_delay_ms, parse_relative_delay_secs,
    validate_schedule_id,
};
use serde_json::{Value, json};

use crate::events::EventBus;
use crate::tool_runtime::{ToolContext, ToolFuture, ToolHandler};

use super::{ScheduleStore, local_tz_offset_secs, now_unix_i64, publish_schedule_event};

/// 注册至 `qioqiod` `ToolRuntime` 的内建 Schedule 管理工具（供外部 ACP / MCP Agent 调用）。
pub struct ScheduleManageToolHandler {
    schedules: Arc<ScheduleStore>,
    bus: Arc<EventBus>,
}

impl ScheduleManageToolHandler {
    #[must_use]
    pub fn new(schedules: Arc<ScheduleStore>, bus: Arc<EventBus>) -> Self {
        Self { schedules, bus }
    }
}

impl ToolHandler for ScheduleManageToolHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("list");
            let now_ms = now_unix_i64();
            let explicit_tz = args
                .get("tzOffsetSecs")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            let tz_offset_secs = explicit_tz.unwrap_or_else(local_tz_offset_secs);

            match action {
                "list" | "history" => {
                    let project_id = args.get("projectId").and_then(Value::as_str);
                    let thread_id = args.get("threadId").and_then(Value::as_str);
                    let snap = self.schedules.snapshot(project_id, thread_id);
                    if action == "history" {
                        let id_filter = args.get("id").and_then(Value::as_str).map(str::trim);
                        let runs: Vec<_> = snap
                            .recent_runs
                            .into_iter()
                            .filter(|r| id_filter.is_none_or(|fid| fid.is_empty() || r.schedule_id == fid))
                            .collect();
                        serde_json::to_value(json!({ "recentRuns": runs }))
                            .map_err(|e| e.to_string())
                    } else {
                        serde_json::to_value(snap).map_err(|e| e.to_string())
                    }
                }
                "create" => {
                    let title = args
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    let prompt = args
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    let trigger = parse_trigger_from_tool_args(&args, now_ms, tz_offset_secs)?;
                    let work_mode = args
                        .get("workMode")
                        .and_then(Value::as_str)
                        .and_then(ScheduleWorkMode::parse_loose)
                        .unwrap_or(ScheduleWorkMode::Act);
                    let project_root = args
                        .get("projectRoot")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(ctx.default_workspace);
                    let session_mode = args
                        .get("sessionMode")
                        .or_else(|| args.get("session_mode"))
                        .and_then(Value::as_str)
                        .and_then(ScheduleSessionMode::parse_loose);
                    let req = CreateScheduleRequest {
                        id: None,
                        project_id: args
                            .get("projectId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        project_root,
                        thread_id: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        // Never accept arbitrary caller-supplied `sessionDir` over MCP; the runner
                        // safely derives `<home>/desktop/sessions/<sanitized_thread_id>`.
                        session_dir: None,
                        session_mode,
                        title,
                        prompt,
                        trigger,
                        work_mode,
                        enabled: args.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                        tz_offset_secs,
                        max_runs: args.get("maxRuns").and_then(Value::as_u64),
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
                            .get("maxRetries")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(0),
                        retry_backoff_secs: args.get("retryBackoffSecs").and_then(Value::as_u64),
                        webhook_url: args
                            .get("webhookUrl")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    };
                    let created = self.schedules.create(req, now_ms)?;
                    publish_schedule_event(&self.bus, "schedule.created", &created);
                    serde_json::to_value(json!({ "schedule": created })).map_err(|e| e.to_string())
                }
                "pause" | "resume" | "update" => {
                    let id = args
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "missing required 'id'".to_owned())?;
                    validate_schedule_id(id)?;
                    let enabled = match action {
                        "pause" => Some(false),
                        "resume" => Some(true),
                        _ => args.get("enabled").and_then(Value::as_bool),
                    };
                    let trigger = if args.get("triggerKind").is_some()
                        || args.get("cron").is_some()
                        || args.get("everySecs").is_some()
                        || args.get("interval").is_some()
                        || args.get("runAt").is_some()
                        || args.get("runAtMs").is_some()
                    {
                        Some(parse_trigger_from_tool_args(&args, now_ms, tz_offset_secs)?)
                    } else {
                        None
                    };
                    let req = UpdateScheduleRequest {
                        title: args.get("title").and_then(Value::as_str).map(str::to_owned),
                        prompt: args
                            .get("prompt")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        trigger,
                        work_mode: args
                            .get("workMode")
                            .and_then(Value::as_str)
                            .and_then(ScheduleWorkMode::parse_loose),
                        enabled,
                        tz_offset_secs: explicit_tz,
                        max_runs: args.get("maxRuns").map(Value::as_u64),
                        session_mode: args
                            .get("sessionMode")
                            .or_else(|| args.get("session_mode"))
                            .and_then(Value::as_str)
                            .and_then(ScheduleSessionMode::parse_loose),
                        model: args.get("model").map(|v| v.as_str().map(str::to_owned)),
                        provider: args.get("provider").map(|v| v.as_str().map(str::to_owned)),
                        profile: args.get("profile").map(|v| v.as_str().map(str::to_owned)),
                        executor: args.get("executor").map(|v| v.as_str().map(str::to_owned)),
                        max_retries: args
                            .get("maxRetries")
                            .and_then(Value::as_u64)
                            .and_then(|v| u32::try_from(v).ok()),
                        retry_backoff_secs: args.get("retryBackoffSecs").map(Value::as_u64),
                        webhook_url: args
                            .get("webhookUrl")
                            .map(|v| v.as_str().map(str::to_owned)),
                        ..UpdateScheduleRequest::default()
                    };
                    let updated = self.schedules.update(id, req, now_ms)?;
                    publish_schedule_event(&self.bus, "schedule.updated", &updated);
                    serde_json::to_value(json!({ "schedule": updated })).map_err(|e| e.to_string())
                }
                "run_now" => {
                    let id = args
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "missing required 'id'".to_owned())?;
                    validate_schedule_id(id)?;
                    let queued = self.schedules.enqueue_manual_run(id, now_ms)?;
                    publish_schedule_event(&self.bus, "schedule.triggered", &queued);
                    let target = if self.schedules.has_active_client_for(&queued, now_ms) {
                        "desktop"
                    } else {
                        "qioqiod"
                    };
                    serde_json::to_value(json!({
                        "schedule": queued,
                        "dispatchedBy": target,
                    }))
                    .map_err(|e| e.to_string())
                }
                "delete" => {
                    let id = args
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "missing required 'id'".to_owned())?;
                    validate_schedule_id(id)?;
                    let prior = self.schedules.get(id).map(|(task, _)| task);
                    let deleted = self.schedules.delete(id)?;
                    if deleted
                        && let Some(task) = prior
                    {
                        publish_schedule_event(&self.bus, "schedule.deleted", &task);
                    }
                    Ok(json!({ "deleted": deleted, "id": id }))
                }
                other => Err(format!(
                    "unsupported schedule action '{other}' (expected list|history|create|update|pause|resume|delete|run_now)"
                )),
            }
        })
    }
}

fn parse_trigger_from_tool_args(
    args: &Value,
    now_ms: i64,
    tz_offset_secs: i32,
) -> Result<ScheduleTrigger, String> {
    let kind = args
        .get("triggerKind")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    match kind.as_deref() {
        Some("cron") => {
            let expr = args
                .get("cron")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing 'cron' expression for cron trigger".to_owned())?;
            let trig = ScheduleTrigger::Cron {
                expr: expr.trim().to_owned(),
            };
            trig.validate()?;
            Ok(trig)
        }
        Some("interval") => {
            let every_secs = if let Some(s) = args.get("everySecs").and_then(Value::as_u64) {
                s
            } else if let Some(raw) = args.get("interval").and_then(Value::as_str) {
                parse_relative_delay_secs(raw)?
            } else {
                return Err("missing 'everySecs' or 'interval' for interval trigger".to_owned());
            };
            let trig = ScheduleTrigger::Interval { every_secs };
            trig.validate()?;
            Ok(trig)
        }
        Some("once") => {
            let run_at_ms = if let Some(ms) = args.get("runAtMs").and_then(Value::as_i64) {
                ms
            } else if let Some(raw) = args.get("runAt").and_then(Value::as_str) {
                parse_datetime_or_delay_ms(raw, now_ms, tz_offset_secs)?
            } else {
                return Err("missing 'runAt' or 'runAtMs' for once trigger".to_owned());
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
            } else if let Some(every_secs) = args.get("everySecs").and_then(Value::as_u64) {
                let trig = ScheduleTrigger::Interval { every_secs };
                trig.validate()?;
                Ok(trig)
            } else if let Some(raw) = args.get("interval").and_then(Value::as_str) {
                let every_secs = parse_relative_delay_secs(raw)?;
                let trig = ScheduleTrigger::Interval { every_secs };
                trig.validate()?;
                Ok(trig)
            } else if let Some(raw) = args.get("runAt").and_then(Value::as_str) {
                let run_at_ms = parse_datetime_or_delay_ms(raw, now_ms, tz_offset_secs)?;
                Ok(ScheduleTrigger::Once { run_at_ms })
            } else {
                Err(
                    "specify triggerKind ('once'|'interval'|'cron') with runAt / everySecs / cron"
                        .into(),
                )
            }
        }
    }
}
