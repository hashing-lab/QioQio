//! `qioqiod` 权威定时任务（Schedule）存储、后台调度器与 MCP 工具处理器。
//!
//! 职责与安全边界：
//! - 持久化至 `<home>/config/schedules.json`（0600 原子写）；
//! - 提供单写防重认领协议：Desktop 在线时通过 `/api/schedules/client-lease` 认领活跃工作区的到期任务，
//!   在 UI 会话内实时流式/排队执行并回写结果；无在线 UI 时由 `qioqiod` 后台无头调用 `qioqio-harness` 执行；
//! - 启动期自动执行防惊群过期校准（超 5 分钟未执行标记 `Missed` 并推进至下次未来触发时间）；
//! - 同步注册 `qioqio.schedule.manage` 到 `ToolRuntime`，供外部 ACP / MCP Agent 通过 `/api/mcp` 调用。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_contract::{
    ClientLeaseRequest, ClientLeaseResponse, CreateScheduleRequest, MAX_SCHEDULED_TASKS,
    MISSED_RUN_GRACE_MS, ReportScheduleRunRequest, RuntimeEventScope, RuntimeEventSource,
    ScheduleRunRecord, ScheduleRunStatus, ScheduleTrigger, ScheduleWorkMode, ScheduledTask,
    SchedulesSnapshot, UpdateScheduleRequest, compute_next_run_ms, parse_datetime_or_delay_ms,
    parse_relative_delay_secs,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::events::{EventBus, now_unix_ms};
use crate::paths::write_private_atomic;
use crate::supervisor::DaemonRuntime;
use crate::tool_runtime::{ToolContext, ToolFuture, ToolHandler};

const SCHEDULES_DOC_VERSION: u32 = 1;
const MAX_RECENT_RUNS: usize = 100;
const SCHEDULE_POLL_INTERVAL_SECS: u64 = 5;
const HEADLESS_RUN_TIMEOUT_SECS: u64 = 600;
const MIN_LEASE_TTL_MS: u64 = 5_000;
const MAX_LEASE_TTL_MS: u64 = 120_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSchedulesDoc {
    #[serde(default = "default_doc_version")]
    version: u32,
    #[serde(default)]
    schedules: Vec<ScheduledTask>,
    #[serde(default)]
    recent_runs: Vec<ScheduleRunRecord>,
}

fn default_doc_version() -> u32 {
    SCHEDULES_DOC_VERSION
}

#[derive(Debug, Clone)]
struct ClientLease {
    expires_at_ms: i64,
    thread_ids: Vec<String>,
    project_ids: Vec<String>,
}

impl ClientLease {
    fn covers(&self, task: &ScheduledTask) -> bool {
        if let Some(ref tid) = task.thread_id
            && self.thread_ids.iter().any(|t| t == tid)
        {
            return true;
        }
        !task.project_id.is_empty() && self.project_ids.iter().any(|p| p == &task.project_id)
    }
}

#[derive(Debug, Default)]
struct ScheduleStoreInner {
    schedules: Vec<ScheduledTask>,
    recent_runs: VecDeque<ScheduleRunRecord>,
    leases: HashMap<String, ClientLease>,
}

/// 线程安全的 `qioqiod` 权威定时任务存储。
#[derive(Debug)]
pub struct ScheduleStore {
    file_path: Option<PathBuf>,
    inner: Mutex<ScheduleStoreInner>,
}

impl ScheduleStore {
    /// 从磁盘 `<home>/config/schedules.json` 加载并执行启动期防惊群校准（文件不存在时初始化为空）。
    #[must_use]
    pub fn load_or_init(file_path: Option<PathBuf>) -> Self {
        let mut inner = ScheduleStoreInner::default();
        if let Some(ref path) = file_path
            && let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(doc) = serde_json::from_str::<PersistedSchedulesDoc>(&raw)
        {
            inner.schedules = doc.schedules;
            inner.recent_runs = doc.recent_runs.into_iter().take(MAX_RECENT_RUNS).collect();
        }
        let store = Self {
            file_path,
            inner: Mutex::new(inner),
        };
        store.calibrate_missed_runs(now_unix_i64());
        store
    }

    /// 内存模式构造（供隔离单测与 `ToolRuntime` 默认依赖使用）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self::load_or_init(None)
    }

    /// 校准启动/唤醒前已过期超过宽限窗口（5 分钟）的启用任务：标记 `Missed` 并推进至下一未来触发时刻。
    pub fn calibrate_missed_runs(&self, now_ms: i64) -> usize {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut adjusted = 0usize;
        for task in &mut guard.schedules {
            if !task.enabled {
                continue;
            }
            match task.next_run_at_ms {
                Some(next_ms) if now_ms.saturating_sub(next_ms) > MISSED_RUN_GRACE_MS => {
                    task.last_status = ScheduleRunStatus::Missed;
                    task.next_run_at_ms =
                        compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                    if task.next_run_at_ms.is_none() {
                        task.enabled = false;
                    }
                    task.updated_at_ms = now_ms;
                    adjusted += 1;
                }
                None => {
                    task.next_run_at_ms =
                        compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                    if task.next_run_at_ms.is_none() {
                        task.enabled = false;
                    }
                    task.updated_at_ms = now_ms;
                    adjusted += 1;
                }
                _ => {}
            }
        }
        if adjusted > 0 {
            self.persist_locked(&guard);
        }
        adjusted
    }

    /// 查询定时任务列表与近期运行历史（可按 `project_id` / `thread_id` 过滤）。
    #[must_use]
    pub fn snapshot(
        &self,
        project_id: Option<&str>,
        thread_id: Option<&str>,
    ) -> SchedulesSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut schedules: Vec<ScheduledTask> = guard
            .schedules
            .iter()
            .filter(|t| {
                if let Some(pid) = project_id
                    && !pid.is_empty()
                    && t.project_id != pid
                {
                    return false;
                }
                if let Some(tid) = thread_id
                    && !tid.is_empty()
                    && t.thread_id.as_deref() != Some(tid)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        schedules.sort_by_key(|t| {
            (
                !t.enabled,
                t.next_run_at_ms.unwrap_or(i64::MAX),
                std::cmp::Reverse(t.created_at_ms),
            )
        });
        let matched_ids: std::collections::HashSet<&str> =
            schedules.iter().map(|s| s.id.as_str()).collect();
        let recent_runs: Vec<ScheduleRunRecord> = guard
            .recent_runs
            .iter()
            .filter(|r| {
                (project_id.is_none() && thread_id.is_none())
                    || matched_ids.contains(r.schedule_id.as_str())
            })
            .cloned()
            .collect();
        SchedulesSnapshot {
            schedules,
            recent_runs,
        }
    }

    /// 读取单条定时任务及其最近运行历史。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<(ScheduledTask, Vec<ScheduleRunRecord>)> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let task = guard.schedules.iter().find(|t| t.id == id)?.clone();
        let runs = guard
            .recent_runs
            .iter()
            .filter(|r| r.schedule_id == id)
            .cloned()
            .collect();
        Some((task, runs))
    }

    /// 创建并持久化新定时任务。
    ///
    /// # Errors
    /// 参数校验失败、触发规则非法或达到上限时返回错误。
    pub fn create(&self, req: CreateScheduleRequest, now_ms: i64) -> Result<ScheduledTask, String> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err("schedule title cannot be empty".into());
        }
        let prompt = req.prompt.trim();
        if prompt.is_empty() {
            return Err("schedule prompt cannot be empty".into());
        }
        req.trigger.validate()?;

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.schedules.len() >= MAX_SCHEDULED_TASKS {
            return Err(format!(
                "maximum scheduled tasks limit ({MAX_SCHEDULED_TASKS}) reached"
            ));
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("sched-{}", &Uuid::new_v4().to_string()[..8]));
        if guard.schedules.iter().any(|t| t.id == id) {
            return Err(format!("schedule '{id}' already exists"));
        }

        let next_run_at_ms = if req.enabled {
            compute_next_run_ms(&req.trigger, now_ms, req.tz_offset_secs)
        } else {
            None
        };
        let enabled = req.enabled && next_run_at_ms.is_some();

        let task = ScheduledTask {
            id,
            project_id: req.project_id.trim().to_owned(),
            project_root: clean_opt(req.project_root),
            thread_id: clean_opt(req.thread_id),
            session_dir: clean_opt(req.session_dir),
            title: title.to_owned(),
            prompt: prompt.to_owned(),
            trigger: req.trigger,
            work_mode: req.work_mode,
            enabled,
            tz_offset_secs: req.tz_offset_secs,
            next_run_at_ms,
            last_run_at_ms: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: req.max_runs.filter(|&m| m > 0),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        guard.schedules.push(task.clone());
        self.persist_locked(&guard);
        Ok(task)
    }

    /// 部分更新定时任务并重新计算下一次触发时刻。
    ///
    /// # Errors
    /// 任务不存在或更新参数非法时返回错误。
    pub fn update(
        &self,
        id: &str,
        req: UpdateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduledTask, String> {
        if let Some(ref trigger) = req.trigger {
            trigger.validate()?;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(task) = guard.schedules.iter_mut().find(|t| t.id == id) else {
            return Err(format!("schedule '{id}' not found"));
        };
        if let Some(title) = req.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                return Err("schedule title cannot be empty".into());
            }
            task.title = trimmed.to_owned();
        }
        if let Some(prompt) = req.prompt {
            let trimmed = prompt.trim();
            if trimmed.is_empty() {
                return Err("schedule prompt cannot be empty".into());
            }
            task.prompt = trimmed.to_owned();
        }
        let mut recompute = false;
        if let Some(trigger) = req.trigger {
            task.trigger = trigger;
            recompute = true;
        }
        if let Some(mode) = req.work_mode {
            task.work_mode = mode;
        }
        if let Some(tz) = req.tz_offset_secs {
            task.tz_offset_secs = tz;
            recompute = true;
        }
        if let Some(max_runs) = req.max_runs {
            task.max_runs = max_runs.filter(|&m| m > 0);
        }
        if let Some(thread_id) = req.thread_id {
            task.thread_id = clean_opt(thread_id);
        }
        if let Some(project_root) = req.project_root {
            task.project_root = clean_opt(project_root);
        }
        if let Some(session_dir) = req.session_dir {
            task.session_dir = clean_opt(session_dir);
        }
        if let Some(enabled) = req.enabled {
            task.enabled = enabled;
            recompute = true;
        }
        if recompute {
            if task.enabled {
                task.next_run_at_ms =
                    compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                if task.next_run_at_ms.is_none() {
                    task.enabled = false;
                }
            } else {
                task.next_run_at_ms = None;
            }
        }
        task.updated_at_ms = now_ms;
        let updated = task.clone();
        self.persist_locked(&guard);
        Ok(updated)
    }

    /// 删除指定定时任务。
    pub fn delete(&self, id: &str) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.schedules.len();
        guard.schedules.retain(|t| t.id != id);
        let removed = guard.schedules.len() != before;
        if removed {
            self.persist_locked(&guard);
        }
        removed
    }

    /// 手动立即触发指定任务（原子递增计数、推进下次触发时间并记录 Running）。
    ///
    /// # Errors
    /// 任务不存在时返回错误。
    pub fn claim_manual_run(
        &self,
        id: &str,
        now_ms: i64,
        executor: &str,
    ) -> Result<(ScheduledTask, ScheduleRunRecord), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(idx) = guard.schedules.iter().position(|t| t.id == id) else {
            return Err(format!("schedule '{id}' not found"));
        };
        let (task, record) = claim_task_locked(&mut guard, idx, now_ms, executor, true);
        self.persist_locked(&guard);
        Ok((task, record))
    }

    /// 活跃 UI 客户端心跳与认领：更新租约，原子认领归属该客户端且已到期的任务。
    pub fn heartbeat_and_claim_for_client(
        &self,
        req: ClientLeaseRequest,
        now_ms: i64,
    ) -> ClientLeaseResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ttl = req.ttl_ms.clamp(MIN_LEASE_TTL_MS, MAX_LEASE_TTL_MS) as i64;
        let lease = ClientLease {
            expires_at_ms: now_ms.saturating_add(ttl),
            thread_ids: req.thread_ids,
            project_ids: req.project_ids,
        };
        guard
            .leases
            .retain(|_, existing| existing.expires_at_ms > now_ms);
        if !req.client_id.trim().is_empty() {
            guard.leases.insert(req.client_id.clone(), lease.clone());
        }

        let due_indices: Vec<usize> = guard
            .schedules
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.enabled
                    && t.last_status != ScheduleRunStatus::Running
                    && t.next_run_at_ms.is_some_and(|next| next <= now_ms)
                    && lease.covers(t)
            })
            .map(|(idx, _)| idx)
            .collect();

        let mut claimed = Vec::with_capacity(due_indices.len());
        for idx in due_indices {
            let (task, _) = claim_task_locked(&mut guard, idx, now_ms, "desktop", false);
            claimed.push(task);
        }
        if !claimed.is_empty() {
            self.persist_locked(&guard);
        }

        let mut schedules = guard.schedules.clone();
        schedules.sort_by_key(|t| {
            (
                !t.enabled,
                t.next_run_at_ms.unwrap_or(i64::MAX),
                std::cmp::Reverse(t.created_at_ms),
            )
        });
        let recent_runs = guard.recent_runs.iter().cloned().collect();
        ClientLeaseResponse {
            claimed,
            schedules,
            recent_runs,
        }
    }

    /// `qioqiod` 后台循环认领：跳过由活跃 UI 租约覆盖的任务（防止双重执行），认领其余到期任务。
    pub fn claim_due_for_daemon(&self, now_ms: i64) -> Vec<(ScheduledTask, ScheduleRunRecord)> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .leases
            .retain(|_, existing| existing.expires_at_ms > now_ms);

        let due_indices: Vec<usize> = guard
            .schedules
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.enabled
                    && t.last_status != ScheduleRunStatus::Running
                    && t.next_run_at_ms.is_some_and(|next| next <= now_ms)
                    && !guard.leases.values().any(|lease| lease.covers(t))
            })
            .map(|(idx, _)| idx)
            .collect();

        let mut claimed = Vec::with_capacity(due_indices.len());
        for idx in due_indices {
            claimed.push(claim_task_locked(&mut guard, idx, now_ms, "qioqiod", false));
        }
        if !claimed.is_empty() {
            self.persist_locked(&guard);
        }
        claimed
    }

    /// 记录运行结果（供 Desktop 回调或 `qioqiod` 无头执行完成后调用）。
    ///
    /// # Errors
    /// 指定任务不存在时返回错误。
    pub fn report_run(
        &self,
        id: &str,
        req: ReportScheduleRunRequest,
        now_ms: i64,
    ) -> Result<ScheduledTask, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(task) = guard.schedules.iter_mut().find(|t| t.id == id) else {
            return Err(format!("schedule '{id}' not found"));
        };
        task.last_status = req.status;
        task.last_error = clean_opt(req.error.clone());
        task.updated_at_ms = now_ms;
        let updated = task.clone();

        let finished_ms = req.finished_at_ms.unwrap_or(now_ms);
        if let Some(rec) = guard
            .recent_runs
            .iter_mut()
            .find(|r| r.schedule_id == id && r.finished_at_ms.is_none())
        {
            rec.status = req.status;
            rec.finished_at_ms = Some(finished_ms);
            if let Some(exec) = clean_opt(req.executor) {
                rec.executor = exec;
            }
            if let Some(sum) = clean_opt(req.summary) {
                rec.summary = Some(sum);
            }
            rec.error = clean_opt(req.error);
        } else {
            push_recent_run(
                &mut guard.recent_runs,
                ScheduleRunRecord {
                    id: format!("run-{}", &Uuid::new_v4().to_string()[..8]),
                    schedule_id: id.to_owned(),
                    started_at_ms: now_ms,
                    finished_at_ms: Some(finished_ms),
                    status: req.status,
                    executor: clean_opt(req.executor).unwrap_or_else(|| "desktop".to_owned()),
                    summary: clean_opt(req.summary),
                    error: clean_opt(req.error),
                },
            );
        }

        self.persist_locked(&guard);
        Ok(updated)
    }

    /// 检查当前是否存在覆盖某任务的活跃 UI 客户端租约（便于 Manual Run 决定路由）。
    #[must_use]
    pub fn has_active_client_for(&self, task: &ScheduledTask, now_ms: i64) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .leases
            .values()
            .any(|lease| lease.expires_at_ms > now_ms && lease.covers(task))
    }

    fn persist_locked(&self, inner: &ScheduleStoreInner) {
        let Some(ref path) = self.file_path else {
            return;
        };
        let doc = PersistedSchedulesDoc {
            version: SCHEDULES_DOC_VERSION,
            schedules: inner.schedules.clone(),
            recent_runs: inner.recent_runs.iter().cloned().collect(),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
            let _ = write_private_atomic(path, &bytes);
        }
    }
}

fn claim_task_locked(
    guard: &mut ScheduleStoreInner,
    idx: usize,
    now_ms: i64,
    executor: &str,
    is_manual: bool,
) -> (ScheduledTask, ScheduleRunRecord) {
    let task = &mut guard.schedules[idx];
    task.last_run_at_ms = Some(now_ms);
    task.last_status = ScheduleRunStatus::Running;
    task.last_error = None;
    task.run_count = task.run_count.saturating_add(1);
    task.updated_at_ms = now_ms;

    let hit_cap = task.max_runs.is_some_and(|cap| task.run_count >= cap);
    if hit_cap || (!is_manual && matches!(task.trigger, ScheduleTrigger::Once { .. })) {
        task.enabled = false;
        task.next_run_at_ms = None;
    } else if task.enabled && !is_manual {
        task.next_run_at_ms = compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
        if task.next_run_at_ms.is_none() {
            task.enabled = false;
        }
    }

    let claimed = task.clone();
    let record = ScheduleRunRecord {
        id: format!("run-{}", &Uuid::new_v4().to_string()[..8]),
        schedule_id: claimed.id.clone(),
        started_at_ms: now_ms,
        finished_at_ms: None,
        status: ScheduleRunStatus::Running,
        executor: executor.to_owned(),
        summary: None,
        error: None,
    };
    push_recent_run(&mut guard.recent_runs, record.clone());
    (claimed, record)
}

fn push_recent_run(queue: &mut VecDeque<ScheduleRunRecord>, record: ScheduleRunRecord) {
    queue.push_front(record);
    while queue.len() > MAX_RECENT_RUNS {
        queue.pop_back();
    }
}

fn clean_opt(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

#[must_use]
pub fn now_unix_i64() -> i64 {
    i64::try_from(now_unix_ms()).unwrap_or(i64::MAX)
}

/// 广播 Schedule 领域事件到 `EventBus`（只携带无敏元数据）。
pub fn publish_schedule_event(bus: &EventBus, kind: &str, task: &ScheduledTask) {
    let _ = bus.publish(
        kind,
        RuntimeEventSource::Control,
        RuntimeEventScope::Session,
        json!({
            "scheduleId": task.id,
            "projectId": task.project_id,
            "threadId": task.thread_id,
            "title": task.title,
            "enabled": task.enabled,
            "status": task.last_status,
            "nextRunAtMs": task.next_run_at_ms,
            "runCount": task.run_count,
        }),
    );
}

// ============================================================================
// 后台调度循环与无头 Harness 执行器
// ============================================================================

/// `qioqiod` 常驻定时调度循环（ephemeral 测试模式下仅等待关机，避免干扰单测）。
pub async fn run_schedule_loop(rt: Arc<DaemonRuntime>) {
    let mut shutdown_rx = rt.shutdown_tx.subscribe();
    if rt.ephemeral {
        let _ = shutdown_rx.changed().await;
        return;
    }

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
        }
    }
}

/// 执行单轮到期检查并异步派发所有非 UI 覆盖的到期任务（供生产循环与集成测试共用）。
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

/// 异步派发单个定时任务在 `qioqiod` 后台无头运行 `qioqio-harness`。
pub fn spawn_headless_schedule_execution(rt: Arc<DaemonRuntime>, task: ScheduledTask) {
    tokio::spawn(async move {
        let result = run_schedule_via_harness(&rt, &task).await;
        let finished_ms = now_unix_i64();
        let report = match result {
            Ok(summary) => ReportScheduleRunRequest {
                status: ScheduleRunStatus::Succeeded,
                executor: Some("qioqiod".to_owned()),
                summary: Some(summary),
                error: None,
                finished_at_ms: Some(finished_ms),
            },
            Err(err) => ReportScheduleRunRequest {
                status: ScheduleRunStatus::Failed,
                executor: Some("qioqiod".to_owned()),
                summary: None,
                error: Some(err),
                finished_at_ms: Some(finished_ms),
            },
        };
        if let Ok(updated) = rt.schedules.report_run(&task.id, report, finished_ms) {
            publish_schedule_event(&rt.bus, "schedule.completed", &updated);
        }
    });
}

fn find_harness_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(4) {
            let candidate = dir.join("qioqio-harness");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("qioqio-harness");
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
    let harness_bin = find_harness_binary()
        .ok_or_else(|| "qioqio-harness binary not found for background schedule run".to_owned())?;
    let workdir = task
        .project_root
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| {
            let fallback = rt.paths.home().join("runtime").join("schedule-scratch");
            let _ = std::fs::create_dir_all(&fallback);
            fallback
        });

    let effective_prompt = match task.work_mode {
        ScheduleWorkMode::Plan => format!(
            "[Scheduled Task: {} · Mode: Plan — inspect and report without modifying files]\n\n{}",
            task.title, task.prompt
        ),
        ScheduleWorkMode::Act | ScheduleWorkMode::Auto => task.prompt.clone(),
    };

    let mut cmd = Command::new(&harness_bin);
    cmd.arg("chat")
        .arg("--print")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--workdir")
        .arg(&workdir)
        .arg("--prompt")
        .arg(&effective_prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let session_dir = task
        .session_dir
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| {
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
    if !task.project_id.is_empty() {
        cmd.env("QIOQIO_SCHEDULE_PROJECT_ID", &task.project_id);
    }
    if let Some(ref tid) = task.thread_id {
        cmd.env("QIOQIO_SCHEDULE_THREAD_ID", tid);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning qioqio-harness: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let read_fut = async move {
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
                                .and_then(|r| r.get("final_output").or_else(|| r.get("final_response")))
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

// ============================================================================
// MCP Tool Handler (`qioqio.schedule.manage`)
// ============================================================================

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
            let tz_offset_secs = args
                .get("tzOffsetSecs")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(0);

            match action {
                "list" => {
                    let project_id = args.get("projectId").and_then(Value::as_str);
                    let thread_id = args.get("threadId").and_then(Value::as_str);
                    let snap = self.schedules.snapshot(project_id, thread_id);
                    serde_json::to_value(snap).map_err(|e| e.to_string())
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
                        session_dir: args
                            .get("sessionDir")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        title,
                        prompt,
                        trigger,
                        work_mode,
                        enabled: args.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                        tz_offset_secs,
                        max_runs: args.get("maxRuns").and_then(Value::as_u64),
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
                    let enabled = match action {
                        "pause" => Some(false),
                        "resume" => Some(true),
                        _ => args.get("enabled").and_then(Value::as_bool),
                    };
                    let trigger = if args.get("triggerKind").is_some()
                        || args.get("cron").is_some()
                        || args.get("everySecs").is_some()
                        || args.get("runAt").is_some()
                    {
                        Some(parse_trigger_from_tool_args(&args, now_ms, tz_offset_secs)?)
                    } else {
                        None
                    };
                    let req = UpdateScheduleRequest {
                        title: args.get("title").and_then(Value::as_str).map(str::to_owned),
                        prompt: args.get("prompt").and_then(Value::as_str).map(str::to_owned),
                        trigger,
                        work_mode: args
                            .get("workMode")
                            .and_then(Value::as_str)
                            .and_then(ScheduleWorkMode::parse_loose),
                        enabled,
                        tz_offset_secs: args
                            .get("tzOffsetSecs")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok()),
                        max_runs: args.get("maxRuns").map(Value::as_u64),
                        ..UpdateScheduleRequest::default()
                    };
                    let updated = self.schedules.update(id, req, now_ms)?;
                    publish_schedule_event(&self.bus, "schedule.updated", &updated);
                    serde_json::to_value(json!({ "schedule": updated })).map_err(|e| e.to_string())
                }
                "delete" => {
                    let id = args
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "missing required 'id'".to_owned())?;
                    let deleted = self.schedules.delete(id);
                    Ok(json!({ "deleted": deleted, "id": id }))
                }
                other => Err(format!(
                    "unsupported schedule action '{other}' (expected list|create|update|pause|resume|delete)"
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
            } else if let Some(raw) = args.get("runAt").and_then(Value::as_str) {
                let run_at_ms = parse_datetime_or_delay_ms(raw, now_ms, tz_offset_secs)?;
                Ok(ScheduleTrigger::Once { run_at_ms })
            } else {
                Err("specify triggerKind ('once'|'interval'|'cron') with runAt / everySecs / cron".into())
            }
        }
    }
}

/// 解析 `<home>/config/schedules.json`（供单测与辅助工具引用）。
#[must_use]
pub fn schedules_file_under(home: &Path) -> PathBuf {
    home.join("config").join("schedules.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_store_crud_lease_claim_and_persistence() {
        let dir = std::env::temp_dir().join(format!("qioqio_sched_store_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = schedules_file_under(&dir);
        let now = 1_800_000_000_000i64;

        let store = ScheduleStore::load_or_init(Some(path.clone()));
        let created = store
            .create(
                CreateScheduleRequest {
                    id: None,
                    project_id: "proj-1".into(),
                    project_root: None,
                    thread_id: Some("thr-1".into()),
                    session_dir: None,
                    title: "Run tests".into(),
                    prompt: "Run cargo test".into(),
                    trigger: ScheduleTrigger::Interval { every_secs: 120 },
                    work_mode: ScheduleWorkMode::Act,
                    enabled: true,
                    tz_offset_secs: 0,
                    max_runs: Some(2),
                },
                now,
            )
            .expect("create schedule");
        assert_eq!(created.next_run_at_ms, Some(now + 120_000));

        // Reload from disk verifies 0600 atomic persistence
        let reloaded = ScheduleStore::load_or_init(Some(path.clone()));
        assert_eq!(reloaded.snapshot(None, None).schedules.len(), 1);

        // Active desktop client lease covers thr-1 -> daemon skips, desktop claims
        let due_t = now + 125_000;
        let lease_resp = reloaded.heartbeat_and_claim_for_client(
            ClientLeaseRequest {
                client_id: "desktop-1".into(),
                thread_ids: vec!["thr-1".into()],
                project_ids: vec!["proj-1".into()],
                ttl_ms: 20_000,
            },
            due_t,
        );
        assert_eq!(lease_resp.claimed.len(), 1);
        assert_eq!(lease_resp.claimed[0].run_count, 1);
        assert!(reloaded.claim_due_for_daemon(due_t).is_empty());

        // Report success
        let done = reloaded
            .report_run(
                &created.id,
                ReportScheduleRunRequest {
                    status: ScheduleRunStatus::Succeeded,
                    executor: Some("desktop".into()),
                    summary: Some("All tests passed".into()),
                    error: None,
                    finished_at_ms: Some(due_t + 5_000),
                },
                due_t + 5_000,
            )
            .expect("report run");
        assert_eq!(done.last_status, ScheduleRunStatus::Succeeded);

        // Once lease expires and next trigger is due, daemon claims it (hits max_runs=2 -> disabled)
        let due_t2 = due_t + 130_000;
        let daemon_claimed = reloaded.claim_due_for_daemon(due_t2);
        assert_eq!(daemon_claimed.len(), 1);
        assert_eq!(daemon_claimed[0].0.run_count, 2);
        assert!(!daemon_claimed[0].0.enabled);

        // Clean up
        assert!(reloaded.delete(&created.id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missed_run_calibration_prevents_thundering_herd() {
        let now = 1_800_000_000_000i64;
        let store = ScheduleStore::in_memory();
        let created = store
            .create(
                CreateScheduleRequest {
                    id: Some("sched-missed".into()),
                    project_id: "p1".into(),
                    project_root: None,
                    thread_id: None,
                    session_dir: None,
                    title: "Hourly check".into(),
                    prompt: "Check CI".into(),
                    trigger: ScheduleTrigger::Interval { every_secs: 3600 },
                    work_mode: ScheduleWorkMode::Plan,
                    enabled: true,
                    tz_offset_secs: 0,
                    max_runs: None,
                },
                now,
            )
            .unwrap();
        // Simulate laptop waking up 3 hours later (> 5m grace)
        let wake = now + 3 * 3_600_000;
        assert_eq!(store.calibrate_missed_runs(wake), 1);
        let (task, _) = store.get(&created.id).unwrap();
        assert_eq!(task.last_status, ScheduleRunStatus::Missed);
        assert!(task.next_run_at_ms.unwrap() > wake);
    }
}
