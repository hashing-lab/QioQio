//! Soft-timeout auto-detach (`bash_pty` -> `MuxSessionManager`) and automatic
//! tail-only background job status projection.
//!
//! When a `bash_pty` command exceeds `sync_detach_ms` (or is launched with
//! `background: true`), instead of killing the process or blocking the agent
//! brain for hundreds of seconds, the live PTY session is promoted into
//! `MuxSessionManager::builtin_sessions` (`bg_<n>`). Subsequent `before_model`
//! hooks push a compact `[Background Jobs]` status summary at the message tail
//! (zero static KV-cache prefix impact).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{ToolError, ToolsResult};

use super::builtin::spawn_builtin_shell_session;
use super::{MuxSessionManager, now_ms};

static BG_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

fn pinned_background_pids() -> &'static StdMutex<HashSet<u32>> {
    static PINNED: OnceLock<StdMutex<HashSet<u32>>> = OnceLock::new();
    PINNED.get_or_init(|| StdMutex::new(HashSet::new()))
}

/// Exempts a persistent background process PID (and its enclosing `bg_*` session) from the
/// `background_job_max_wall_secs` reaper until unpinned on teardown.
pub fn pin_persistent_background_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    if let Ok(mut guard) = pinned_background_pids().lock() {
        guard.insert(pid);
    }
}

/// Removes a previously pinned persistent background process PID.
pub fn unpin_persistent_background_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    if let Ok(mut guard) = pinned_background_pids().lock() {
        guard.remove(&pid);
    }
}

#[cfg(target_os = "linux")]
fn pid_is_descendant_of(mut pid: u32, ancestor: u32) -> bool {
    for _ in 0..8 {
        if pid == ancestor {
            return true;
        }
        if pid <= 1 {
            return false;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(rparen) = stat.rfind(')') else {
            return false;
        };
        let Some(ppid) = stat[rparen + 1..]
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return false;
        };
        if ppid == pid {
            return false;
        }
        pid = ppid;
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn pid_is_descendant_of(pid: u32, ancestor: u32) -> bool {
    pid == ancestor
}

fn is_session_pid_pinned(root_pid: u32) -> bool {
    let snapshot: Vec<u32> = pinned_background_pids()
        .lock()
        .map(|g| g.iter().copied().collect())
        .unwrap_or_default();
    snapshot
        .into_iter()
        .any(|pinned| pinned == root_pid || pid_is_descendant_of(pinned, root_pid))
}

const POLL_TICK_MS: u64 = 25;
const EXPLICIT_BG_SETTLE_MS: u64 = 150;
const READER_DRAIN_TIMEOUT_MS: u64 = 200;
const MAX_RETAINED_FINISHED_BG_JOBS: usize = 8;
const MAX_GLOBAL_FINISHED_BG_JOBS: usize = 24;
const FINISHED_BG_TTL_MS: u64 = 600_000;

/// Scenario-configurable parameters governing `bash_pty` auto-detach behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDetachConfig {
    /// Soft synchronous wait limit in ms before detaching a still-running command (`0` = disabled).
    pub sync_detach_ms: u64,
    /// Maximum concurrent running background `bg_*` jobs allowed per session.
    pub max_background_jobs: usize,
    /// Wall-clock safety cap (seconds) for auto-detached background jobs before reaping.
    pub background_job_max_wall_secs: u64,
}

impl Default for AutoDetachConfig {
    fn default() -> Self {
        Self {
            sync_detach_ms: 0,
            max_background_jobs: 4,
            background_job_max_wall_secs: 300,
        }
    }
}

/// Structured snapshot of a managed background job or mux session for UI inspection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundJobSnapshot {
    pub id: String,
    pub command: String,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub last_line: String,
    pub is_auto_background: bool,
}

/// Result of running a `bash_pty` command through the detachable PTY runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BashRunOrDetach {
    Completed {
        exit_code: i32,
        output: String,
        duration_ms: u64,
        truncated: bool,
        timed_out: bool,
        cancelled: bool,
    },
    Detached {
        session_id: String,
        initial_output: String,
        elapsed_ms: u64,
        explicit_background: bool,
    },
}

pub(super) use qioqio_sandbox::should_strip_secret_env_key;

/// Validates caller-supplied `env` overrides on `bash_pty` and `mux_session`, rejecting
/// malformed keys and harness/benchmark control prefixes (`QIOQIO_*`, `TSEC_*`, `BENCHMARK_*`)
/// while permitting legitimate debugging/tunnel variables (`LD_PRELOAD`, `HTTP_PROXY`, etc.).
pub fn validate_tool_env_overrides(tool: &str, env: &BTreeMap<String, String>) -> ToolsResult<()> {
    for (k, v) in env {
        if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
            return Err(ToolError::InvalidInput {
                tool: tool.to_owned(),
                message: format!("invalid environment variable entry '{k}'"),
            });
        }
        let u = k.to_ascii_uppercase();
        if u.starts_with("QIOQIO_") || u.starts_with("TSEC_") || u.starts_with("BENCHMARK_") {
            return Err(ToolError::InvalidInput {
                tool: tool.to_owned(),
                message: format!(
                    "overriding harness/runtime control variable '{k}' via tool env is forbidden"
                ),
            });
        }
    }
    Ok(())
}

fn build_sanitized_bash_env(extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| !should_strip_secret_env_key(k))
        .collect();
    for (k, v) in extra {
        if !should_strip_secret_env_key(k) {
            env.insert(k.clone(), v.clone());
        }
    }
    env
}

fn compact_cmd_preview(cmd: &str, max_chars: usize) -> String {
    let one_line: String = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        one_line
    } else {
        let head: String = one_line.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{head}...")
    }
}

impl MuxSessionManager {
    /// Reaps any auto-background sessions whose `max_wall_secs` safety cap has expired,
    /// and returns the count of currently running auto-background jobs matching `owner_session`
    /// (`None` counts all auto-background jobs; `Some(owner)` counts jobs owned by `owner`).
    async fn reap_expired_background_jobs_for_session(&self, owner_session: Option<&str>) -> usize {
        let now = now_ms();
        let mut to_reap = Vec::new();
        let mut active_bg = 0usize;
        {
            let mut sessions = self.builtin_sessions.lock().await;
            let mut stale_finished: Vec<(u64, String)> = Vec::new();
            let mut expired_finished_ids: Vec<String> = Vec::new();
            for (id, sess) in sessions.iter_mut() {
                if !sess.is_auto_background {
                    continue;
                }
                if sess.check_alive() {
                    let elapsed_secs = now.saturating_sub(sess.info.created_at_ms) / 1000;
                    let pinned = sess.process_pid().is_some_and(is_session_pid_pinned);
                    if !pinned
                        && let Some(cap) = sess.max_wall_secs
                        && cap > 0
                        && elapsed_secs >= cap
                    {
                        sess.exit_code = Some(124);
                        sess.finished_at_ms = Some(now);
                        sess.done_notified = false;
                        to_reap.push(sess.detach_handles_for_reap());
                    } else if owner_session.is_none_or(|o| sess.owner_session.as_deref() == Some(o))
                    {
                        active_bg += 1;
                    }
                } else {
                    let fin_ts = sess.finished_at_ms.unwrap_or(sess.info.created_at_ms);
                    if now.saturating_sub(fin_ts) >= FINISHED_BG_TTL_MS {
                        expired_finished_ids.push(id.clone());
                    } else {
                        stale_finished.push((fin_ts, id.clone()));
                    }
                }
            }
            for id in expired_finished_ids {
                sessions.remove(&id);
            }
            if stale_finished.len() > MAX_GLOBAL_FINISHED_BG_JOBS {
                stale_finished.sort_by_key(|(ts, _)| *ts);
                let drop_n = stale_finished.len() - MAX_GLOBAL_FINISHED_BG_JOBS;
                for (_, id) in stale_finished.into_iter().take(drop_n) {
                    sessions.remove(&id);
                }
            }
        }
        for handles in to_reap {
            handles.teardown().await;
        }
        active_bg
    }

    /// Executes `bash -c <command>` in a detachable PTY (unscoped owner for legacy callers).
    #[allow(clippy::too_many_arguments)]
    pub async fn run_or_detach_bash(
        &self,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        timeout_ms: u64,
        max_output_bytes: usize,
        explicit_background: bool,
        detach_cfg: AutoDetachConfig,
        cancel: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> ToolsResult<BashRunOrDetach> {
        self.run_or_detach_bash_for_session(
            command,
            cwd,
            env,
            timeout_ms,
            max_output_bytes,
            explicit_background,
            detach_cfg,
            cancel,
            None,
        )
        .await
    }

    /// Executes `bash -c <command>` in a detachable PTY tagged with `owner_session`.
    ///
    /// - Fast commands exiting within `detach_cfg.sync_detach_ms` return synchronously with
    ///   full raw output and clean teardown (no session left behind).
    /// - Commands still running at `sync_detach_ms` (or launched with `explicit_background = true`)
    ///   are promoted into `self.builtin_sessions` (`bg_<n>`) without killing the child process.
    /// - When `owner_session` is `Some(sid)`, both `max_background_jobs` enforcement and
    ///   `background_status_projection_for_session` stay strictly scoped to `sid`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_or_detach_bash_for_session(
        &self,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        timeout_ms: u64,
        max_output_bytes: usize,
        explicit_background: bool,
        detach_cfg: AutoDetachConfig,
        cancel: Option<tokio::sync::watch::Receiver<bool>>,
        owner_session: Option<&str>,
    ) -> ToolsResult<BashRunOrDetach> {
        let max_bg = detach_cfg.max_background_jobs.max(1);
        let active_bg = self
            .reap_expired_background_jobs_for_session(owner_session)
            .await;
        if explicit_background && active_bg >= max_bg {
            return Err(ToolError::Conflict {
                tool: "bash_pty".to_owned(),
                message: format!(
                    "background job limit reached ({active_bg}/{max_bg} running); inspect or kill an existing bg_* session via mux_session first"
                ),
            });
        }

        let seq = BG_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("bg_{seq}");
        let sanitized_env = build_sanitized_bash_env(env);
        let start = Instant::now();
        let mut sess = spawn_builtin_shell_session(
            &session_id,
            command,
            cwd,
            &sanitized_env,
            &self.config,
            true,
        )?;

        let mut detach_deadline_ms: Option<u64> = if explicit_background {
            Some(EXPLICIT_BG_SETTLE_MS.min(timeout_ms))
        } else if detach_cfg.sync_detach_ms > 0
            && timeout_ms > detach_cfg.sync_detach_ms
            && active_bg < max_bg
        {
            Some(detach_cfg.sync_detach_ms)
        } else {
            None
        };

        loop {
            if !sess.check_alive() {
                let mut tasks = std::mem::take(&mut sess.reader_tasks);
                let _ = tokio::time::timeout(
                    Duration::from_millis(READER_DRAIN_TIMEOUT_MS),
                    async {
                        for task in &mut tasks {
                            let _ = task.await;
                        }
                    },
                )
                .await;
                for task in tasks {
                    task.abort();
                }
                let (output, truncated) = sess
                    .output
                    .lock()
                    .map(|g| g.raw_text_capped(max_output_bytes))
                    .unwrap_or_else(|_| (String::new(), false));
                let exit_code = sess.exit_code.unwrap_or(0);
                sess.writer = None;
                drop(sess);
                return Ok(BashRunOrDetach::Completed {
                    exit_code,
                    output,
                    duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                    truncated,
                    timed_out: false,
                    cancelled: false,
                });
            }

            if cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
                let (output, truncated) = sess
                    .output
                    .lock()
                    .map(|g| g.raw_text_capped(max_output_bytes))
                    .unwrap_or_else(|_| (String::new(), false));
                sess.kill().await;
                return Ok(BashRunOrDetach::Completed {
                    exit_code: 130,
                    output,
                    duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                    truncated,
                    timed_out: false,
                    cancelled: true,
                });
            }

            let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            if !explicit_background && elapsed_ms >= timeout_ms {
                let (output, truncated) = sess
                    .output
                    .lock()
                    .map(|g| g.raw_text_capped(max_output_bytes))
                    .unwrap_or_else(|_| (String::new(), false));
                sess.kill().await;
                return Ok(BashRunOrDetach::Completed {
                    exit_code: 124,
                    output,
                    duration_ms: elapsed_ms,
                    truncated,
                    timed_out: true,
                    cancelled: false,
                });
            }

            if let Some(soft_ms) = detach_deadline_ms
                && elapsed_ms >= soft_ms
            {
                let mut cur_active = 0usize;
                let mut sessions = self.builtin_sessions.lock().await;
                for existing in sessions.values_mut() {
                    if existing.is_auto_background
                        && existing.check_alive()
                        && owner_session
                            .is_none_or(|o| existing.owner_session.as_deref() == Some(o))
                    {
                        cur_active += 1;
                    }
                }
                if cur_active < max_bg {
                    let initial_output = sess
                        .output
                        .lock()
                        .map(|g| g.raw_text_tail_capped(max_output_bytes.min(8_192)).0)
                        .unwrap_or_default();
                    let wall_cap = detach_cfg
                        .background_job_max_wall_secs
                        .max(timeout_ms.div_ceil(1000))
                        .max(30);
                    sess.is_auto_background = true;
                    sess.max_wall_secs = Some(wall_cap);
                    sess.done_notified = false;
                    sess.owner_session = owner_session.map(str::to_owned);
                    sessions.insert(session_id.clone(), sess);
                    drop(sessions);
                    return Ok(BashRunOrDetach::Detached {
                        session_id,
                        initial_output,
                        elapsed_ms,
                        explicit_background,
                    });
                }
                drop(sessions);
                if explicit_background {
                    sess.kill().await;
                    return Err(ToolError::Conflict {
                        tool: "bash_pty".to_owned(),
                        message: format!(
                            "background job limit reached ({cur_active}/{max_bg} running); inspect or kill an existing bg_* session via mux_session first"
                        ),
                    });
                }
                // Quota filled concurrently during sync wait; continue waiting synchronously up to `timeout_ms`.
                detach_deadline_ms = None;
            }

            if elapsed_ms >= timeout_ms {
                let (output, truncated) = sess
                    .output
                    .lock()
                    .map(|g| g.raw_text_capped(max_output_bytes))
                    .unwrap_or_else(|_| (String::new(), false));
                sess.kill().await;
                return Ok(BashRunOrDetach::Completed {
                    exit_code: 124,
                    output,
                    duration_ms: elapsed_ms,
                    truncated,
                    timed_out: true,
                    cancelled: false,
                });
            }

            tokio::time::sleep(Duration::from_millis(POLL_TICK_MS)).await;
        }
    }

    /// Returns a concise tail-only `[Background Jobs]` status summary across all
    /// auto-detached jobs managed by this `MuxSessionManager`.
    pub async fn background_status_projection(&self) -> Option<String> {
        self.background_status_projection_for_session(None).await
    }

    /// Returns a concise tail-only `[Background Jobs]` status summary scoped to
    /// `owner_session` (when `Some(sid)`, only projects and marks `done_notified`
    /// on jobs owned by `sid` or legacy unscoped jobs with `owner_session == None`).
    pub async fn background_status_projection_for_session(
        &self,
        owner_session: Option<&str>,
    ) -> Option<String> {
        let _ = self
            .reap_expired_background_jobs_for_session(owner_session)
            .await;
        let now = now_ms();
        let mut lines = Vec::new();

        {
            let mut sessions = self.builtin_sessions.lock().await;
            let mut finished_notified_ids: Vec<(u64, String)> = Vec::new();
            for (id, sess) in sessions.iter_mut() {
                if !sess.is_auto_background {
                    continue;
                }
                if let Some(owner) = owner_session
                    && let Some(job_owner) = sess.owner_session.as_deref()
                    && job_owner != owner
                {
                    continue;
                }
                let was_alive = sess.info.alive;
                let alive = sess.check_alive();
                if was_alive && !alive && !sess.reader_tasks.is_empty() {
                    // Briefly yield/drain output readers so final lines are captured before DONE.
                    let tasks = std::mem::take(&mut sess.reader_tasks);
                    for mut task in tasks {
                        if tokio::time::timeout(Duration::from_millis(40), &mut task)
                            .await
                            .is_err()
                        {
                            task.abort();
                        }
                    }
                }
                let cmd_preview = compact_cmd_preview(&sess.info.command, 56);
                let tail = sess
                    .output
                    .lock()
                    .map(|g| g.last_non_empty_line(96))
                    .unwrap_or_default();
                if alive {
                    const RUNNING_HEARTBEAT_MS: u64 = 60_000;
                    let first_projection = sess.last_projected_tail.is_none();
                    let tail_changed = sess.last_projected_tail.as_deref() != Some(tail.as_str());
                    let heartbeat_due =
                        now.saturating_sub(sess.last_projected_at_ms) >= RUNNING_HEARTBEAT_MS;
                    if first_projection || tail_changed || heartbeat_due {
                        sess.last_projected_tail = Some(tail.clone());
                        sess.last_projected_at_ms = now;
                        let elapsed_s = now.saturating_sub(sess.info.created_at_ms) / 1000;
                        if tail.is_empty() {
                            lines.push(format!("- {id} (`{cmd_preview}`): RUNNING ({elapsed_s}s)"));
                        } else {
                            lines.push(format!(
                                "- {id} (`{cmd_preview}`): RUNNING ({elapsed_s}s) | last=\"{tail}\""
                            ));
                        }
                    }
                } else if !sess.done_notified {
                    let dur_s = sess
                        .finished_at_ms
                        .unwrap_or(now)
                        .saturating_sub(sess.info.created_at_ms)
                        / 1000;
                    let code = sess.exit_code.unwrap_or(0);
                    sess.done_notified = true;
                    if tail.is_empty() {
                        lines.push(format!(
                            "- {id} (`{cmd_preview}`): DONE exit={code} ({dur_s}s) — inspect via mux_session(capture_pane, session_id=\"{id}\")"
                        ));
                    } else {
                        lines.push(format!(
                            "- {id} (`{cmd_preview}`): DONE exit={code} ({dur_s}s) | last=\"{tail}\" — inspect via mux_session(capture_pane, session_id=\"{id}\")"
                        ));
                    }
                } else {
                    finished_notified_ids.push((sess.finished_at_ms.unwrap_or(0), id.clone()));
                }
            }
            if finished_notified_ids.len() > MAX_RETAINED_FINISHED_BG_JOBS {
                finished_notified_ids.sort_by_key(|(ts, _)| *ts);
                let drop_count = finished_notified_ids.len() - MAX_RETAINED_FINISHED_BG_JOBS;
                for (_, old_id) in finished_notified_ids.into_iter().take(drop_count) {
                    sessions.remove(&old_id);
                }
            }
        }

        if lines.is_empty() {
            None
        } else {
            Some(format!("[Background Jobs]\n{}", lines.join("\n")))
        }
    }

    /// Returns a structured, read-only snapshot of all managed background jobs and mux sessions
    /// visible to `owner_session` (newest first, running before finished).
    pub async fn list_background_jobs_for_session(
        &self,
        owner_session: Option<&str>,
    ) -> Vec<BackgroundJobSnapshot> {
        let _ = self
            .reap_expired_background_jobs_for_session(owner_session)
            .await;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        {
            let mut sessions = self.builtin_sessions.lock().await;
            for (id, sess) in sessions.iter_mut() {
                if let Some(owner) = owner_session
                    && let Some(job_owner) = sess.owner_session.as_deref()
                    && job_owner != owner
                {
                    continue;
                }
                let alive = sess.check_alive();
                let last_line = sess
                    .output
                    .lock()
                    .map(|g| g.last_non_empty_line(140))
                    .unwrap_or_default();
                seen.insert(id.clone());
                out.push(BackgroundJobSnapshot {
                    id: id.clone(),
                    command: sess.info.command.clone(),
                    alive,
                    exit_code: sess.exit_code,
                    created_at_ms: sess.info.created_at_ms,
                    finished_at_ms: sess.finished_at_ms,
                    last_line,
                    is_auto_background: sess.is_auto_background,
                });
            }
        }
        if let Ok(external) = self.list_sessions_for_session(owner_session).await {
            for info in external {
                if seen.insert(info.id.clone()) {
                    out.push(BackgroundJobSnapshot {
                        id: info.id,
                        command: info.command,
                        alive: info.alive,
                        exit_code: None,
                        created_at_ms: info.created_at_ms,
                        finished_at_ms: None,
                        last_line: String::new(),
                        is_auto_background: false,
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            b.alive
                .cmp(&a.alive)
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }
}

#[cfg(test)]
mod secret_env_tests {
    use super::should_strip_secret_env_key;

    #[test]
    fn strips_multi_key_pools_and_role_specific_llm_secrets_but_keeps_runtime_paths() {
        for secret in [
            "QIOQIO_LLM_KEY",
            "QIOQIO_LLM_KEYS",
            "QIOQIO_LLM_FALLBACK_KEYS",
            "QIOQIO_LLM_LAST_RESORT_KEYS",
            "QIOQIO_SYNTH_LLM_KEY",
            "QIOQIO_SYNTH_LLM_KEYS",
            "QIOQIO_SUPERVISOR_LLM_KEY",
            "QIOQIO_SUPERVISOR_LLM_KEYS",
            "QIOQIO_DEEP_REPLAN_LLM_KEY",
            "QIOQIO_COUNCIL_1_LLM_KEY",
            "QIOQIO_COUNCIL_2_LLM_KEYS",
            "QIOQIO_SEARCH_BIGMODEL_API_KEY",
            "QIOQIO_SEARCH_DEEPSEEK_API_KEY",
            "QIOQIO_GATEWAY_TOKEN",
            "QIOQIO_DAEMON_TOKEN",
            "QIOQIO_TURN_SECRET",
            "QIOQIO_KEYCHAIN_FILE",
            "TSEC_SUPERVISOR_LLM_KEYS",
            "TSEC_MCP_BRIDGE_TOKEN",
            "TSEC_TOKEN",
            "BENCHMARK_TOKEN",
            "ANTHROPIC_API_KEY",
            "BIGMODEL_API_KEY",
            "ZHIPU_API_KEY",
            "TAVILY_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
        ] {
            assert!(
                should_strip_secret_env_key(secret),
                "expected secret env key '{secret}' to be stripped"
            );
        }
        for safe in [
            "QIOQIO_SHARED_WORKSPACE",
            "QIOQIO_ARTIFACTS_DIR",
            "QIOQIO_FRONTIER_SINK",
            "QIOQIO_LLM_MODEL",
            "TSEC_LOCAL_SUBMIT_NONCE",
            "TSEC_LOCAL_SUBMIT_URL",
            "TSEC_CURRENT_ROUND",
            "TSEC_OFFLINE",
            "LD_PRELOAD",
            "HTTP_PROXY",
            "TMPDIR",
            "PATH",
        ] {
            assert!(
                !should_strip_secret_env_key(safe),
                "expected non-secret env var '{safe}' to stay visible"
            );
        }
    }
}
