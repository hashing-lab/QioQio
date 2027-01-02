//! `qioqiod` 后台调度循环、并发受限无头 `qioqio-harness` 执行器与 Webhook 回调通知。

use std::io::BufRead as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::{
    ReportScheduleRunRequest, SCHEDULE_AUTO_COMPACT_FALLBACK_TOKENS, ScheduleRunStatus,
    ScheduleSessionMode, ScheduledTask, format_scheduled_trigger_prompt, is_forbidden_webhook_ip,
    sanitize_schedule_thread_dir_name, schedule_auto_compact_target_tokens,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::JoinSet;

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
    let mut active_runs: JoinSet<()> = JoinSet::new();
    loop {
        while active_runs.try_join_next().is_some() {}
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                tick_due_schedules_into(&rt, &mut active_runs);
            }
            () = wake.notified() => {
                tick_due_schedules_into(&rt, &mut active_runs);
            }
        }
    }
    // Give in-flight headless runs a bounded grace window to receive SIGTERM & finalize reports.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while active_runs.join_next().await.is_some() {}
    })
    .await;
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

fn tick_due_schedules_into(rt: &Arc<DaemonRuntime>, active_runs: &mut JoinSet<()>) -> usize {
    let now_ms = now_unix_i64();
    let claimed = rt.schedules.claim_due_for_daemon(now_ms);
    let count = claimed.len();
    for (task, _record) in claimed {
        publish_schedule_event(&rt.bus, "schedule.triggered", &task);
        let rt_clone = Arc::clone(rt);
        active_runs.spawn(async move {
            execute_claimed_headless_schedule(rt_clone, task).await;
        });
    }
    count
}

/// 异步派发单个定时任务在 `qioqiod` 后台受并发信号量保护无头运行 `qioqio-harness`。
pub fn spawn_headless_schedule_execution(rt: Arc<DaemonRuntime>, task: ScheduledTask) {
    tokio::spawn(async move {
        execute_claimed_headless_schedule(rt, task).await;
    });
}

async fn execute_claimed_headless_schedule(rt: Arc<DaemonRuntime>, task: ScheduledTask) {
    let Ok(_permit) = rt.schedules.run_semaphore().acquire_owned().await else {
        return;
    };
    if let Some(ref rid) = task.active_run_id
        && !rt.schedules.is_run_still_active(&task.id, rid)
    {
        return;
    }
    let result = run_schedule_via_harness(&rt, &task).await;
    let finished_ms = now_unix_i64();
    let token_opt = (!rt.token.trim().is_empty()).then_some(rt.token.as_str());
    let (status, summary, error) = match result {
        Ok(summary) => (
            ScheduleRunStatus::Succeeded,
            Some(redact_schedule_text(&summary, token_opt)),
            None,
        ),
        Err(err) => (
            ScheduleRunStatus::Failed,
            None,
            Some(redact_schedule_text(&err, token_opt)),
        ),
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
        let control_port = rt.control_port.load(std::sync::atomic::Ordering::Relaxed);
        dispatch_schedule_webhook_with_port(
            &updated,
            "qioqiod",
            summary.as_deref(),
            error.as_deref(),
            (control_port > 0).then_some(control_port),
        );
    }
}

/// 脱敏定时任务落盘摘要/错误信息与 Webhook 负载中的网关令牌和常见凭据模式。
pub(crate) fn redact_schedule_text(raw: &str, runtime_token: Option<&str>) -> String {
    let mut out = raw.to_owned();
    if let Some(tok) = runtime_token
        && tok.len() >= 8
    {
        out = out.replace(tok, "[REDACTED]");
    }
    for prefix in [
        "Bearer ",
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ghp_",
        "gho_",
        "glpat-",
        "xoxb-",
        "xoxp-",
    ] {
        let mut start = 0usize;
        while let Some(rel) = out[start..].find(prefix) {
            let abs = start + rel + prefix.len();
            let end = out[abs..]
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
                })
                .map_or(out.len(), |i| abs + i);
            if end.saturating_sub(abs) >= 8 {
                out.replace_range(abs..end, "[REDACTED]");
                start = abs + "[REDACTED]".len();
            } else {
                start = abs;
            }
        }
    }
    out
}

fn parse_webhook_host_port(url: &str) -> Result<(String, u16), String> {
    let trimmed = url.trim();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else {
        return Err("webhookUrl must start with http:// or https://".to_owned());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp)
        .trim();
    if let Some(after) = host_port.strip_prefix('[') {
        let Some((host, tail)) = after.split_once(']') else {
            return Err("webhookUrl has malformed IPv6 host".to_owned());
        };
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| "webhookUrl has invalid port".to_owned())?
        } else {
            default_port
        };
        Ok((host.to_owned(), port))
    } else if let Some((host, p)) = host_port.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| "webhookUrl has invalid port".to_owned())?;
        Ok((host.to_owned(), port))
    } else {
        Ok((host_port.to_owned(), default_port))
    }
}

/// 若任务配置了 `webhook_url`，非阻塞投递 JSON 完成/失败回调（5s 超时，禁重定向与代理，DNS 校验）。
pub fn dispatch_schedule_webhook(
    task: &ScheduledTask,
    executor: &str,
    summary: Option<&str>,
    error: Option<&str>,
) {
    dispatch_schedule_webhook_with_port(task, executor, summary, error, None);
}

/// 带 `qioqiod` 控制端口自调用阻断的 Webhook 投递入口。
pub fn dispatch_schedule_webhook_with_port(
    task: &ScheduledTask,
    executor: &str,
    summary: Option<&str>,
    error: Option<&str>,
    blocked_control_port: Option<u16>,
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
    let Ok((host, port)) = parse_webhook_host_port(&url) else {
        return;
    };
    let safe_summary = summary.map(|s| redact_schedule_text(s, None));
    let safe_error = error.map(|s| redact_schedule_text(s, None));
    let task_id = task.id.clone();
    let payload = json!({
        "event": "schedule.completed",
        "scheduleId": task.id,
        "projectId": task.project_id,
        "threadId": task.thread_id,
        "title": task.title,
        "status": task.last_status,
        "executor": executor,
        "summary": safe_summary,
        "error": safe_error,
        "runCount": task.run_count,
        "retryCount": task.retry_count,
        "nextRunAtMs": task.next_run_at_ms,
        "timestampMs": now_unix_i64(),
    });
    tokio::spawn(async move {
        let resolved = match tokio::net::lookup_host((host.as_str(), port)).await {
            Ok(addrs) => addrs.collect::<Vec<_>>(),
            Err(err) => {
                eprintln!("qioqiod schedule {task_id}: webhook DNS lookup failed: {err}");
                return;
            }
        };
        if resolved.is_empty() {
            return;
        }
        for addr in &resolved {
            let ip = addr.ip();
            if is_forbidden_webhook_ip(ip) {
                eprintln!("qioqiod schedule {task_id}: blocked webhook resolved IP {ip}");
                return;
            }
            if ip.is_loopback() && blocked_control_port == Some(port) {
                eprintln!(
                    "qioqiod schedule {task_id}: blocked webhook targeting control port {port}"
                );
                return;
            }
        }
        if let Ok(client) = wreq::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(wreq::redirect::Policy::none())
            .no_proxy()
            .build()
            && let Err(err) = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("User-Agent", "qioqiod-scheduler/1")
                .body(payload.to_string())
                .send()
                .await
        {
            eprintln!("qioqiod schedule {task_id}: webhook delivery failed: {err}");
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
    #[cfg(unix)]
    cmd.process_group(0);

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

    let child_pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_handle = tokio::spawn(async move {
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
    });
    let stderr_handle = tokio::spawn(async move {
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
    });

    let mut shutdown_rx = rt.shutdown_tx.subscribe();
    let run_result = tokio::select! {
        status_res = child.wait() => {
            let (final_text, streamed_text) = stdout_handle.await.unwrap_or_default();
            let err_buf = stderr_handle.await.unwrap_or_default();
            let status = status_res.map_err(|e| format!("failed waiting qioqio-harness: {e}"))?;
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
        }
        () = tokio::time::sleep(Duration::from_secs(HEADLESS_RUN_TIMEOUT_SECS)) => {
            terminate_schedule_process_group(&mut child, child_pid).await;
            stdout_handle.abort();
            stderr_handle.abort();
            Err(format!("scheduled run timed out after {HEADLESS_RUN_TIMEOUT_SECS}s"))
        }
        changed = shutdown_rx.changed() => {
            if changed.is_ok() && !*shutdown_rx.borrow() {
                // Spurious wakeup without shutdown flag; fall back to waiting.
                let status = child.wait().await.map_err(|e| format!("failed waiting qioqio-harness: {e}"))?;
                let (final_text, streamed_text) = stdout_handle.await.unwrap_or_default();
                let err_buf = stderr_handle.await.unwrap_or_default();
                if status.success() {
                    let raw = if !final_text.trim().is_empty() { final_text } else { streamed_text };
                    let summary: String = raw.trim().chars().take(280).collect();
                    Ok(if summary.is_empty() { "Completed".to_owned() } else { summary })
                } else {
                    Err(if err_buf.trim().is_empty() {
                        format!("qioqio-harness exited with status {:?}", status.code())
                    } else {
                        err_buf.trim().to_owned()
                    })
                }
            } else {
                terminate_schedule_process_group(&mut child, child_pid).await;
                stdout_handle.abort();
                stderr_handle.abort();
                Err("scheduled run interrupted by daemon shutdown".to_owned())
            }
        }
    };

    if run_result.is_ok()
        && task.effective_session_mode() == ScheduleSessionMode::ReuseThread
        && let Some(ref sdir) = session_dir
    {
        maybe_auto_compact_headless_session(rt, task, &harness_bin, &workdir, sdir).await;
    }

    run_result
}

async fn terminate_schedule_process_group(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        let pgid = format!("-{p}");
        let _ = std::process::Command::new("kill")
            .args(["-TERM", "--", &pgid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_ok()
        {
            return;
        }
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &pgid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

/// Estimates active model-context tokens from `<session_dir>/events.jsonl` strictly read-only
/// via streaming `BufReader` (without loading full files or re-serializing payloads).
pub(crate) fn estimate_active_context_tokens_from_jsonl(
    events_path: &std::path::Path,
) -> Option<u64> {
    let file = std::fs::File::open(events_path).ok()?;
    let reader = std::io::BufReader::new(file);
    let mut active_chars: u64 = 0;
    let mut last_reported_tokens: u64 = 0;
    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line_len = trimmed.len() as u64;
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(payload) = val.get("payload") else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("compaction_checkpoint") => {
                active_chars = line_len;
                last_reported_tokens = 0;
            }
            Some("model_response") => {
                active_chars = active_chars.saturating_add(line_len);
                if let Some(usage) = payload.get("usage") {
                    let inp = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let out = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    if inp > 0 || out > 0 {
                        last_reported_tokens = inp.saturating_add(out);
                    }
                }
            }
            Some("user_input" | "steering_inject" | "tool_result" | "external_agent_output") => {
                active_chars = active_chars.saturating_add(line_len);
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
    let Some(est_tokens) = tokio::task::spawn_blocking(move || {
        estimate_active_context_tokens_from_jsonl(&events_path)
    })
    .await
    .ok()
    .flatten() else {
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
