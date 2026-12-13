//! `qioqiod` 后台调度循环、并发受限无头 `qioqio-harness` 执行器与 Webhook 回调通知。

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::{
    ReportScheduleRunRequest, ScheduleRunStatus, ScheduleWorkMode, ScheduledTask,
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

    let effective_prompt = match task.work_mode {
        ScheduleWorkMode::Plan => format!(
            "[Scheduled Task: {} · Mode: Plan (read-only) — inspect and report without modifying files]\n\n{}",
            task.title, task.prompt
        ),
        ScheduleWorkMode::Act | ScheduleWorkMode::Auto => task.prompt.clone(),
    };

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

    let session_dir = task.session_dir.as_deref().map(PathBuf::from).or_else(|| {
        task.thread_id
            .as_deref()
            .map(|tid| rt.paths.home().join("desktop").join("sessions").join(tid))
    });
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

    tokio::time::timeout(Duration::from_secs(HEADLESS_RUN_TIMEOUT_SECS), read_fut)
        .await
        .map_err(|_| format!("scheduled run timed out after {HEADLESS_RUN_TIMEOUT_SECS}s"))?
}
