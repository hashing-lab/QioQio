//! `qioqiod` 后台调度循环、并发受限无头 `qioqio-harness` 执行器与 Webhook 回调通知。

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::{
    ReportScheduleRunRequest, SCHEDULE_AUTO_COMPACT_FALLBACK_TOKENS, ScheduleRunStatus,
    ScheduleSessionMode, ScheduledTask, format_scheduled_trigger_prompt,
    sanitize_schedule_thread_dir_name, schedule_auto_compact_target_tokens,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::supervisor::DaemonRuntime;

use super::{
    HEADLESS_RUN_TIMEOUT_SECS, SCHEDULE_POLL_INTERVAL_SECS, now_unix_i64, publish_schedule_event,
};

#[cfg(windows)]
const HARNESS_BIN_NAME: &str = "qioqio-harness.exe";
#[cfg(not(windows))]
const HARNESS_BIN_NAME: &str = "qioqio-harness";

/// `qioqiod` 常驻定时调度循环（ephemeral 测试模式下仅等待关机，避免干扰单测）。
pub async fn run_schedule_loop(rt: Arc<DaemonRuntime>) {
    let mut shutdown_rx = rt.shutdown_tx.subscribe();
    if rt.ephemeral {
        let _ = shutdown_rx.changed().await;
        return;
    }

    let wake = rt.schedules.wake_notify();
    let mut ticker = tokio::time::interval(Duration::from_secs(SCHEDULE_POLL_INTERVAL_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                tick_due_schedules_once(&rt);
            }
            () = wake.notified() => {
                tick_due_schedules_once(&rt);
            }
        }
    }
}

/// 执行单轮到期检查并异步派发所有非 UI 覆盖的到期/手动任务（供生产循环与集成测试共用）。
pub fn tick_due_schedules_once(rt: &Arc<DaemonRuntime>) -> usize {
    let now_ms = now_unix_i64();
    let claimed = rt.schedules.claim_due_for_daemon(now_ms);
    let count = claimed.len();
    for (task, _record) in claimed {
        publish_schedule_event(&rt.bus, "schedule.triggered", &task);
        spawn_headless_schedule_execution(Arc::clone(rt), task);
    }
    count
}

/// 异步派发单个定时任务在 `qioqiod` 后台受并发信号量保护无头运行 `qioqio-harness`。
pub fn spawn_headless_schedule_execution(rt: Arc<DaemonRuntime>, task: ScheduledTask) {
    tokio::spawn(async move {
        let Ok(_permit) = rt.schedules.run_semaphore().acquire_owned().await else {
            return;
        };
        let result = run_schedule_via_harness(&rt, &task).await;
        let finished_ms = now_unix_i64();
        let (status, summary, error) = match result {
            Ok(summary) => (ScheduleRunStatus::Succeeded, Some(summary), None),
            Err(err) => (ScheduleRunStatus::Failed, None, Some(err)),
        };
        let report = ReportScheduleRunRequest {
            status,
            run_id: task.active_run_id.clone(),
            executor: Some("qioqiod".to_owned()),
            summary: summary.clone(),
            error: error.clone(),
            finished_at_ms: Some(finished_ms),
        };
        if let Ok(updated) = rt.schedules.report_run(&task.id, report, finished_ms) {
            publish_schedule_event(&rt.bus, "schedule.completed", &updated);
            dispatch_schedule_webhook(&updated, "qioqiod", summary.as_deref(), error.as_deref());
        }
    });
}

/// 若任务配置了 `webhook_url`，非阻塞投递 JSON 完成/失败回调（5s 超时，最佳努力）。
pub fn dispatch_schedule_webhook(
    task: &ScheduledTask,
    executor: &str,
    summary: Option<&str>,
    error: Option<&str>,
) {
    let Some(url) = task.webhook_url.clone().filter(|u| !u.trim().is_empty()) else {
        return;
    };
    if let Err(err) = qioqio_contract::validate_webhook_url(&url) {
        eprintln!(
            "qioqiod schedule {}: skipping blocked webhook URL: {err}",
            task.id
        );
        return;
    }
    let payload = json!({
        "event": "schedule.completed",
        "scheduleId": task.id,
        "projectId": task.project_id,
        "threadId": task.thread_id,
        "title": task.title,
        "status": task.last_status,
        "executor": executor,
        "summary": summary,
        "error": error,
        "runCount": task.run_count,
        "retryCount": task.retry_count,
        "nextRunAtMs": task.next_run_at_ms,
        "timestampMs": now_unix_i64(),
    });
    tokio::spawn(async move {
        if let Ok(client) = wreq::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
        {
            let _ = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("User-Agent", "qioqiod-scheduler/1")
                .body(payload.to_string())
                .send()
                .await;
        }
    });
}

pub(crate) fn find_harness_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(4) {
            let candidate = dir.join(HARNESS_BIN_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(HARNESS_BIN_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn run_schedule_via_harness(
    rt: &Arc<DaemonRuntime>,
    task: &ScheduledTask,
) -> Result<String, String> {
    let (bin_override, mock_override) = rt.schedules.headless_overrides();
    let harness_bin = bin_override
        .filter(|p| p.is_file())
        .or_else(find_harness_binary)
        .ok_or_else(|| "qioqio-harness binary not found for background schedule run".to_owned())?;
    let workdir = match task.project_root.as_deref() {
        Some(path) if !path.trim().is_empty() && std::path::Path::new(path).is_dir() => PathBuf::from(path),
        Some(_) => return Err("Scheduled project directory is unavailable".to_owned()),
        None if !task.project_id.is_empty() => {
            return Err("Scheduled project directory was not specified".to_owned());
        }
        None => {
            let scratch = rt.paths.home().join("runtime").join("schedule-scratch");
            std::fs::create_dir_all(&scratch)
                .map_err(|err| format!("Schedule scratch directory unavailable: {err}"))?;
            scratch
        }
    };

    let effective_prompt = format_scheduled_trigger_prompt(
        &task.title,
        &task.prompt,
        now_unix_i64(),
        task.tz_offset_secs,
    );

    let mut cmd = Command::new(&harness_bin);
    cmd.arg("chat")
        .arg("--print")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--work-mode")
        .arg(task.work_mode.as_str())
        .arg("--workdir")
        .arg(&workdir)
        .arg("--prompt")
        .arg(&effective_prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(ref profile) = task.profile
        && !profile.trim().is_empty()
    {
        cmd.arg("--profile").arg(profile.trim());
    }
    if let Some(ref model) = task.model
        && !model.trim().is_empty()
    {
        cmd.arg("--model").arg(model.trim());
    }
    if let Some(ref provider) = task.provider
        && !provider.trim().is_empty()
    {
        cmd.arg("--provider").arg(provider.trim());
    }
    if let Some(ref executor) = task.executor
        && !executor.trim().is_empty()
    {
        cmd.arg("--executor").arg(executor.trim());
    }
    if let Some(p) = mock_override.filter(|p| p.is_file()).or_else(|| {
        std::env::var("QIOQIO_SCHEDULE_MOCK_SCRIPT")
            .ok()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| p.is_file())
    }) {
        cmd.arg("--mock-script").arg(p);
    }

    let session_dir = if task.effective_session_mode() == ScheduleSessionMode::ReuseThread {
        task.session_dir
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                task.thread_id.as_deref().map(|tid| {
                    rt.paths
                        .home()
                        .join("desktop")
                        .join("sessions")
                        .join(sanitize_schedule_thread_dir_name(tid))
                })
            })
    } else {
        None
    };
    if let Some(ref sdir) = session_dir {
        let _ = std::fs::create_dir_all(sdir);
        cmd.arg("--session-dir").arg(sdir);
        let existing_log = sdir.join("events.jsonl");
        if existing_log.is_file() {
            cmd.arg("--resume").arg(existing_log);
        }
    }

    let control_port = rt.control_port.load(std::sync::atomic::Ordering::Relaxed);
    if control_port > 0 {
        let base_url = format!("http://127.0.0.1:{control_port}");
        cmd.env("QIOQIO_GATEWAY_BASE_URL", &base_url)
            .env("QIOQIO_GATEWAY_TOKEN", &rt.token)
            .env("OPENAI_BASE_URL", format!("{base_url}/v1"))
            .env("OPENAI_API_KEY", &rt.token)
            .env("ANTHROPIC_BASE_URL", &base_url)
            .env("ANTHROPIC_API_KEY", &rt.token);
    }
    cmd.env("QIOQIO_HOME", rt.paths.home())
        .env("QIOQIO_SCHEDULE_WORK_MODE", task.work_mode.as_str());
    if !task.project_id.is_empty() {
        cmd.env("QIOQIO_SCHEDULE_PROJECT_ID", &task.project_id);
    }
    if let Some(ref tid) = task.thread_id {
        cmd.env("QIOQIO_SCHEDULE_THREAD_ID", tid);
    }
    if let Some(ref sdir) = session_dir {
        cmd.env("QIOQIO_SCHEDULE_SESSION_DIR", sdir);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning qioqio-harness: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let read_fut = async move {
        // 并发消费 stdout 与 stderr，彻底消除大 stderr 输出导致的管道死锁。
        let stdout_task = async move {
            let mut final_text = String::new();
            let mut streamed_text = String::new();
            if let Some(out) = stdout {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                        match val.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(d) = val.get("delta").and_then(Value::as_str)
                                    && streamed_text.len() < 2048
                                {
                                    streamed_text.push_str(d);
                                }
                            }
                            Some("final_result") => {
                                if let Some(text) = val
                                    .get("result")
                                    .and_then(|r| {
                                        r.get("final_output").or_else(|| r.get("final_response"))
                                    })
                                    .and_then(Value::as_str)
                                {
                                    final_text = text.to_owned();
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            (final_text, streamed_text)
        };
        let stderr_task = async move {
            let mut err_buf = String::new();
            if let Some(err) = stderr {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if err_buf.len() < 1024 {
                        if !err_buf.is_empty() {
                            err_buf.push('\n');
                        }
                        err_buf.push_str(&line);
                    }
                }
            }
            err_buf
        };

        let ((final_text, streamed_text), err_buf) = tokio::join!(stdout_task, stderr_task);
        let status = child
            .wait()
            .await
            .map_err(|e| format!("failed waiting qioqio-harness: {e}"))?;
        if status.success() {
            let raw = if !final_text.trim().is_empty() {
                final_text
            } else {
                streamed_text
            };
            let summary: String = raw.trim().chars().take(280).collect();
            Ok(if summary.is_empty() {
                "Completed".to_owned()
            } else {
                summary
            })
        } else {
            Err(if err_buf.trim().is_empty() {
                format!("qioqio-harness exited with status {:?}", status.code())
            } else {
                err_buf.trim().to_owned()
            })
        }
    };

    let run_result =
        tokio::time::timeout(Duration::from_secs(HEADLESS_RUN_TIMEOUT_SECS), read_fut)
            .await
            .map_err(|_| format!("scheduled run timed out after {HEADLESS_RUN_TIMEOUT_SECS}s"))?;

    if run_result.is_ok()
        && task.effective_session_mode() == ScheduleSessionMode::ReuseThread
        && let Some(ref sdir) = session_dir
    {
        maybe_auto_compact_headless_session(rt, task, &harness_bin, &workdir, sdir).await;
    }

    run_result
}

/// Estimates active model-context tokens from `<session_dir>/events.jsonl` strictly read-only
/// (using `EventPayload` internally-tagged `type` wire format since the latest `compaction_checkpoint`).
pub(crate) fn estimate_active_context_tokens_from_jsonl(events_path: &std::path::Path) -> Option<u64> {
    let raw = std::fs::read_to_string(events_path).ok()?;
    let mut active_chars: u64 = 0;
    let mut last_reported_tokens: u64 = 0;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(payload) = val.get("payload") else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("compaction_checkpoint") => {
                let summary_len = payload
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(|s| s.len() as u64)
                    .unwrap_or(0);
                let kept_len = payload
                    .get("kept_messages")
                    .map(|v| v.to_string().len() as u64)
                    .unwrap_or(0);
                active_chars = summary_len.saturating_add(kept_len);
                last_reported_tokens = 0;
            }
            Some("model_response") => {
                active_chars = active_chars.saturating_add(payload.to_string().len() as u64);
                if let Some(usage) = payload.get("usage") {
                    let inp = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let out = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    if inp > 0 || out > 0 {
                        last_reported_tokens = inp.saturating_add(out);
                    }
                }
            }
            Some("user_input" | "steering_inject" | "tool_result" | "external_agent_output") => {
                active_chars = active_chars.saturating_add(payload.to_string().len() as u64);
            }
            _ => {}
        }
    }
    let char_est = if active_chars > 0 {
        (active_chars / 4).max(1)
    } else {
        0
    };
    let best = last_reported_tokens.max(char_est);
    (best > 0).then_some(best)
}

async fn maybe_auto_compact_headless_session(
    rt: &Arc<DaemonRuntime>,
    task: &ScheduledTask,
    harness_bin: &std::path::Path,
    workdir: &std::path::Path,
    session_dir: &std::path::Path,
) {
    let events_path = session_dir.join("events.jsonl");
    let Some(est_tokens) = estimate_active_context_tokens_from_jsonl(&events_path) else {
        return;
    };
    let threshold = std::env::var("QIOQIO_SCHEDULE_AUTO_COMPACT_THRESHOLD")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(SCHEDULE_AUTO_COMPACT_FALLBACK_TOKENS);
    if est_tokens < threshold {
        return;
    }
    let target_tokens = schedule_auto_compact_target_tokens(threshold);
    let request_id = format!(
        "auto-sched-{}",
        task.active_run_id
            .as_deref()
            .unwrap_or(task.id.as_str())
    );
    let mut cmd = Command::new(harness_bin);
    cmd.arg("compact")
        .arg("--session-dir")
        .arg(session_dir)
        .arg("--workdir")
        .arg(workdir)
        .arg("--target-tokens")
        .arg(target_tokens.to_string())
        .arg("--request-id")
        .arg(&request_id)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("QIOQIO_HOME", rt.paths.home());

    let control_port = rt.control_port.load(std::sync::atomic::Ordering::Relaxed);
    if control_port > 0 {
        let base_url = format!("http://127.0.0.1:{control_port}");
        cmd.env("QIOQIO_GATEWAY_BASE_URL", &base_url)
            .env("QIOQIO_GATEWAY_TOKEN", &rt.token)
            .env("OPENAI_BASE_URL", format!("{base_url}/v1"))
            .env("OPENAI_API_KEY", &rt.token)
            .env("ANTHROPIC_BASE_URL", &base_url)
            .env("ANTHROPIC_API_KEY", &rt.token);
    }

    if let Ok(output) = tokio::time::timeout(Duration::from_secs(60), cmd.output()).await
        && let Ok(out) = output
        && !out.status.success()
    {
        let err = String::from_utf8_lossy(&out.stderr);
        eprintln!(
            "qioqiod schedule auto-compact skipped for {} ({}): {}",
            task.id,
            session_dir.display(),
            err.trim()
        );
    }
}
